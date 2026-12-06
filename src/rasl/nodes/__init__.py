"""RASL Nodes - Concrete node implementations for the processing graph.

This package provides the built-in node types organized by function:

nodes/
├── effects/            - Animation and modulation nodes
│   ├── waveform.py     - WaveformNode (sine, triangle, attack_decay)
│   ├── seeded_random.py - SeededRandomNode (deterministic per-channel random)
│   ├── twinkle.py      - TwinkleEffectNode (TwinkleFOX-style modulation)
│   ├── math.py         - MathNode (element-wise operations)
│   ├── reshape.py      - ReshapeNode (regroup values into rows of N)
│   ├── select_columns.py - SelectColumnsNode (chosen columns of a matrix)
│   ├── pad_rows.py     - PadRowsNode (rows of one value appended)
│   ├── slot_picker.py  - SlotPickerNode (which windows of bins and extra rows a binned table's main parts take)
│   ├── slot_sum.py     - SlotSumNode (a binned table's rows summed over slots)
│   ├── shares.py       - SharesNode (parts of a whole as shares, with an off row)
│   ├── threshold.py    - ThresholdNode (true once below a level for a time)
│   ├── bands.py        - BandsNode (colors as share-sized bands along the string)
│   ├── allocate.py     - AllocateNode (lights shared out by shares, each keeping its color)
│   ├── energy.py       - EnergyNode (how fast a picture changes, scene cuts)
│   └── propagate.py    - PropagateNode (per-row delay, a change becomes a wave)
├── color/              - Color processing nodes
│   ├── convert.py      - Color conversion utilities
│   ├── color_node.py   - ColorNode (universal color converter)
│   ├── compose_node.py - ComposeNode (interleave inputs)
│   ├── hue_histogram.py - HueHistogramNode (a picture's hue table)
│   ├── hue_stats.py    - HueStatsNode (a hue table's measurements)
│   ├── hue_color.py    - HueColorNode (summed hue-table rows as OKLab colours, by slot kind)
│   ├── hue_distance.py - HueDistanceNode (how far apart two hue tables are)
│   ├── lift.py         - LiftNode (colours at full brightness)
│   └── accent.py       - AccentNode (a picture's most colourful lit cell)
└── debug/              - Testing and debugging nodes
    ├── console_sink.py - ConsoleSinkNode (log to console)
    └── sine_source.py  - SineSourceNode (test waveform)

Protocol nodes are in rasl.devices:
    - rasl.devices.sacn: SacnUniverseNode
    - rasl.devices.ddp: DdpSinkNode

Nodes are registered via the @node decorator and discovered by the
config loader through the registry, which imports this package as the
"rasl.nodes" entry point named "builtin". Importing it registers every
built-in node. The config base classes (BaseNodeConfig and the Source,
Transform and Sink bases) are in rasl.graph.node.

Example configuration::

    graph {
        node SacnUniverse sacnIn { universe 1; channels 510; }
        node Reshape pixels { components 3; connect sacnIn; }
        node Color toOklch oklch { connect pixels; }      # convert to OKLCH
        node Color toRgb rgb { connect toOklch; }         # and back to RGB
        node SacnUniverse sacnOut {
            universe 0;
            target "192.0.2.10";
            connect toRgb;
        }
    }
"""

# Importing a node module registers its class (@node)
from rasl.nodes.color.accent import AccentNode
from rasl.nodes.color.color_node import ColorNode
from rasl.nodes.color.compose_node import ComposeNode
from rasl.nodes.color.hue_color import HueColorNode
from rasl.nodes.color.hue_distance import HueDistanceNode
from rasl.nodes.color.hue_histogram import HueHistogramNode
from rasl.nodes.color.hue_stats import HueStatsNode
from rasl.nodes.color.lift import LiftNode
from rasl.nodes.debug.console_sink import ConsoleSinkNode
from rasl.nodes.debug.sine_source import SineSourceNode
from rasl.nodes.effects.allocate import AllocateNode
from rasl.nodes.effects.bands import BandsNode
from rasl.nodes.effects.cron import CronNode
from rasl.nodes.effects.crossfade import CrossfadeNode
from rasl.nodes.effects.energy import EnergyNode
from rasl.nodes.effects.math import MathNode
from rasl.nodes.effects.matrix_multiply import MatrixMultiplyNode
from rasl.nodes.effects.pad_rows import PadRowsNode
from rasl.nodes.effects.propagate import PropagateNode
from rasl.nodes.effects.random_map import RandomMapNode
from rasl.nodes.effects.range_map import RangeMapNode
from rasl.nodes.effects.reshape import ReshapeNode
from rasl.nodes.effects.seeded_random import SeededRandomNode
from rasl.nodes.effects.select_columns import SelectColumnsNode
from rasl.nodes.effects.shares import SharesNode
from rasl.nodes.effects.slot_picker import SlotPickerNode
from rasl.nodes.effects.slot_sum import SlotSumNode
from rasl.nodes.effects.smooth import SmoothNode
from rasl.nodes.effects.threshold import ThresholdNode
from rasl.nodes.effects.twinkle import TwinkleEffectNode
from rasl.nodes.effects.waveform import WaveformNode
from rasl.nodes.literal_node import LiteralNode

__all__ = [
    "AccentNode",
    "AllocateNode",
    "BandsNode",
    "ColorNode",
    "ComposeNode",
    "ConsoleSinkNode",
    "CronNode",
    "CrossfadeNode",
    "EnergyNode",
    "HueColorNode",
    "HueDistanceNode",
    "HueHistogramNode",
    "HueStatsNode",
    "LiftNode",
    "LiteralNode",
    "MathNode",
    "MatrixMultiplyNode",
    "PadRowsNode",
    "PropagateNode",
    "RandomMapNode",
    "RangeMapNode",
    "ReshapeNode",
    "SeededRandomNode",
    "SelectColumnsNode",
    "SharesNode",
    "SineSourceNode",
    "SlotPickerNode",
    "SlotSumNode",
    "SmoothNode",
    "ThresholdNode",
    "TwinkleEffectNode",
    "WaveformNode",
]
