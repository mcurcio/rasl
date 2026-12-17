"""How much light a colour gives: its largest channel in linear light, scaling that light, and the sRGB transfer function.

"Brightness" in rasl is a colour's largest sRGB channel (a hue table's ``peak`` column, and
``hue_table.brightness``, the lit cells' mean of it). ``peak_light`` reads that channel in
linear light from any model, unclipped, so a node can measure a colour's brightness without
converting the colour itself, and ``scale_light`` scales a colour's light in its own model,
exactly, for the models in ``LIGHT_MODELS``: ``Lift`` scales a colour so ``srgb_encode`` of its
``peak_light`` is a given level. ``_LIGHT`` is the one home of how each of those models reads
as linear light and scales.
"""

from __future__ import annotations

from typing import Callable, Mapping, NamedTuple

import numpy as np
from numpy.typing import ArrayLike, NDArray

from rasl.color.base import ColorPayload
from rasl.color.convert.oklab import _oklab_to_linear_rgb, _oklch_to_oklab
from rasl.color.convert.rgb import (
    _linear_to_rec709_rgb_prime,
    _linear_to_srgb,
    _rec709_rgb_prime_to_linear,
    _srgb_to_linear,
)
from rasl.color.payloads import LinearRgbColorPayload, as_model
from rasl.signal import FramePayload, get_payload_type


def srgb_decode(encoded: ArrayLike) -> NDArray[np.float64]:
    """sRGB values (gamma-encoded) as linear light, value by value, unclipped.

    The sRGB transfer function: ``v / 12.92`` up to 0.04045 (negatives included), else
    ``((v + 0.055) / 1.055) ** 2.4`` (above 1 included). The inverse of ``srgb_encode``.
    NaN stays NaN.
    """
    return _srgb_to_linear(np.asarray(encoded, dtype=np.float64))


def srgb_encode(linear: ArrayLike) -> NDArray[np.float64]:
    """Linear-light values as sRGB (gamma-encoded), value by value, unclipped.

    ``12.92 * v`` up to 0.0031308 (negatives included), else ``1.055 * v ** (1 / 2.4) - 0.055``
    (above 1 included). The inverse of ``srgb_decode``. NaN stays NaN.
    """
    return _linear_to_srgb(np.asarray(linear, dtype=np.float64))


def _rec709_linear(rows: NDArray[np.float64]) -> NDArray[np.float64]:
    return np.asarray(_rec709_rgb_prime_to_linear(rows), dtype=np.float64)


def _rec709_scaled(rows: NDArray[np.float64], factor: NDArray[np.float64]) -> NDArray[np.float64]:
    return np.asarray(_linear_to_rec709_rgb_prime(_rec709_linear(rows) * factor), dtype=np.float64)


def _oklch_scaled(rows: NDArray[np.float64], factor: NDArray[np.float64]) -> NDArray[np.float64]:
    out = rows.copy()
    out[:, :2] *= np.cbrt(factor)
    return out


class _Light(NamedTuple):
    """How a model's rows (float64, k x 3) read as linear-light sRGB and scale their light.

    ``linear(rows)``: the rows as linear-light sRGB, unclipped. ``scaled(rows, factor)``: the rows
    with their linear light times ``factor`` (k x 1, 0 or more), in the same model.
    """

    linear: Callable[[NDArray[np.float64]], NDArray[np.float64]]
    scaled: Callable[[NDArray[np.float64], NDArray[np.float64]], NDArray[np.float64]]


_LIGHT: Mapping[str, _Light] = {
    "srgb": _Light(srgb_decode, lambda rows, factor: srgb_encode(srgb_decode(rows) * factor)),
    "linear": _Light(lambda rows: rows, lambda rows, factor: rows * factor),
    # Video levels: values below code 16 or above 235 are read as black or white, as the model defines
    "rec709_rgb_prime": _Light(_rec709_linear, _rec709_scaled),
    # OKLab is the cube root of linear light (then linear maps): light times f is OKLab times cbrt(f)
    "oklab": _Light(_oklab_to_linear_rgb, lambda rows, factor: rows * np.cbrt(factor)),
    "oklch": _Light(lambda rows: _oklab_to_linear_rgb(_oklch_to_oklab(rows)), _oklch_scaled),
}

LIGHT_MODELS: frozenset[str] = frozenset(_LIGHT)
"""The models ``scale_light`` scales in their own space: sRGB, linear, Rec. 709, OKLab and OKLCH.

Scaling linear light keeps a colour's chromaticity, so in OKLCH the hue and the ratio of chroma
to lightness are unchanged. The others (HSL, OkHSL, OkHSV, HSBK, RGBW) have no exact scaling of
light in their own space.
"""


