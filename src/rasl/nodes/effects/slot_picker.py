"""SlotPicker transform node: which windows of bins (and which extra rows) a binned table's main parts take."""

from __future__ import annotations

from collections.abc import Mapping
from typing import Final

import numpy as np
from pydantic import Field

from rasl.graph import InputCountError, InputSize
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame, MatrixPayload
from rasl.signal.bins import SLOT_COLUMNS, SLOTS_LAYOUT, Binning, assign, encode_slots, pick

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
    window ``width`` wide (rounded to whole bins, at least one: checked at load against
    ``cover``'s rows) or one extra row. Windows go where they hold
    the most score, centres at least ``width`` apart; extra rows compete without a window. A
    slot needs ``min_coverage`` of cover; a shown one has an edge of ``stickiness``. When none
    reaches ``min_coverage``, the best one is taken anyway; when the cover sums to
    ``bins.PART_EPS`` or less, every slot is empty (``bins.pick``). ``part`` (optional, 1 x 1)
    is the part of the whole the rows stand for when it is measured elsewhere (a picture's lit
    part, where cover leaves the dark row out): connected, it is what is held to
    ``bins.PART_EPS`` in place of the cover's sum. A slot keeps its row while it lasts; a new
    one takes a row its kind freed (``bins.assign``).

    ``slots`` (``count`` x 3, ``bins.SlotCol``, written by ``bins.encode_slots``): a window's
    centre bin centre and its width, as fractions; an extra row's index. Decisions move once
    per new set of input timestamps; ``slots`` is written on every pull once every connected
    input has come, stamped with the newest timestamp of the inputs it was decided on; nothing
    before.

    A reload takes new ``width``, ``min_coverage`` and ``stickiness`` in place from the next
    decision on, keeping the slots; one that changes ``count``, ``extras`` or ``circular`` is
    refused whole (the held rows name bins of the old layout), and so is one whose ``width`` is
    under one bin of a table it was built for or has decided on.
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
        part=InputPortSpec(
            MatrixPayload,
            count=1,
            components=1,
            description=(
                "Optional, 1 x 1: the part of the whole the rows stand for, when measured elsewhere; "
                "at or under PART_EPS every slot is empty (else the cover's sum decides)"
            ),
        ),
    )
    outputs = PortGroup.outputs(
        slots=OutputPortSpec(MatrixPayload, components=SLOT_COLUMNS, description=f"The slots ({SLOTS_LAYOUT})")
    )

    def __init__(self, config: Config) -> None:
        """Take the settings; ``slots`` declares ``count`` rows."""
        super().__init__(config)
        self._count = int(config.count)
        self._extras = int(config.extras)
        self._circular = bool(config.circular)
        self.outputs = PortGroup.outputs(
            slots=OutputPortSpec(
                MatrixPayload, components=SLOT_COLUMNS, count=self._count, description=f"The slots ({SLOTS_LAYOUT})"
            )
        )
        self._apply_settings(config)
        self._topic = f"slot_picker.{self.id}"
        self._binnings: dict[int, Binning] = {}  # by rows: the tables built for or decided on
        self._pair: tuple[float, ...] | None = None  # the input timestamps last decided on
        self._stamp = 0.0  # the newer of them: the held slots' timestamp
        self._held: list[int | None] = [None] * self._count
        self._slots: MatrixPayload | None = None  # the held slots, written on every pull

    def _apply_settings(self, config: Config) -> None:
        """Take the settings a reload may change: ``width``, ``min_coverage`` and ``stickiness``."""
        self._width = float(config.width)
        self._min_coverage = float(config.min_coverage)
        self._stickiness = float(config.stickiness)

    @property
    def held(self) -> tuple[int | None, ...]:
        """What each slot row holds now: a bin (a window's centre), ``bins + e`` (extra row e), or None."""
        return tuple(self._held)

    def update_config(self, config: Config) -> None:
        """Take new ``width``, ``min_coverage`` and ``stickiness`` while running, keeping the slots.

        Raises:
            ValueError: If ``count``, ``extras`` or ``circular`` changed: no setting is
                taken; restart the node to change them. Also if the new ``width`` is under one
                bin of a table this node was built for or has decided on: no setting is taken.
        """
        old = (self._count, self._extras, self._circular)
        new = (int(config.count), int(config.extras), bool(config.circular))
        if new != old:
            raise ValueError(
                f"SlotPicker {self.id}: count, extras and circular cannot change on a reload ({old} -> {new}); "
                "no setting was applied; restart the node to change them"
            )
        for binning in self._binnings.values():
            try:
                binning.span(float(config.width))
            except ValueError as error:
                raise ValueError(f"SlotPicker {self.id}: {error}; no setting was applied") from error
        self._apply_base_config(config)
        self._apply_settings(config)

    def output_counts(self, inputs: Mapping[str, InputSize]) -> dict[str, InputSize]:
        """Check the inputs' rows when the plan is built; ``slots``' size is declared.

        Raises:
            InputCountError: On ``cover``, when its rows are not known, leave no bin
                (rows - ``extras`` under 1) or leave ``width`` under one bin (``Binning.span``);
                on ``score``, when its rows are not known or differ from ``cover``'s.
        """
        cover, score = inputs.get("cover"), inputs.get("score")
        rows = None if cover is None else cover.count
        if rows is None:
            raise InputCountError("cover", f"SlotPicker {self.id}: cover's rows must be known when the graph is built")
        if rows - self._extras < 1:
            raise InputCountError(
                "cover", f"SlotPicker {self.id}: cover's {rows} rows with extras {self._extras} leave no bin"
            )
        try:
            self._binning(rows).span(self._width)
        except ValueError as error:
            raise InputCountError(
                "cover", f"SlotPicker {self.id}: {error}: set width to 1 bin or more for cover's {rows} rows"
            ) from error
        if score is None or score.count != rows:
            got = "not known" if score is None or score.count is None else f"{score.count}"
            raise InputCountError("score", f"SlotPicker {self.id}: score has the rows of cover ({rows}), got {got}")
        return {}

    async def pull(self, tick: TickContext) -> None:
        """On new input timestamps, move the slots; then write ``slots``. Nothing before every connected input has
        come (``part`` counts only when connected).

        Timestamps whose decision raises are not taken: each later pull with them decides (and raises) again, and
        the slots decided before are not written under their stamp.

        Raises:
            ValueError: If ``cover`` and ``score`` differ in rows, leave no bin, or make ``width`` under one bin
                (rows the graph could not check when it was built).
        """
        cover, score = self.inputs.cover.read(), self.inputs.score.read()
        gated = self.inputs.part.connected
        part = self.inputs.part.read() if gated else None
        ready = cover is not None and score is not None and (part is not None or not gated)
        stamps = None
        if ready:
            assert cover is not None and score is not None
            stamps = (cover.timestamp, score.timestamp) + (() if part is None else (part.timestamp,))
        if ready and stamps != self._pair:
            assert cover is not None and score is not None and stamps is not None
            self._slots = self._decide(
                np.asarray(cover.payload.data, dtype=np.float64),
                np.asarray(score.payload.data, dtype=np.float64),
                None if part is None else float(np.asarray(part.payload.data, dtype=np.float64).reshape(-1)[0]),
            )
            # Taken only once decided: timestamps whose decision raised are decided again on the next pull, and
            # the old slots are never written under their stamp
            self._pair = stamps
            self._stamp = max(stamps)
        if self._slots is None:
            return
        self.outputs.slots.write(
            Frame(topic=self._topic, timestamp=self._stamp, payload=self._slots.detached(), metadata=self._metadata)
        )

    def _binning(self, rows: int) -> Binning:
        """The binning of a table of ``rows`` rows (``Binning.from_rows``), kept per rows: what a reload's
        ``width`` is checked against.

        Raises:
            ValueError: If ``rows`` less ``extras`` leaves no bin.
        """
        binning = self._binnings.get(rows)
        if binning is None:
            binning = self._binnings[rows] = Binning.from_rows(rows, self._extras, self._circular)
        return binning

    def _decide(self, cover: np.ndarray, score: np.ndarray, part: float | None) -> MatrixPayload:
        """Move the held slots for new inputs (``bins.pick``, then ``bins.assign``); the slots matrix."""
        rows = cover.shape[0]
        try:
            if score.shape[0] != rows:
                raise ValueError(f"cover has {rows} rows and score {score.shape[0]}")
            binning = self._binning(rows)
            span = binning.span(self._width)
            chosen = pick(
                cover,
                score,
                binning,
                count=self._count,
                span=span,
                min_coverage=self._min_coverage,
                stickiness=self._stickiness,
                shown=self._held,
                part=part,
            )
            self._held = assign(chosen, self._held, binning)
        except ValueError as error:
            raise ValueError(f"SlotPicker {self.id}: {error}") from error
        return MatrixPayload(encode_slots(self._held, binning, span))
