"""Effect nodes for animation and modulation.

This package contains nodes for generating animated effects:
    - AllocateNode: Shares a string's lights out among a few colors by their shares, each light sticky
    - BandsNode: Lays a few colors along the string as bands sized by their shares
    - EnergyNode: How fast a picture changes, and when it cuts to a new scene
    - PropagateNode: Delays each row more than the one before, turning a change into a wave
    - WaveformNode: Configurable waveform generator (sine, triangle, attack_decay)
    - SeededRandomNode: Deterministic per-channel random values
    - TwinkleEffectNode: TwinkleFOX-style brightness modulation
    - MathNode: Element-wise math operations
    - RangeMapNode: Per-channel range remapping
    - MatrixMultiplyNode: Fixed matrix channel mixing
    - ReshapeNode: Regroups a matrix's values into rows of a set width
    - SelectColumnsNode: Chosen columns of a matrix, as a plain matrix
    - PadRowsNode: A matrix with rows of one value appended
    - SlotPickerNode: Which windows of bins (and extra rows) a binned table's main parts take, each keeping its row
    - SlotSumNode: A binned table's rows summed over slots
    - SharesNode: Parts of a whole as shares, with an off row for the rest
    - ThresholdNode: True once a matrix has stayed below a level for a set time
"""

from rasl.nodes.effects.allocate import AllocateNode
from rasl.nodes.effects.bands import BandsNode
from rasl.nodes.effects.cron import CronNode
from rasl.nodes.effects.crossfade import CrossfadeNode
from rasl.nodes.effects.energy import EnergyNode
from rasl.nodes.effects.math import MathNode
from rasl.nodes.effects.matrix_multiply import MatrixMultiplyNode
from rasl.nodes.effects.pad_rows import PadRowsNode
from rasl.nodes.effects.propagate import PropagateNode
from rasl.nodes.effects.range_map import RangeMapNode
from rasl.nodes.effects.reshape import ReshapeNode
from rasl.nodes.effects.select_columns import SelectColumnsNode
from rasl.nodes.effects.shares import SharesNode
from rasl.nodes.effects.slot_picker import SlotPickerNode
from rasl.nodes.effects.slot_sum import SlotSumNode
from rasl.nodes.effects.threshold import ThresholdNode
from rasl.nodes.effects.twinkle import TwinkleEffectNode
from rasl.nodes.effects.waveform import WaveformNode

__all__ = [
    "AllocateNode",
    "BandsNode",
    "CronNode",
    "CrossfadeNode",
    "EnergyNode",
    "MatrixMultiplyNode",
    "MathNode",
    "PadRowsNode",
    "PropagateNode",
    "RangeMapNode",
    "ReshapeNode",
    "SelectColumnsNode",
    "SharesNode",
    "SlotPickerNode",
    "SlotSumNode",
    "ThresholdNode",
    "TwinkleEffectNode",
    "WaveformNode",
]
