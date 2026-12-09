"""The color models rasl knows, by name: their components, each one's range, and which are hue angles.

``MODEL_COLUMNS`` is the one home of these facts. ``MODELS`` and ``MODEL_COMPONENTS`` are read
from it, conversions keep their results inside it (``clamp_to_model``), and nodes ask it which
columns are hue angles (``hue_columns``), how far one colour is from another with each hue taken
the short way round the wheel (``difference``: what ``Smooth``, ``Crossfade`` and ``Math``'s
``lerp`` step by), how to put hue angles back on the wheel (``wrap_hues``), and how to keep a
result inside a model (``clamp_to_model``: ``Math``'s ``clamp``).
"""

from __future__ import annotations

import math
from dataclasses import dataclass
from types import MappingProxyType
from typing import Mapping

import numpy as np
from numpy.typing import ArrayLike, NDArray


@dataclass(frozen=True, slots=True)
class Component:
    """One component (one column) of a color model.

    Attributes:
        name: What the column holds, such as ``"L"`` or ``"hue"``.
        low: The smallest value it takes; ``-math.inf`` when it has no lower limit.
        high: The largest value it takes; ``math.inf`` when it has no upper limit.
        hue: True for a hue angle in turns: 0 to 1 round the wheel, where 1 is 0 again
            (``low`` 0 and ``high`` 1).
    """

    name: str
    low: float = 0.0
    high: float = 1.0
    hue: bool = False


_HUE = Component("hue", hue=True)

MODEL_COLUMNS: Mapping[str, tuple[Component, ...]] = MappingProxyType(
    {
        "srgb": (Component("red"), Component("green"), Component("blue")),
        "linear": (Component("red"), Component("green"), Component("blue")),
        "rec709_rgb_prime": (Component("red"), Component("green"), Component("blue")),
        "rgbw": (Component("red"), Component("green"), Component("blue"), Component("white")),
        "hsl": (_HUE, Component("saturation"), Component("lightness")),
        "okhsl": (_HUE, Component("saturation"), Component("lightness")),
        "okhsv": (_HUE, Component("saturation"), Component("value")),
        "hsbk": (_HUE, Component("saturation"), Component("brightness"), Component("kelvin")),
        "oklab": (Component("L"), Component("a", -math.inf, math.inf), Component("b", -math.inf, math.inf)),
        "oklch": (Component("L"), Component("C", 0.0, math.inf), _HUE),
    }
)
"""Each model's components in column order, keyed by canonical name (``normalize_model``).

Every component runs from 0 to 1 except OKLab's a and b (signed, green to red and blue to
yellow, no limit) and OKLCH's chroma (0 and up). Hue angles are in turns (0..1), never
degrees (owner, 2026-12-05, PR #29: "My preference is to normalize to 0..1").
"""

MODELS: frozenset[str] = frozenset(MODEL_COLUMNS)
"""The canonical model names."""

MODEL_COMPONENTS: Mapping[str, int] = MappingProxyType({model: len(cols) for model, cols in MODEL_COLUMNS.items()})
"""Components per element of each model."""

_HUE_COLUMNS: Mapping[str, tuple[int, ...]] = MappingProxyType(
    {model: tuple(i for i, col in enumerate(cols) if col.hue) for model, cols in MODEL_COLUMNS.items()}
)

_BOUNDS: Mapping[str, tuple[NDArray[np.float32], NDArray[np.float32]]] = MappingProxyType(
    {
        model: (
            np.array([col.low for col in cols], dtype=np.float32),
            np.array([col.high for col in cols], dtype=np.float32),
        )
        for model, cols in MODEL_COLUMNS.items()
    }
)


def normalize_model(model: str) -> str:
    """Return the canonical name of a color model.

    Lower-cases the name and resolves aliases: 'rgb' becomes 'srgb' (RGB as
    people write it: color pickers, web colors and video are sRGB-encoded);
    'linear_rgb' and 'linearrgb' become 'linear'; 'rec709', 'rec709_rgb' and 'rec709rgb' become 'rec709_rgb_prime'.

    Raises:
        ValueError: If the name is not in ``MODELS`` after that.
    """
    model = model.lower()
    if model == "rgb":
        return "srgb"
    if model in {"linear_rgb", "linearrgb"}:
        return "linear"
    if model in {"rec709", "rec709_rgb", "rec709rgb", "rec709_rgb_prime"}:
        return "rec709_rgb_prime"
    if model not in MODELS:
        raise ValueError(f"Unknown color model: {model}. Supported: {sorted(MODELS)}")
    return model


