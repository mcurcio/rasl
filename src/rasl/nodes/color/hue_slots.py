"""HueSlots transform node: which slices of the hue wheel (and whether the neutral cells) a hue table's main colours take."""

from __future__ import annotations

from pydantic import Field

from rasl.color.hue_table import ROWS, SLOT_COLUMNS, SLOTS_LAYOUT, TABLE_LAYOUT, HueTablePayload
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import MatrixPayload


@node("HueSlotsNode", "HueSlots")
class HueSlotsNode(BaseNode):
    """Picks a hue table's ``count`` main colours (slots), each keeping its row: the decision, not the colours.

    A hue slot is a slice of the hue wheel ``slice_width`` degrees wide, centred on one of
    the table's top hues; each hue row scores ``cells x (1 + vividness x mean chroma /
    0.2)``. Slices go where they hold the most score, centres at least ``slice_width``
    apart, so hues closer than that share one slot. A slice counts only when it covers at
    least ``min_coverage`` of the whole picture. The neutral cells are one more candidate,
    scored and kept the same way. A slot already shown has an edge of ``stickiness``: its
    score counts that many times over, it stays while it covers ``min_coverage /
    stickiness``, and its slice stays put until one within ``slice_width`` of it scores
    ``stickiness`` times higher. When no candidate reaches ``min_coverage`` but part of the
    picture is lit, the best one is taken anyway: a lit picture never shows all off.

    A slot keeps its row while it lasts; a new one takes a row its own kind freed in the
    same table (the nearest hue; the neutral slot's row), else the lowest free. Decisions
    move once per new table (a new timestamp): re-reads of a table change nothing.

    ``slots`` (``count`` x 3, ``rasl.color.hue_table.SlotCol``): per row its kind
    (``SlotKind``: 0 empty, 1 hue, 2 neutral), a hue slot's centre in degrees (its centre
    row, 0..359; NaN for any other kind) and its width in degrees (``slice_width``; NaN for
    any other kind). ``HueSlice`` turns a table and these rows into colours and shares; a
    ``literal`` of the same layout is a fixed hue meter. Written on every pull once a table
    has come, stamped with that table's timestamp; nothing before.

    A config reload takes new ``slice_width``, ``min_coverage``, ``vividness`` and
    ``stickiness`` at once, keeping the slots; ``count`` fixes the output size when the
    graph is built, so a reload that changes it is refused whole.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 432; }
            node Reshape cells { components 3; connect capture; }
            node HueHistogram table { connect cells; }
            node HueSlots slots { count 4; slice_width 22; connect table; }
            node HueSlice slice { connect table table; connect slots slots; }
            node ConsoleSink show { fps 1; connect slice.shares; }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of a HueSlots node."""

        count: int = Field(4, ge=1, le=64, description="How many colour slots (rows of slots)")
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
        stickiness: float = Field(
            1.2,
            ge=1.0,
            le=3.0,
            description=(
                "Edge a slot already shown has over a newcomer, a nearby better slice and the coverage limit: "
                "1 follows at once (and flickers on noise), higher holds slots longer"
            ),
        )

    inputs = PortGroup.inputs(
        table=InputPortSpec(
            HueTablePayload,
            count=ROWS,
            description=f"Hue table ({TABLE_LAYOUT}). Reads n and chroma of rows 0-360, n of row 361",
        )
    )
    outputs = PortGroup.outputs(
        slots=OutputPortSpec(MatrixPayload, components=SLOT_COLUMNS, description=f"The slots ({SLOTS_LAYOUT})")
    )

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._count = int(config.count)
        self.outputs = PortGroup.outputs(
            slots=OutputPortSpec(
                MatrixPayload, components=SLOT_COLUMNS, count=self._count, description=f"The slots ({SLOTS_LAYOUT})"
            )
        )
        self._topic = f"hue_slots.{self.id}"

    def update_config(self, config: Config) -> None:
        """Take new settings while running, keeping the slots.

        Raises:
            ValueError: If ``count`` changed: no setting is taken; restart the node to change it.
        """
        raise NotImplementedError("slice B (J5, J9)")

    async def pull(self, tick: TickContext) -> None:
        """On a new table, move the slots; then write ``slots``. Nothing before a table has come."""
        raise NotImplementedError("slice B (J5, J9)")
