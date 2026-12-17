"""SlotSum transform node: a binned table's rows summed over given slots."""

from __future__ import annotations

from collections.abc import Mapping

import numpy as np
from pydantic import Field

from rasl.graph import InputCountError, InputSize
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame, MatrixPayload
from rasl.signal.bins import SLOT_COLUMNS, SLOTS_LAYOUT, Binning, slot_sums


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

    Example config (a fixed red and blue meter, and the neutral row):
        graph {
            node literal pic color:srgb [[1, 0, 0], [1, 0, 0], [0, 0, 1], [0.5, 0.5, 0.5], [0, 0, 0]];
            node HueHistogram table { connect pic; }
            node literal meter matrix [[1, 0.0819, 0.111], [1, 0.7347, 0.111], [2, 0, 0]];
            node SlotSum sums { extras 2; connect table table; connect meter slots; }
            node ConsoleSink show { fps 1; connect sums; }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of a SlotSum node."""

        extras: int = Field(
            0, ge=0, description="Rows after the bins that are extra rows (picked one by one)"
        )
        circular: bool = Field(True, description="Whether position 1 wraps to 0 (an angle, such as hue)")

    inputs = PortGroup.inputs(
        table=InputPortSpec(
            MatrixPayload,
            description="R x C binned table: rows 0..R - extras - 1 are bins over 0..1, the rest extra rows",
        ),
        slots=InputPortSpec(
            MatrixPayload, components=SLOT_COLUMNS, description=f"The slots ({SLOTS_LAYOUT})"
        ),
    )
    outputs = PortGroup.outputs(
        sums=OutputPortSpec(
            MatrixPayload,
            description="k x C: each slot's table rows summed column by column (zeros for none)",
        )
    )

    def __init__(self, config: Config) -> None:
        """Take the settings."""
        super().__init__(config)
        self._extras = int(config.extras)
        self._circular = bool(config.circular)
        self._topic = f"slot_sum.{self.id}"

    def output_counts(self, inputs: Mapping[str, InputSize]) -> dict[str, InputSize]:
        """``sums`` has the slots' rows and the table's columns, when the plan is built (unknown parts None).

        Raises:
            InputCountError: On ``table``, when its rows are known and leave no bin
                (rows - ``extras`` under 1).
        """
        table, slots = inputs.get("table"), inputs.get("slots")
        if table is not None and table.count is not None and table.count - self._extras < 1:
            raise InputCountError(
                "table",
                f"SlotSum {self.id}: a table of {table.count} rows with extras {self._extras} leaves no bin",
            )
        return {
            "sums": InputSize(
                None if slots is None else slots.count, None if table is None else table.components
            )
        }

    async def pull(self, tick: TickContext) -> None:
        """Sum the table over the slots (``bins.slot_sums``) and write ``sums``; nothing before both have a frame.

        Raises:
            ValueError: If the slots are not k x 3, or the table leaves no bin (rows the
                graph could not check when it was built).
        """
        table, slots = self.inputs.table.read(), self.inputs.slots.read()
        if table is None or slots is None:
            return
        values = np.asarray(table.payload.data, dtype=np.float64)
        try:
            binning = Binning.from_rows(values.shape[0], self._extras, self._circular)
            sums = slot_sums(values, np.asarray(slots.payload.data, dtype=np.float64), binning)
        except ValueError as error:
            raise ValueError(f"SlotSum {self.id}: {error}") from error
        self.outputs.sums.write(
            Frame(
                topic=self._topic,
                timestamp=max(table.timestamp, slots.timestamp),
                payload=MatrixPayload(sums.astype(np.float32)),
                metadata=self._metadata,
            )
        )
