"""HueStats transform node: the measurements a hue table holds, each on its own output."""

from __future__ import annotations

from rasl.color.hue_table import HUE_ROWS, ROWS, HueTablePayload
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import MatrixPayload


@node("HueStatsNode", "HueStats")
class HueStatsNode(BaseNode):
    """Reads a hue table's measurements (``rasl.color.hue_table``): no formula of its own.

    Each output is a 1 x 1 matrix unless said otherwise:

    - ``brightness`` (0..1): the lit cells' mean largest sRGB channel; 0 when none is lit.
      Multiplying full-brightness colours by it gives lights at the level the screen
      shows them.
    - ``dark`` (0..1): the part of the picture that is dark.
    - ``neutral`` (0..1): the part that is lit and neutral.
    - ``dark_depth`` (0..0.11): the dark cells' mean largest sRGB channel; 0 when none is dark.
    - ``saturation`` (>= 0): the coloured cells' chroma-weighted mean of chroma over lightness.
    - ``hues`` (360 x 1): the coloured cells' chroma share per degree, summing to the
      coloured part, so ``dark + neutral + sum(hues) == 1``.

    Every output is written on every pull once a table has come, stamped with the table's
    timestamp; nothing before.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 432; }
            node Reshape cells { components 3; connect capture; }
            node HueHistogram table { connect cells; }
            node HueStats stats { connect table; }
            node ConsoleSink level { fps 1; connect stats.brightness; }
        }
    """

    class Config(TransformNodeConfig):
        """No settings of its own."""

    inputs = PortGroup.inputs(input=InputPortSpec(HueTablePayload, count=ROWS))
    outputs = PortGroup.outputs(
        brightness=OutputPortSpec(MatrixPayload, components=1, count=1),
        dark=OutputPortSpec(MatrixPayload, components=1, count=1),
        neutral=OutputPortSpec(MatrixPayload, components=1, count=1),
        dark_depth=OutputPortSpec(MatrixPayload, components=1, count=1),
        saturation=OutputPortSpec(MatrixPayload, components=1, count=1),
        hues=OutputPortSpec(MatrixPayload, components=1, count=HUE_ROWS),
    )

    async def pull(self, tick: TickContext) -> None:
        """Write every measurement of the input's table; nothing before a table has come."""
        raise NotImplementedError