def hue_columns(model: str) -> tuple[int, ...]:
    """The columns of ``model`` that hold a hue angle in turns (0..1, where 1 is 0 again), in order.

    ``()`` for a model with none (sRGB, linear, OKLab, RGBW, Rec. 709); ``(0,)`` for HSL, OkHSL,
    OkHSV and HSBK; ``(2,)`` for OKLCH.

    Raises:
        ValueError: If ``model`` is not a known model name or alias.
    """
    return _HUE_COLUMNS[normalize_model(model)]


def clamp_to_model(data: ArrayLike, model: str) -> NDArray[np.float32]:
    """``data`` (k x the model's components) kept inside the model's range, as a new float32 array.

    A hue column is wrapped into 0..1 (1.25 turns becomes 0.25, -0.25 becomes 0.75); every other
    column is clipped to its range (``MODEL_COLUMNS``), so OKLab's a and b are never clipped and
    OKLCH's chroma only below 0. NaN stays NaN.

    Raises:
        ValueError: If ``model`` is unknown, or ``data`` is not 2-D with the model's number of
            columns.
    """
    name = normalize_model(model)
    low, high = _BOUNDS[name]
    shape = np.shape(data)
    if len(shape) != 2 or shape[1] != low.size:
        raise ValueError(f"{name} values are k x {low.size}, got shape {shape!r}")
    rows = wrap_hues(data, name)  # a hue's range is 0..1, so the clip leaves a wrapped hue as it is
    np.clip(rows, low, high, out=rows)
    return rows


def _hue_mask(model: str | None, width: int) -> NDArray[np.bool_]:
    """Which of ``width`` columns hold a hue angle in ``model`` (none for None).

    Raises:
        ValueError: If ``model`` is unknown, or ``width`` is not its number of components.
    """
    mask = np.zeros(width, dtype=np.bool_)
    if model is None:
        return mask
    name = normalize_model(model)
    if width != MODEL_COMPONENTS[name]:
        raise ValueError(f"{name} values are k x {MODEL_COMPONENTS[name]}, got {width} columns")
    mask[list(_HUE_COLUMNS[name])] = True
    return mask


def difference(to: ArrayLike, from_: ArrayLike, model: str | None) -> NDArray[np.float32]:
    """``to - from_`` column by column, with each hue column of ``model`` taken the short way round.

    A hue column (``hue_columns``) gives ``((to - from_ + 0.5) mod 1) - 0.5`` turns, in -0.5..0.5
    (exactly half a turn gives -0.5); every other column, and every column when ``model`` is None
    (plain numbers), the plain difference. So ``from_ + t * difference(to, from_, model)`` moves a
    fraction ``t`` of the way from one colour to the other, the hue the short way round; put the
    hue back on the wheel with ``wrap_hues``. The one home of the short-way rule. NaN stays NaN.
    The two broadcast as numpy does (one row against many); the result is a new float32 array.

    Raises:
        ValueError: If ``model`` is unknown, or the last axis is not its number of components.
    """
    a = np.asarray(to, dtype=np.float32)
    b = np.asarray(from_, dtype=np.float32)
    delta = np.subtract(a, b, dtype=np.float32)
    mask = _hue_mask(model, int(delta.shape[-1]) if delta.ndim else 1)
    if mask.any():
        delta[..., mask] = np.mod(delta[..., mask] + 0.5, 1.0) - 0.5
    return delta


def wrap_hues(data: ArrayLike, model: str | None) -> NDArray[np.float32]:
    """``data`` with each hue column of ``model`` wrapped into 0 up to, not including, 1 (1.25 turns
    becomes 0.25; a tiny negative hue that float32 rounds to 1 becomes 0), as a new float32 array;
    every other column, and every column when ``model`` is None, unchanged (nothing clipped, unlike
    ``clamp_to_model``). NaN stays NaN.

    Raises:
        ValueError: If ``model`` is unknown, or the last axis is not its number of components.
    """
    rows = np.array(data, dtype=np.float32, copy=True)
    mask = _hue_mask(model, int(rows.shape[-1]) if rows.ndim else 1)
    if mask.any():
        hues = np.mod(rows[..., mask], 1.0)
        rows[..., mask] = np.where(hues >= 1.0, 0.0, hues)
    return rows


def _resolve_components(model: str, override: int | None) -> int:
    if override is not None:
        if override <= 0:
            raise ValueError("components override must be positive")
        return override
    components = MODEL_COMPONENTS.get(model)
    if components is None:
        raise ValueError(
            f"Conversion requires component count for model '{model}', "
            "but no default is registered."
        )
    return components
