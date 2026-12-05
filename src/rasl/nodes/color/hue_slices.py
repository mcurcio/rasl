"""HueSlices transform node: a hue table's main colours, each counted over a slice of the hue wheel."""

from __future__ import annotations

from typing import Literal

from pydantic import Field

from rasl.color import OklabColorPayload
from rasl.color.hue_table import ROWS, HueTablePayload
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import MatrixPayload

KEEP_MARGIN = 1.2
"""Edge a slot already shown has: over a newcomer, and its place over a nearby better one.

Its score counts this many times over and it stays while it covers ``min_coverage /
KEEP_MARGIN`` of the picture, so a slot at the last place or at the coverage limit does
not come and go; and its slice stays put until one within ``slice_width`` of it scores
this many times higher, so noise on a gradient does not move it.
"""

CHROMA_SCALE = 0.2
"""OKLCH chroma that doubles a candidate's score at vividness 1 (about a vivid sRGB colour)."""

EMPTY_KIND, HUE_KIND, NEUTRAL_KIND, OFF_KIND = 0, 1, 2, 3
"""The values of the ``kinds`` output: an empty row, a hue slot, the neutral slot, the off row."""


@node("HueSlicesNode", "HueSlices")
class HueSlicesNode(BaseNode):
    """Picks a hue table's ``count`` main colours (slots), and the part of the picture each one lights.

    A hue slot is a slice of the hue wheel ``slice_width`` degrees wide, centred on one of
    the table's top hues; each hue row scores ``cells x (1 + vividness x mean chroma /
    0.2)``. Slices go where they hold the most score, centres at least ``slice_width``
    apart, so hues closer than that share one slot. A slice counts only when it covers at
    least ``min_coverage`` of the whole picture. The neutral cells are one more candidate,
    scored and margined the same way. A slot already shown has an edge of 1.2 (its score,
    its coverage limit, and its place against a better slice nearby). When no candidate
    reaches ``min_coverage`` but part of the picture is lit, the best one is taken anyway:
    a lit picture never shows all off.

    Every output has a fixed size of ``count + 1`` rows (1 for ``uncounted``): ``count``
    slot rows, then the off row. A slot keeps its row while it lasts; a new one takes a
    row its own kind freed in the same table (the nearest hue; the neutral slot's row),
    else the lowest free. Decisions move once per new table (a new timestamp): re-reads
    of a table change nothing.

    - ``colors`` (OKLab): a hue slot's colour at its own lightness: the hue of the slice's
      summed a and b, chroma over lightness = summed ``SATW`` / summed chroma, lightness =
      summed L / cells; the neutral slot's mean L, a, b; empty and off rows black (L = 0).
    - ``shares`` (>= 0, summing to 1): a slot's cells; the off row the dark part (plus the
      uncounted part with ``uncounted off``). With ``spread`` the slots shown share the
      whole lit part in proportion to what they count.
    - ``uncounted`` (1 x 1, 0..1): the lit part counted to no slot.
    - ``kinds``: 0 empty, 1 hue slot, 2 neutral slot, 3 off row.
    - ``centres``: a hue slot's slice centre in degrees, 0..359; 0 for any other row.

    Every output is written on every pull once a table has come; nothing before. A config
    reload takes new ``slice_width``, ``min_coverage``, ``vividness`` and ``uncounted`` at
    once, keeping the slots; ``count`` fixes the output sizes when the graph is built, so
    a reload that changes it is refused whole.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 432; }
            node Reshape cells { components 3; connect capture; }
            node HueHistogram table { connect cells; }
            node HueSlices slots { count 4; slice_width 22; connect table; }
            node ConsoleSink show { fps 1; connect slots.shares; }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of a HueSlices node."""

        count: int = Field(4, ge=1, le=64, description="How many colour slots (plus one off row)")
        slice_width: int = Field(
            22,
            ge=5,
            le=120,
            description="Degrees of hue each slot's slice covers, centred on its hue; slices never overlap",
        )
        min_coverage: float = Field(
            0.03,
            ge=0.0,
            le=1.0,
            description="Least part of the whole picture a slice, or the neutral cells, must cover to take a slot",
        )
        vividness: float = Field(
            1.0,
            ge=0.0,
            le=4.0,
            description="How much chroma raises a candidate's score; 0 ranks by coverage alone",
        )
        uncounted: Literal["spread", "off"] = Field(
            "spread",
            description="Lit cells with no slot: 'spread' leaves them out (the slots share their part), 'off' counts them as off",
        )

    inputs = PortGroup.inputs(input=InputPortSpec(HueTablePayload, count=ROWS))
    outputs = PortGroup.outputs(
        colors=OutputPortSpec(OklabColorPayload),
        shares=OutputPortSpec(MatrixPayload, components=1),
        uncounted=OutputPortSpec(MatrixPayload, components=1, count=1),
        kinds=OutputPortSpec(MatrixPayload, components=1),
        centres=OutputPortSpec(MatrixPayload, components=1),
    )

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._count = int(config.count)
        rows = self._count + 1
        self.outputs = PortGroup.outputs(
            colors=OutputPortSpec(OklabColorPayload, count=rows),
            shares=OutputPortSpec(MatrixPayload, components=1, count=rows),
            uncounted=OutputPortSpec(MatrixPayload, components=1, count=1),
            kinds=OutputPortSpec(MatrixPayload, components=1, count=rows),
            centres=OutputPortSpec(MatrixPayload, components=1, count=rows),
        )

    def update_config(self, config: Config) -> None:
        """Take new settings while running, keeping the slots.

        Raises:
            ValueError: If ``count`` changed: no setting is taken; restart the node to change it.
        """
        raise NotImplementedError

    async def pull(self, tick: TickContext) -> None:
        """On a new table, move the slots; then write every output."""
        raise NotImplementedError
