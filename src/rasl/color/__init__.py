"""Color: the models rasl knows, converting between them, and color payloads.

- ``rasl.color.models``: model names and component counts
- ``rasl.color.convert``: ``convert(pixels, from_model, to_model)``
- ``rasl.color.base``: ``ColorPayload``, color data tagged with its model
- ``rasl.color.payloads``: one subclass per model; any of them converts to
  another with ``to_model``; ``color_rows`` reads any payload as colours of one model,
  ``picture_cells`` as sRGB cells
- ``rasl.color.hue_table``: ``HueTablePayload``, a picture summed by hue, and every
  rule about it (``measure``, ``distance``, the readings)
"""

from rasl.color.base import ColorPayload
from rasl.color.convert import convert
from rasl.color.hue_table import HueTablePayload
from rasl.color.models import normalize_model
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
    color_rows,
    picture_cells,
)

__all__ = [
    "ColorPayload",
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
    "color_rows",
    "convert",
    "normalize_model",
    "picture_cells",
]
