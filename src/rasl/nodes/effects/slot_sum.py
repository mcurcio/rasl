"""SlotSum transform node: a binned table's rows summed over given slots."""

from __future__ import annotations

from collections.abc import Mapping

from pydantic import Field

from rasl.graph import InputSize
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import MatrixPayload
from rasl.signal.bins import SLOT_COLUMNS, SLOTS_LAYOUT


@node("SlotSumNode", "SlotSum")
class SlotSumNode(BaseNode):
    """Sums a binned table's rows over k slots, column by column: the segment sum. No state.

    ``table`` is R x C: its first R - ``extras`` rows are bins over 0..1 (wrapping when
    ``circular``), the rest extra rows (``rasl.signal.bins``). ``slots`` is k x 3
    (``rasl.signal.bins.SlotCol``), as ``SlotPicker`` writes it or a ``literal`` gives it.
    ``sums`` row j is the sum of the table rows slot j names (``bins.slot_rows``): a window
    of bins, one extra row, or none (a row of zeros for an empty or malformed slot, a degree
    literal included). Slots may overlap. A hue table is one such table (``extras 2``).

    Computed on every pull once both inputs have a frame, stamped with the newer of their
    timestamps; nothing before. Any setting change rebuilds the node (it holds no state).
    """

    class Config(TransformNodeConfig):
        """Settings of a SlotSum node."""

        extras: int = Field(0, ge=0, description="Rows after the bins that are extra rows (picked one by one)")
        circular: bool = Field(True, description="Whether position 1 wraps to 0 (an angle, such as hue)")

    inputs = PortGroup.inputs(
        table=InputPortSpec(
            MatrixPayload,
            description="R x C binned table: rows 0..R - extras - 1 are bins over 0..1, the rest extra rows",
        ),
        slots=InputPortSpec(MatrixPayload, components=SLOT_COLUMNS, description=f"The slots ({SLOTS_LAYOUT})"),
    )
    outputs = PortGroup.outputs(
        sums=OutputPortSpec(
            MatrixPayload, description="k x C: each slot's table rows summed column by column (zeros for none)"
        )
    )

    def __init__(self, config: Config) -> None:
        """Take the settings."""
        raise NotImplementedError

    def output_counts(self, inputs: Mapping[str, InputSize]) -> dict[str, InputSize]:
        """``sums`` has the slots' rows and the table's columns, when the plan is built (unknown parts None).

        Raises:
            InputCountError: On ``table``, when its rows are known and leave no bin
                (rows - ``extras`` under 1).
        """
        raise NotImplementedError

    async def pull(self, tick: TickContext) -> None:
        """Sum the table over the slots (``bins.slot_sums``) and write ``sums``; nothing before both have a frame.

        Raises:
            ValueError: If the slots are not k x 3, or the table leaves no bin (rows the
                graph could not check when it was built).
        """
        raise NotImplementedError
