"""How much light a colour gives: its largest channel in linear light, and the sRGB transfer function.

"Brightness" in rasl is a colour's largest sRGB channel (a hue table's ``peak`` column, and
``hue_table.brightness``, the lit cells' mean of it). ``peak_light`` reads that channel in
linear light from any model, unclipped, so a node can measure or set a colour's brightness
without converting the colour itself: ``Lift`` scales a colour so ``srgb_encode`` of its
``peak_light`` is a given level, and ``hue_table.measure`` reads each cell's brightness.
"""

from __future__ import annotations

import numpy as np
from numpy.typing import ArrayLike, NDArray

from rasl.color.base import ColorPayload
from rasl.color.convert.oklab import _oklab_to_linear_rgb, _oklch_to_oklab
from rasl.color.convert.rgb import _linear_to_srgb, _srgb_to_linear
from rasl.color.payloads import LinearRgbColorPayload, as_model
from rasl.signal import FramePayload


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


def peak_light(payload: FramePayload) -> NDArray[np.float64]:
    """Each colour's largest channel in linear-light sRGB, shape (k,), unclipped.

    ``srgb_encode`` of it is the colour's largest sRGB channel, its brightness. A colour
    brighter than the sRGB gamut gives more than 1; an out-of-gamut one keeps its negative
    channels, and the largest is taken as it is (0 or less for no light at all). sRGB,
    linear, OKLab and OKLCH are read exactly, with no clip; every other model is converted to
    linear (``as_model``), whose clip to 0..1 changes nothing for them, as each is made from
    sRGB values in 0..1. A row holding NaN gives NaN. The payload is read as a colour by the
    one coercion rule (a plain k x 3 matrix is sRGB).

    Raises:
        PayloadCoercionError: (a ValueError) if ``payload`` is not a matrix, or a plain matrix
            whose columns are not 3.
    """
    color = ColorPayload.coerce(payload)
    assert isinstance(color, ColorPayload)  # coerce returns this type or raises
    rows = np.asarray(color.data, dtype=np.float64)
    model = color.model
    if model == "srgb":
        linear = srgb_decode(rows)
    elif model == "linear":
        linear = rows
    elif model == "oklab":
        linear = _oklab_to_linear_rgb(rows)
    elif model == "oklch":
        linear = _oklab_to_linear_rgb(_oklch_to_oklab(rows))
    else:
        linear = np.asarray(as_model(color, LinearRgbColorPayload).data, dtype=np.float64)
    if linear.shape[0] == 0:
        return np.zeros(0, dtype=np.float64)
    return linear.max(axis=1)
