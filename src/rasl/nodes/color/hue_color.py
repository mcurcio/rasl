"""HueColor transform node: summed hue-table rows as OKLab colours, by slot kind."""

from __future__ import annotations

from collections.abc import Mapping

import numpy as np

from rasl.color import OklabColorPayload
from rasl.color.hue_table import COLUMNS, slot_colors
from rasl.graph import InputCountError, InputSize
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame, MatrixPayload
from rasl.signal.bins import SLOT_COLUMNS, SLOTS_LAYOUT, slot_kind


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
    timestamps; nothing before. It holds no state and has no settings of its own.

    Example config:
        graph {
            node literal pic color:srgb [[1, 0, 0], [1, 0, 0], [0, 0, 1], [0.5, 0.5, 0.5], [0, 0, 0]];
            node HueHistogram table { connect pic; }
            node literal meter matrix [[1, 0.0819, 0.111], [1, 0.7347, 0.111], [2, 0, 0]];
            node SlotSum sums { extras 2; connect table table; connect meter slots; }
            node HueColor colors { connect sums sums; connect meter slots; }
            node Lift lift { connect colors; }
            node ConsoleSink show { fps 1; connect lift; }
        }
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
            MatrixPayload,
            components=SLOT_COLUMNS,
            description=f"The same k slots ({SLOTS_LAYOUT}); kind read only",
        ),
    )
    outputs = PortGroup.outputs(
        out=OutputPortSpec(OklabColorPayload, count_of="sums", description="k x 3 OKLab: each slot's colour")
    )

    def __init__(self, config: Config) -> None:
        """Take the settings."""
        super().__init__(config)
        self._topic = f"hue_color.{self.id}"

    def output_counts(self, inputs: Mapping[str, InputSize]) -> dict[str, InputSize]:
        """Check that ``sums`` and ``slots`` have one row count when the plan is built; ``out`` follows ``sums``.

        Raises:
            InputCountError: On ``slots``, when both counts are known and differ.
        """
        sums, slots = inputs.get("sums"), inputs.get("slots")
        count = None if sums is None else sums.count
        if count is not None and slots is not None and slots.count is not None and slots.count != count:
            raise InputCountError(
                "slots",
                f"HueColor {self.id}: sums has {count} rows and slots {slots.count}; they are one row per slot",
            )
        return {"out": InputSize(count, 3)}

    async def pull(self, tick: TickContext) -> None:
        """Write each slot's colour (``hue_table.slot_colors``); nothing before both inputs have a frame.

        Raises:
            ValueError: If ``sums`` is not k x 7 or ``slots`` not k x 3 with the same k (shapes
                the graph could not check when it was built).
        """
        sums, slots = self.inputs.sums.read(), self.inputs.slots.read()
        if sums is None or slots is None:
            return
        values, kinds = sums.payload.data, slots.payload.data
        if kinds.ndim != 2 or kinds.shape[1] != SLOT_COLUMNS or kinds.shape[0] != values.shape[0]:
            raise ValueError(
                f"HueColor {self.id}: slots are k x {SLOT_COLUMNS} for k x {COLUMNS} sums, "
                f"got {kinds.shape} for {values.shape}"
            )
        try:
            colors = slot_colors(values.astype(np.float64), [slot_kind(slot) for slot in kinds])
        except ValueError as error:
            raise ValueError(f"HueColor {self.id}: {error}") from error
        self.outputs.out.write(
            Frame(
                topic=self._topic,
                timestamp=max(sums.timestamp, slots.timestamp),
                payload=OklabColorPayload(colors.astype(np.float32)),
                metadata=self._metadata,
            )
        )
