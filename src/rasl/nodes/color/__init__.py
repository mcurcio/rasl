"""Color processing nodes and utilities.

This package contains nodes for color space conversion and composition,
as well as the color conversion utilities.

Nodes:
    - ColorNode: Universal color space converter
    - ColorCorrectionNode: Per-LED-type color correction
    - ComposeNode: Interleave multiple inputs into color output
    - PaletteNode: A picture's main colors, ranked by share and chroma

Utilities:
    - MODELS: Set of supported color model names
    - DEFAULT_MODEL: Default color model (oklch)
"""

from rasl.nodes.color.color_node import ColorNode
from rasl.nodes.color.compose_node import ComposeNode
from rasl.nodes.color.correction_node import ColorCorrectionNode
from rasl.nodes.color.palette import PaletteNode

__all__ = [
    "ColorNode",
    "ColorCorrectionNode",
    "ComposeNode",
    "PaletteNode",
]
