"""Color processing nodes and utilities.

This package contains nodes for color space conversion and composition,
as well as the color conversion utilities.

Nodes:
    - ColorNode: Universal color space converter
    - ColorCorrectionNode: Per-LED-type color correction
    - ComposeNode: Interleave multiple inputs into color output
    - HueHistogramNode: A picture summed by hue into a hue table
    - HueStatsNode: A hue table's measurements (brightness, dark, neutral, ...)
    - HueSlicesNode: A hue table's main colours, their rows and shares
    - HueDistanceNode: How far apart two hue tables are
    - LiftNode: Colours raised to full brightness, hue kept
    - AccentNode: A picture's most colourful lit cell
    - PaletteNode: A picture's main colors, ranked by share and chroma

Utilities:
    - MODELS: Set of supported color model names
    - DEFAULT_MODEL: Default color model (oklch)
"""

from rasl.nodes.color.accent import AccentNode
from rasl.nodes.color.color_node import ColorNode
from rasl.nodes.color.compose_node import ComposeNode
from rasl.nodes.color.correction_node import ColorCorrectionNode
from rasl.nodes.color.hue_distance import HueDistanceNode
from rasl.nodes.color.hue_histogram import HueHistogramNode
from rasl.nodes.color.hue_slices import HueSlicesNode
from rasl.nodes.color.hue_stats import HueStatsNode
from rasl.nodes.color.lift import LiftNode
from rasl.nodes.color.palette import PaletteNode

__all__ = [
    "AccentNode",
    "ColorNode",
    "ColorCorrectionNode",
    "ComposeNode",
    "HueDistanceNode",
    "HueHistogramNode",
    "HueSlicesNode",
    "HueStatsNode",
    "LiftNode",
    "PaletteNode",
]
