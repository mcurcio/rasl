"""HueHistogram transform node: one picture in, its hue table out."""

from __future__ import annotations

from pydantic import Field

from rasl.color import ColorPayload
from rasl.color.hue_table import ROWS, HueTablePayload
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import MatrixPayload


@node("HueHistogramNode", "HueHistogram")
class HueHistogramNode(BaseNode):
    """Sums a picture's cells by hue into a hue table (``rasl.color.hue_table.measure``).

    Each cell is dark (largest sRGB channel under 0.11), neutral (lit, with OKLCH chroma
    under ``min_saturation`` times its lightness: grey, white, a faint tint) or coloured,
    in the hue row of its OKLCH hue, one per degree.

    The input is a color payload of any model, or a plain matrix of N x 3 rows taken as
    sRGB (values outside 0..1 are clipped, NaN read as 0). A new picture is one whose
    timestamp differs from the last one seen. ``out`` is written on every pull once a
    picture has come, stamped with that picture's timestamp, so a re-read of the same
    picture is not new to the nodes after this one; nothing is written before. An empty
    picture writes nothing new (the last table holds).

    A config reload takes a new ``min_saturation`` from the next picture on.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 432; }
            node Reshape cells { components 3; connect capture; }
            node HueHistogram table { min_saturation 0.07; connect cells; }
            node ConsoleSink show { fps 1; connect table; }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of a HueHistogram node."""

        min_saturation: float = Field(
            0.07,
            ge=0.02,
            le=0.5,
            description=(
                "OKLCH chroma over lightness under which a lit cell counts as neutral (grey, white, a faint tint); "
                "at least 0.02, above 8-bit grey noise"
            ),
        )

    inputs = PortGroup.inputs(input=InputPortSpec((MatrixPayload, ColorPayload)))
    outputs = PortGroup.outputs(out=OutputPortSpec(HueTablePayload, count=ROWS))

    def update_config(self, config: Config) -> None:
        """Take a new ``min_saturation`` while running."""
        raise NotImplementedError

    async def pull(self, tick: TickContext) -> None:
        """On a new picture, measure it; then write its table to ``out``.

        Raises:
            ValueError: If the input is a plain matrix that is not N x 3.
        """
        raise NotImplementedError
