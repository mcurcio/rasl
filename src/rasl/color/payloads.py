"""Color payload types for color signal data.

This module defines the color model-specific subclasses of ColorPayload
(RGB, HSL, OKLCH, Oklab, OkHSL, OkHSV, Linear RGB, Rec.709 R′G′B′); ``as_model``, any
payload as a payload of one model (``color_rows``, its rows) by the one coercion rule; and ``picture_cells``,
the one reading of any payload as a picture's sRGB cells.
"""

from __future__ import annotations

from typing import Any, ClassVar, TypeVar

import numpy as np
from numpy.typing import NDArray

from rasl.color.base import ColorPayload
from rasl.signal import FramePayload, payload


@payload("color:hsbk")
class HsbkColorPayload(ColorPayload):
    """HSBK color frame for LIFX-compatible hue/sat/brightness/kelvin data.

    Components (normalized 0–1 unless noted):
        H: Hue
        S: Saturation
        B: Brightness/value
        K: Kelvin normalized to the 1500K–9000K LIFX range
    """

    __slots__ = ()
    components: ClassVar[int] = 4
    model_name: ClassVar[str] = "hsbk"

    def __init__(self, data: NDArray[np.float32], encoding: str = "hsbk") -> None:
        super().__init__(data, model="hsbk", encoding=encoding)

    @property
    def hue(self) -> NDArray[np.float32]:
        """Hue, 0 to 1 (column 0), one value per element."""
        return self._channel_view(0)

    @hue.setter
    def hue(self, value: Any) -> None:
        self._set_channel(0, value)

    @property
    def saturation(self) -> NDArray[np.float32]:
        """Saturation, 0 to 1 (column 1), one value per element."""
        return self._channel_view(1)

    @saturation.setter
    def saturation(self, value: Any) -> None:
        self._set_channel(1, value)

    @property
    def brightness(self) -> NDArray[np.float32]:
        """Brightness, 0 to 1 (column 2), one value per element."""
        return self._channel_view(2)

    @brightness.setter
    def brightness(self, value: Any) -> None:
        self._set_channel(2, value)

    @property
    def kelvin(self) -> NDArray[np.float32]:
        """Color temperature (column 3), 0 to 1 across 1500 K to 9000 K, one value per element."""
        return self._channel_view(3)

    @kelvin.setter
    def kelvin(self, value: Any) -> None:
        self._set_channel(3, value)


@payload("color:rgb")
@payload("color:srgb")
class RgbColorPayload(ColorPayload):
    """sRGB color frame."""

    __slots__ = ()
    components: ClassVar[int] = 3
    model_name: ClassVar[str] = "srgb"

    def __init__(self, data: NDArray[np.float32], encoding: str = "srgb") -> None:
        super().__init__(data, model="srgb", encoding=encoding)

    @property
    def red(self) -> NDArray[np.float32]:
        """Red, 0 to 1 (column 0), one value per element."""
        return self._channel_view(0)

    @red.setter
    def red(self, value: Any) -> None:
        self._set_channel(0, value)

    @property
    def green(self) -> NDArray[np.float32]:
        """Green, 0 to 1 (column 1), one value per element."""
        return self._channel_view(1)

    @green.setter
    def green(self, value: Any) -> None:
        self._set_channel(1, value)

    @property
    def blue(self) -> NDArray[np.float32]:
        """Blue, 0 to 1 (column 2), one value per element."""
        return self._channel_view(2)

    @blue.setter
    def blue(self, value: Any) -> None:
        self._set_channel(2, value)



@payload("color:rgbw")
class RgbwColorPayload(ColorPayload):
    """RGBW color frame with dedicated white channel."""

    __slots__ = ()
    components: ClassVar[int] = 4
    model_name: ClassVar[str] = "rgbw"

    def __init__(self, data: NDArray[np.float32], encoding: str = "srgb") -> None:
        super().__init__(data, model="rgbw", encoding=encoding)

    @property
    def white(self) -> NDArray[np.float32]:
        """White, 0 to 1 (column 3), one value per element."""
        return self._channel_view(3)

    @white.setter
    def white(self, value: Any) -> None:
        self._set_channel(3, value)