def _model_type(model: str) -> type[ColorPayload]:
    """The registered colour type of ``model`` (``color:<model>``)."""
    cls = get_payload_type(f"color:{model}")
    assert isinstance(cls, type) and issubclass(
        cls, ColorPayload
    )  # rasl.color.payloads registers every model
    return cls


LIGHT_TYPES: tuple[type[ColorPayload], ...] = tuple(_model_type(model) for model in sorted(LIGHT_MODELS))
"""The registered type of each model in ``LIGHT_MODELS``, sorted by model name (linear, oklab, oklch,
rec709_rgb_prime, srgb): the types a node that scales light in a colour's own model takes as they are
(``Lift``, ``TwinkleEffect``). Derived, never listed by hand."""


def _rows(payload: FramePayload) -> tuple[str, NDArray[np.float64]]:
    """The payload read as a colour by the one coercion rule: its model and its rows as float64.

    Raises:
        PayloadCoercionError: (a ValueError) if it is not a matrix, or a plain matrix whose
            columns are not 3.
    """
    color = ColorPayload.coerce(payload)
    assert isinstance(color, ColorPayload)  # coerce returns this type or raises
    return color.model, np.asarray(color.data, dtype=np.float64)


def peak_light(payload: FramePayload) -> NDArray[np.float64]:
    """Each colour's largest channel in linear-light sRGB, shape (k,), unclipped.

    ``srgb_encode`` of it is the colour's largest sRGB channel, its brightness. A colour
    brighter than the sRGB gamut gives more than 1; an out-of-gamut one keeps its negative
    channels, and the largest is taken as it is (0 or less for no light at all). The models in
    ``LIGHT_MODELS`` are read exactly, with no clip (Rec. 709 within its video range); every
    other model is converted to linear (``as_model``), whose clip to 0..1 changes nothing for
    them, as each is made from sRGB values in 0..1. A row holding NaN gives NaN. The payload is
    read as a colour by the one coercion rule (a plain k x 3 matrix is sRGB).

    Raises:
        PayloadCoercionError: (a ValueError) if ``payload`` is not a matrix, or a plain matrix
            whose columns are not 3.
    """
    model, rows = _rows(payload)
    light = _LIGHT.get(model)
    if light is not None:
        linear = light.linear(rows)
    else:
        linear = np.asarray(as_model(payload, LinearRgbColorPayload).data, dtype=np.float64)
    if linear.shape[0] == 0:
        return np.zeros(0, dtype=np.float64)
    return np.asarray(linear, dtype=np.float64).max(axis=1)


def scale_light(payload: FramePayload, factor: ArrayLike) -> NDArray[np.float32]:
    """The colours' rows (k x 3, in their own model) with each one's linear light times ``factor``.

    ``factor`` is one number or one per row (shape (k,) or (k, 1)), each 0 or more: 0 gives the
    model's black (Rec. 709: code 16). Exact to float rounding, with no clip, for sRGB, linear,
    OKLab and OKLCH: an out-of-gamut colour keeps its negative linear channels, scaled, and its
    hue; Rec. 709 is exact within its video range. ``peak_light`` of the result is ``factor``
    times ``peak_light`` of the input. A NaN value stays NaN. The payload is read as a colour by
    the one coercion rule (a plain k x 3 matrix is sRGB).

    Raises:
        TypeError: If the payload's model is not in ``LIGHT_MODELS`` (convert it first).
        ValueError: If a factor is negative, or ``factor`` is neither one number nor one per row.
        PayloadCoercionError: (a ValueError) if ``payload`` is not a matrix, or a plain matrix
            whose columns are not 3.
    """
    model, rows = _rows(payload)
    light = _LIGHT.get(model)
    if light is None:
        raise TypeError(
            f"the light of {model} colours cannot be scaled in {model}: convert them to one of {sorted(LIGHT_MODELS)}"
        )
    scale = np.asarray(factor, dtype=np.float64)
    if scale.ndim == 0:
        scale = np.full((rows.shape[0], 1), float(scale))
    elif scale.shape in {(rows.shape[0],), (rows.shape[0], 1)}:
        scale = scale.reshape(-1, 1)
    else:
        raise ValueError(
            f"factor must be one number or one per row ({rows.shape[0]}), got shape {scale.shape!r}"
        )
    if (scale < 0).any():
        raise ValueError("factor must be 0 or more")
    return np.asarray(light.scaled(rows, scale), dtype=np.float32)
