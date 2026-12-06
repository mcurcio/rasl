"""HueColor transform node: summed hue-table rows as OKLab colours, by slot kind."""

from __future__ import annotations

from collections.abc import Mapping

from rasl.color import OklabColorPayload
from rasl.color.hue_table import COLUMNS
from rasl.graph import InputSize
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import MatrixPayload
from rasl.signal.bins import SLOT_COLUMNS, SLOTS_LAYOUT


@node("HueColorNode", "HueColor")
class HueColorNode(BaseNode):
    """Turns k summed hue-table rows into k OKLab colours, each by its slot's kind. No state.

    ``sums`` row j is slot j's hue-table rows summed (``SlotSum`` over a hue table:
    ``rasl.color.hue_table.Col`` columns); ``slots`` are the same k slots, of which only the
    kind is read (``rasl.signal.bins.slot_kind``). A range slot's colour keeps its saturation:
    lightness = summed L / cells, chroma over lightness = summed ``satw`` / summed chroma, hue
    = the hue of the summed a and b. An extra-row slot's colour is the mean colour: summed
    (L, a, b) / cells. An empty slot, and one whose cells are 1e-9 or less, is black (L = 0)
    (``hue_table.slot_colors``).

    Computed on every pull once both inputs have a frame, stamped with the newer of their
    timestamps; nothing before.
    """

    class Config(TransformNodeConfig):
        """Settings of a HueColor node: none beyond those every node takes."""

    inputs = PortGroup.inputs(
        sums=InputPortSpec(
            MatrixPayload,
            components=COLUMNS,
            description="k x 7: each slot's hue-table rows summed (n, peak, L, a, b, chroma, satw)",
        ),
        slots=InputPortSpec(
            MatrixPayload, components=SLOT_COLUMNS, description=f"The same k slots ({SLOTS_LAYOUT}); kind read only"
        ),
    )
    outputs = PortGroup.outputs(
        out=OutputPortSpec(OklabColorPayload, count_of="sums", description="k x 3 OKLab: each slot's colour")
    )

    def __init__(self, config: Config) -> None:
        """Take the settings."""
        raise NotImplementedError

    def output_counts(self, inputs: Mapping[str, InputSize]) -> dict[str, InputSize]:
        """Check that ``sums`` and ``slots`` have one row count when the plan is built; ``out`` follows ``sums``.

        Raises:
            InputCountError: On ``slots``, when both counts are known and differ.
        """
        raise NotImplementedError

    async def pull(self, tick: TickContext) -> None:
        """Write each slot's colour (``hue_table.slot_colors``); nothing before both inputs have a frame.

        Raises:
            ValueError: If ``sums`` is not k x 7 or ``slots`` not k x 3 with the same k (shapes
                the graph could not check when it was built).
        """
        raise NotImplementedError