@payload("color:hsl")
class HslColorPayload(ColorPayload):
    """HSL color frame."""

    __slots__ = ()
    components: ClassVar[int] = 3
    model_name: ClassVar[str] = "hsl"

    def __init__(self, data: NDArray[np.float32], encoding: str = "srgb") -> None:
        super().__init__(data, model="hsl", encoding=encoding)

    @property
    def hue(self) -> NDArray[np.float32]:
        """Hue, 0 to 1 (column 0), one value per element."""
        return self._channel_view(0)

    @hue.setter
    def hue(self, value: Any) -> None:
        self._set_channel(0, value)

    @property
    def saturation(self) -> NDArray[np.float32]:
        """Saturation, 0 to 1 (column 1), one value per element."""
        return self._channel_view(1)

    @saturation.setter
    def saturation(self, value: Any) -> None:
        self._set_channel(1, value)

    @property
    def lightness(self) -> NDArray[np.float32]:
        """Lightness, 0 to 1 (column 2), one value per element."""
        return self._channel_view(2)

    @lightness.setter
    def lightness(self, value: Any) -> None:
        self._set_channel(2, value)



@payload("color:oklch")
class OklchColorPayload(ColorPayload):
    """OKLCH color frame - perceptually uniform cylindrical space.

    OKLCH is the recommended internal color model for animation and mixing
    due to its perceptual uniformity. Components are:
    - L: Lightness [0, 1]
    - C: Chroma (saturation) [0, ~0.4 for sRGB gamut]
    - H: Hue [0, 1] (normalized, not degrees)
    """

    __slots__ = ()
    components: ClassVar[int] = 3
    model_name: ClassVar[str] = "oklch"

    def __init__(self, data: NDArray[np.float32], encoding: str = "srgb") -> None:
        super().__init__(data, model="oklch", encoding=encoding)



@payload("color:oklab")
class OklabColorPayload(ColorPayload):
    """Oklab color frame - perceptually uniform cartesian space.

    Oklab is the cartesian form of OKLCH. Components are:
    - L: Lightness [0, 1]
    - a: Green-red axis [-0.4, 0.4]
    - b: Blue-yellow axis [-0.4, 0.4]
    """

    __slots__ = ()
    components: ClassVar[int] = 3
    model_name: ClassVar[str] = "oklab"

    def __init__(self, data: NDArray[np.float32], encoding: str = "srgb") -> None:
        super().__init__(data, model="oklab", encoding=encoding)



@payload("color:okhsl")
class OkhslColorPayload(ColorPayload):
    """OkHSL color frame - perceptually uniform HSL-like space.

    OkHSL is based on Oklab and provides uniform hue perception.
    Better than OKLCH for hue-based animations. Components are:
    - H: Hue [0, 1] (normalized, not degrees)
    - S: Saturation [0, 1]
    - L: Lightness [0, 1]
    """

    __slots__ = ()
    components: ClassVar[int] = 3
    model_name: ClassVar[str] = "okhsl"

    def __init__(self, data: NDArray[np.float32], encoding: str = "srgb") -> None:
        super().__init__(data, model="okhsl", encoding=encoding)



@payload("color:okhsv")
class OkhsvColorPayload(ColorPayload):
    """OkHSV color frame - perceptually uniform HSV-like space.

    OkHSV is based on Oklab and provides uniform hue perception.
    Better than OKLCH for hue-based animations. Components are:
    - H: Hue [0, 1] (normalized, not degrees)
    - S: Saturation [0, 1]
    - V: Value (brightness) [0, 1]
    """

    __slots__ = ()
    components: ClassVar[int] = 3
    model_name: ClassVar[str] = "okhsv"

    def __init__(self, data: NDArray[np.float32], encoding: str = "srgb") -> None:
        super().__init__(data, model="okhsv", encoding=encoding)



