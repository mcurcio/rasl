"""Accent transform node: a picture's single most colourful lit cell."""

from __future__ import annotations

from rasl.color import ColorPayload, RgbColorPayload
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import MatrixPayload


@node("AccentNode", "Accent")
class AccentNode(BaseNode):
    """The cell of highest OKLCH chroma that is not dark (``hue_table.is_dark``), as it came in.

    When every cell is dark, the most colourful of them all. Taken from the newest
    picture, not smoothed. The input is read as ``HueHistogram`` reads it: a color payload
    of any model, or a plain N x 3 matrix taken as sRGB (clipped to 0..1, NaN read as 0).
    ``out`` (1 x 3 sRGB) is written on every pull once a picture has come, stamped with
    that picture's timestamp; nothing before. An empty picture writes nothing new.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 432; }
            node Reshape cells { components 3; connect capture; }
            node Accent sparkle { connect cells; }
            node ConsoleSink show { fps 1; connect sparkle; }
        }
    """

    class Config(TransformNodeConfig):
        """No settings of its own."""

    inputs = PortGroup.inputs(input=InputPortSpec((MatrixPayload, ColorPayload)))
    outputs = PortGroup.outputs(out=OutputPortSpec(RgbColorPayload, count=1))

    async def pull(self, tick: TickContext) -> None:
        """On a new picture, find its accent; then write it.

        Raises:
            ValueError: If the input is a plain matrix that is not N x 3.
        """
        raise NotImplementedError
