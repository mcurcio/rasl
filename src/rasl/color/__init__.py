"""Color: the models rasl knows, converting between them, and color payloads.

- ``rasl.color.models``: model names, and each model's components: their ranges and
  which are hue angles (``MODEL_COLUMNS``, ``hue_columns``, ``clamp_to_model``), and the
  short way round the hue wheel (``difference``, ``wrap_hues``)
- ``rasl.color.convert``: ``convert(pixels, from_model, to_model)``
- ``rasl.color.base``: ``ColorPayload``, color data tagged with its model
- ``rasl.color.payloads``: one subclass per model; any of them converts to
  another with ``to_model``; ``as_model`` turns any payload into one of a given model
  (``color_rows``, its rows), ``picture_cells`` reads it as sRGB cells
- ``rasl.color.light``: a colour's largest channel in linear light (``peak_light``),
  scaling a colour's light in its own model (``scale_light``, for ``LIGHT_MODELS``) and the
  sRGB transfer function (``srgb_encode``, ``srgb_decode``)
- ``rasl.color.hue_table``: ``HueTablePayload``, a picture summed by hue, and every
  rule about it (``measure``, ``distance``, the readings)
"""

from rasl.color.base import ColorPayload
from rasl.color.convert import convert
from rasl.color.hue_table import HueTablePayload
from rasl.color.light import LIGHT_MODELS, peak_light, scale_light, srgb_decode, srgb_encode
from rasl.color.models import (
    MODEL_COLUMNS,
    Component,
    clamp_to_model,
    difference,
    hue_columns,
    normalize_model,
    wrap_hues,
)
from rasl.color.payloads import (
    HsbkColorPayload,
    HslColorPayload,
    LinearRgbColorPayload,
    OkhslColorPayload,
    OkhsvColorPayload,
    OklabColorPayload,
    OklchColorPayload,
    Rec709RgbPrimeColorPayload,
    RgbColorPayload,
    RgbwColorPayload,
    as_model,
    color_rows,
    picture_cells,
)

__all__ = [
    "LIGHT_MODELS",
    "MODEL_COLUMNS",
    "ColorPayload",
    "Component",
    "HsbkColorPayload",
    "HslColorPayload",
    "HueTablePayload",
    "LinearRgbColorPayload",
    "OkhslColorPayload",
    "OkhsvColorPayload",
    "OklabColorPayload",
    "OklchColorPayload",
    "Rec709RgbPrimeColorPayload",
    "RgbColorPayload",
    "RgbwColorPayload",
    "as_model",
    "clamp_to_model",
    "color_rows",
    "convert",
    "difference",
    "hue_columns",
    "normalize_model",
    "peak_light",
    "picture_cells",
    "scale_light",
    "srgb_decode",
    "srgb_encode",
    "wrap_hues",
]