@payload("color:linear")
class LinearRgbColorPayload(ColorPayload):
    """Linear RGB color frame - no gamma encoding.

    Linear RGB is the raw, physically linear color space before
    gamma encoding is applied. Useful for:
    - Physically correct blending and compositing
    - Color correction operations
    - Converting to/from sRGB for display

    Components are R, G, B in [0, 1] range (linear light).
    """

    __slots__ = ()
    components: ClassVar[int] = 3
    model_name: ClassVar[str] = "linear"

    def __init__(self, data: NDArray[np.float32], encoding: str = "linear") -> None:
        super().__init__(data, model="linear", encoding=encoding)



@payload("color:rec709_rgb_prime")
class Rec709RgbPrimeColorPayload(ColorPayload):
    """Rec.709 R′G′B′ color frame with limited-range scaling.

    Values represent normalized digital video levels (0 ↔ code 0, 1 ↔ code 255).
    The active video range (code values 16–235) is automatically scaled to [0, 1]
    before the Rec.709 opto-electronic transfer function is applied, and scaled
    back when converting from linear light.
    """

    __slots__ = ()
    components: ClassVar[int] = 3
    model_name: ClassVar[str] = "rec709_rgb_prime"

    def __init__(self, data: NDArray[np.float32], encoding: str = "rec709_rgb_prime") -> None:
        super().__init__(data, model="rec709_rgb_prime", encoding=encoding)


C = TypeVar("C", bound=ColorPayload)


def as_model(payload: FramePayload, target: type[C]) -> C:
    """The colours of ``payload`` as a ``target`` payload: what a node that converts on its input side calls.

    The payload is read as a colour by the one coercion rule (``ColorPayload.coerce``: a plain
    k x 3 matrix is sRGB). One already of type ``target`` is returned as it is (the same
    object: no copy, no conversion); a generic ``ColorPayload`` tagged with ``target``'s model
    is retyped over the same data. Any other is converted (``to_model``): a row holding NaN or
    inf is converted as 0 and given back as NaN, so no conversion sees a NaN or warns. The
    encoding label is not kept.

    Args:
        payload: Colours of any model, or a plain k x 3 matrix.
        target: A concrete colour type (one model), such as ``OklabColorPayload``.

    Raises:
        TypeError: If ``target`` is the generic ``ColorPayload``, which names no model.
        PayloadCoercionError: (a ValueError) if ``payload`` is not a matrix, or a plain matrix
            whose columns are not 3.
    """
    if target is ColorPayload:
        raise TypeError("as_model needs a concrete colour type (one model), not ColorPayload")
    color = ColorPayload.coerce(payload)
    assert isinstance(color, ColorPayload)  # coerce returns this type or raises
    if isinstance(color, target):
        return color
    bad = ~np.isfinite(color.data).all(axis=1)
    if bad.any():
        clean = color.detached()
        clean.data[bad] = 0.0
        color = clean
    converted = color.to_model(target)
    assert isinstance(converted, target)  # to_model builds the target type
    if bad.any():
        converted.data[bad] = np.nan
    return converted


def color_rows(payload: FramePayload, target: type[ColorPayload]) -> NDArray[np.float32]:
    """The colours of ``payload`` as rows of ``target``'s model, shape (k, target.components).

    ``as_model(payload, target).data``: one already of type ``target`` is read as it is (its
    own data, NaN kept value by value); any other is converted, a row holding NaN or inf given
    back as NaN.

    Raises:
        TypeError: If ``target`` is the generic ``ColorPayload``.
        PayloadCoercionError: (a ValueError) if it is not a matrix, or a plain matrix
            whose columns are not 3.
    """
    return np.asarray(as_model(payload, target).data, dtype=np.float32)


def picture_cells(payload: FramePayload) -> NDArray[np.float32]:
    """A picture's cells as sRGB, (N, 3), in 0..1 with NaN read as 0.

    The payload as a colour by the one coercion rule (``ColorPayload.coerce``: a plain
    N x 3 matrix is sRGB), converted to sRGB unless it is one already (``color_rows``).
    The one reading of a picture as cells (``HueHistogram`` and ``Accent`` read through it).

    Raises:
        PayloadCoercionError: (a ValueError) if it is not a matrix, or a plain matrix
            whose columns are not 3.
    """
    return np.clip(np.nan_to_num(color_rows(payload, RgbColorPayload), nan=0.0), 0.0, 1.0)
