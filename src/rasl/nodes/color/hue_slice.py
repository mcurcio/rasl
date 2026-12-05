"""HueSlice transform node: a hue table counted over given slots, as colours and shares."""

from __future__ import annotations

from collections.abc import Mapping
from typing import Literal

from pydantic import Field

from rasl.color import OklabColorPayload
from rasl.color.hue_table import ROWS, SLOT_COLUMNS, SLOTS_LAYOUT, TABLE_LAYOUT, HueTablePayload
from rasl.graph import InputSize
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import MatrixPayload


@node("HueSliceNode", "HueSlice")
class HueSliceNode(BaseNode):
    """Counts a hue table over k slots: each slot's colour and share, then an off row. No state.

    ``slots`` is k x 3 (``rasl.color.hue_table.SlotCol``), as ``HueSlots`` writes it or a
    ``literal`` gives it. A row is a hue slot when its kind is 1 and its centre and width
    are finite with ``round(width) >= 1``: it counts the table rows
    ``hue_table.slice_rows(centre, width)``. A row of kind 2 counts the neutral row. Any
    other row is empty. Slots may overlap: a cell in two slices counts in both.

    Outputs have k + 1 rows: the k slot rows in order, then the off row.

    - ``colors`` (OKLab): a hue slot's colour at its own lightness: the hue of the slice's
      summed a and b, chroma over lightness = summed ``satw`` / summed chroma, lightness =
      summed L / cells; the neutral slot's mean L, a, b; an empty row, a slot that counts
      no cell, and the off row black (L = 0).
    - ``shares`` ((k + 1) x 1, >= 0, summing to 1): a slot's cells; the off row the dark
      part (plus the uncounted part with ``uncounted off``). With ``spread`` the slots share
      the whole lit part in proportion to what they count.
    - ``uncounted`` (1 x 1, 0..1): the lit part counted to no slot.

    Every output is written on every pull once both inputs have a frame, stamped with the
    newer of their timestamps; nothing before. A pull with neither input new computes
    nothing. A config reload takes a new ``uncounted`` at once.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 432; }
            node Reshape cells { components 3; connect capture; }
            node HueHistogram table { connect cells; }
            node literal meter matrix [[1, 29, 40], [1, 142, 40], [1, 264, 40]];
            node HueSlice rgb { connect table table; connect meter slots; }
            node ConsoleSink show { fps 1; connect rgb.shares; }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of a HueSlice node."""

        uncounted: Literal["spread", "off"] = Field(
            "spread",
            description="Lit cells in no slot: 'spread' leaves them out (the slots share their part), 'off' counts them as off",
        )

    inputs = PortGroup.inputs(
        table=InputPortSpec(
            HueTablePayload,
            count=ROWS,
            description=(
                f"Hue table ({TABLE_LAYOUT}). Reads n, L, a, b, chroma and satw of the slots' rows and of row 360, "
                "n of row 361"
            ),
        ),
        slots=InputPortSpec(
            MatrixPayload, values_multiple_of=SLOT_COLUMNS, description=f"The slots to count ({SLOTS_LAYOUT})"
        ),
    )
    outputs = PortGroup.outputs(
        colors=OutputPortSpec(OklabColorPayload, description="(k + 1) x 3 OKLab: each slot's colour, then the off row (black)"),
        shares=OutputPortSpec(
            MatrixPayload, components=1, description="(k + 1) x 1, >= 0, summing to 1: each slot's part, then the off row's"
        ),
        uncounted=OutputPortSpec(
            MatrixPayload, components=1, count=1, description="1 x 1, 0..1: the lit part counted to no slot"
        ),
    )

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._topic = f"hue_slice.{self.id}"

    def update_config(self, config: Config) -> None:
        """Take a new ``uncounted`` while running."""
        raise NotImplementedError("slice B (J5)")

    def output_counts(self, inputs: Mapping[str, InputSize]) -> dict[str, int | None]:
        """``colors`` and ``shares`` have k + 1 rows, k the slots' rows (their values / 3), when the plan is built.

        None for both while the slots' size is not known.
        """
        size = inputs.get("slots")
        if size is None or size.count is None or size.components is None:
            return {"colors": None, "shares": None}
        rows = size.count * size.components // SLOT_COLUMNS + 1
        return {"colors": rows, "shares": rows}

    async def pull(self, tick: TickContext) -> None:
        """Count the table over the slots and write every output; nothing before both inputs have a frame."""
        raise NotImplementedError("slice B (J5)")
