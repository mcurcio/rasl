"""SlotPicker transform node: which windows of bins (and which extra rows) a binned table's main parts take."""

from __future__ import annotations

from collections.abc import Mapping
from typing import Final

from pydantic import Field

from rasl.graph import InputSize
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import MatrixPayload
from rasl.signal.bins import SLOT_COLUMNS, SLOTS_LAYOUT

DEFAULT_WIDTH: Final = 22 / 360
"""Default window width, a fraction of the range: 22 degrees of hue, in turns."""

MIN_WIDTH: Final = 5 / 360
"""Least window width: 5 degrees of hue, in turns."""

MAX_WIDTH: Final = 1 / 3
"""Most window width: a third of the range (120 degrees of hue)."""


@node("SlotPickerNode", "SlotPicker")
class SlotPickerNode(BaseNode):
    """Picks a binned table's ``count`` main parts (slots), each keeping its row: the decision, not the sums.

    ``cover`` and ``score`` are R x 1 on the same rows: the first R - ``extras`` are bins over
    0..1 (wrapping when ``circular``), the rest extra rows (``rasl.signal.bins``). A slot is a
    window ``width`` wide (rounded to whole bins) or one extra row. Windows go where they hold
    the most score, centres at least ``width`` apart; extra rows compete without a window. A
    slot needs ``min_coverage`` of cover; a shown one has an edge of ``stickiness``. When none
    reaches ``min_coverage``, the best one is taken anyway; when the cover sums to
    ``bins.PART_EPS`` or less, every slot is empty (``bins.pick``). A slot keeps its row while
    it lasts; a new one takes a row its kind freed (``bins.assign``).

    ``slots`` (``count`` x 3, ``bins.SlotCol``, written by ``bins.encode_slots``): a window's
    centre bin centre and its width, as fractions; an extra row's index. Decisions move once
    per new pair of input timestamps; ``slots`` is written on every pull once both inputs have
    come, stamped with the newer timestamp of the inputs it was decided on; nothing before.

    A reload takes new ``width``, ``min_coverage`` and ``stickiness`` in place from the next
    decision on, keeping the slots; one that changes ``count``, ``extras`` or ``circular`` is
    refused whole (the held rows name bins of the old layout).
    """

    class Config(TransformNodeConfig):
        """Settings of a SlotPicker node."""

        count: int = Field(4, ge=1, le=64, description="How many slots (rows of slots)")
        extras: int = Field(0, ge=0, description="Rows after the bins that are extra rows (each competes alone)")
        circular: bool = Field(True, description="Whether position 1 wraps to 0 (an angle, such as hue)")
        width: float = Field(
            DEFAULT_WIDTH,
            ge=MIN_WIDTH,
            le=MAX_WIDTH,
            description="Each window's width, a fraction of the range (turns for hue), rounded to whole bins",
        )
        min_coverage: float = Field(
            0.03, ge=0.0, le=1.0, description="Least cover (sum of cover over its rows) a slot needs to be taken"
        )
        stickiness: float = Field(
            1.2,
            ge=1.0,
            le=3.0,
            description=(
                "Edge a slot already shown has over a newcomer, a nearby better window and the coverage limit: "
                "1 follows at once (and flickers on noise), higher holds slots longer"
            ),
        )

    inputs = PortGroup.inputs(
        cover=InputPortSpec(
            MatrixPayload, components=1, description="R x 1, >= 0 (negatives taken as 0): each row's part"
        ),
        score=InputPortSpec(
            MatrixPayload, components=1, description="R x 1, >= 0 (negatives taken as 0): each row's score"
        ),
    )
    outputs = PortGroup.outputs(
        slots=OutputPortSpec(MatrixPayload, components=SLOT_COLUMNS, description=f"The slots ({SLOTS_LAYOUT})")
    )

    def __init__(self, config: Config) -> None:
        """Take the settings; ``slots`` declares ``count`` rows."""
        raise NotImplementedError

    @property
    def held(self) -> tuple[int | None, ...]:
        """What each slot row holds now: a bin (a window's centre), ``bins + e`` (extra row e), or None."""
        raise NotImplementedError

    def update_config(self, config: Config) -> None:
        """Take new ``width``, ``min_coverage`` and ``stickiness`` while running, keeping the slots.

        Raises:
            ValueError: If ``count``, ``extras`` or ``circular`` changed: no setting is
                taken; restart the node to change them.
        """
        raise NotImplementedError

    def output_counts(self, inputs: Mapping[str, InputSize]) -> dict[str, InputSize]:
        """Check the inputs' rows when the plan is built; ``slots``' size is declared.

        Raises:
            InputCountError: On ``cover``, when its rows are not known or leave no bin
                (rows - ``extras`` under 1); on ``score``, when its rows are not known or
                differ from ``cover``'s.
        """
        raise NotImplementedError

    async def pull(self, tick: TickContext) -> None:
        """On a new pair of input timestamps, move the slots; then write ``slots``. Nothing before both have come.

        Raises:
            ValueError: If ``cover`` and ``score`` differ in rows, or leave no bin (rows the
                graph could not check when it was built).
        """
        raise NotImplementedError
