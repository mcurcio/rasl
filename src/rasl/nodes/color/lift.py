"""Lift transform node: colours raised to full brightness, hue and saturation kept."""

from __future__ import annotations

from rasl.color import ColorPayload, RgbColorPayload
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import MatrixPayload


@node("LiftNode", "Lift")
class LiftNode(BaseNode):
    """Scales each colour until its largest sRGB channel is 1: the same light, at full brightness.

    The scaling is done in linear light with no clip above 1, so a colour inside the sRGB
    gamut keeps its OKLCH hue and its chroma over lightness exactly. The one clip:
    negative (out of gamut) linear channels go to 0 first, which can move the hue a
    little. A black row (every channel 0, or L = 0), and a row holding NaN, comes out black.

    The input is a color payload of any model, or a plain k x 3 matrix taken as sRGB; the
    output is k x 3 sRGB, written whenever the input has a frame, stamped with its timestamp.

    Example config:
        graph {
            node literal dim color:srgb [[0.2, 0.1, 0.05], [0, 0, 0]];
            node Lift full { connect dim; }
            node ConsoleSink show { fps 1; connect full; }
        }
    """

    class Config(TransformNodeConfig):
        """No settings of its own."""

    inputs = PortGroup.inputs(input=InputPortSpec((ColorPayload, MatrixPayload)))
    outputs = PortGroup.outputs(out=OutputPortSpec(RgbColorPayload, count_of="input"))

    async def pull(self, tick: TickContext) -> None:
        """Write the input's colours at full brightness; nothing when it has no frame.

        Raises:
            ValueError: If the input is a plain matrix that is not k x 3.
        """
        raise NotImplementedError
