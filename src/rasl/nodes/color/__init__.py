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
    - HueSlotsNode: Which slices of the hue wheel a hue table's main colours take
    - HueSliceNode: A hue table counted over given slots, as colours and shares
    - HueDistanceNode: How far apart two hue tables are
    - LiftNode: Colours raised to full brightness, hue kept
    - AccentNode: A picture's most colourful lit cell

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
from rasl.nodes.color.hue_slice import HueSliceNode
from rasl.nodes.color.hue_slices import HueSlicesNode
from rasl.nodes.color.hue_slots import HueSlotsNode
from rasl.nodes.color.hue_stats import HueStatsNode
from rasl.nodes.color.lift import LiftNode

__all__ = [
    "AccentNode",
    "ColorNode",
    "ColorCorrectionNode",
    "ComposeNode",
    "HueDistanceNode",
    "HueHistogramNode",
    "HueSliceNode",
    "HueSlicesNode",
    "HueSlotsNode",
    "HueStatsNode",
    "LiftNode",
]
