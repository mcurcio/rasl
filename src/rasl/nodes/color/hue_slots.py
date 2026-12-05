"""HueSlots transform node: which slices of the hue wheel (and whether the neutral cells) a hue table's main colours take."""

from __future__ import annotations

import numpy as np
from numpy.typing import NDArray
from pydantic import Field

from rasl.color.hue_table import (
    HUE_ROWS,
    NEUTRAL_ROW,
    PART_EPS,
    ROWS,
    SLOT_COLUMNS,
    SLOTS_LAYOUT,
    TABLE_LAYOUT,
    Col,
    HueTablePayload,
    SlotCol,
    SlotKind,
    lit,
    slice_rows,
)
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame, MatrixPayload

CHROMA_SCALE = 0.2
"""OKLCH chroma that doubles a candidate's score at vividness 1 (about a vivid sRGB colour)."""

_EPS = 1e-9
"""A coverage, score or count under this is none."""

_TIE = 1e-6
"""Weight of the triangle-summed score in a slice's rank: it only breaks ties between equal slices.

Of the places where a slice holds the same colour, it picks the one whose colour sits
nearest the slice's centre.
"""

# What a slot row holds: a hue slot's centre row (0..359), the neutral slot, or nothing
_NEUTRAL = -1
_EMPTY = -2


def _circular_conv(values: NDArray[np.float64], kernel: NDArray[np.float64]) -> NDArray[np.float64]:
    """``values`` (one per hue row) convolved with a symmetric odd-length ``kernel``, wrapping at 360."""
    half = kernel.size // 2
    padded = np.concatenate([values[-half:], values, values[:half]])
    return np.convolve(padded, kernel, mode="valid")


def _circular_sum(values: NDArray[np.float64], offsets: NDArray[np.intp]) -> NDArray[np.float64]:
    """For each hue row c, the sum of ``values`` over rows ``c + offsets`` (consecutive, from <= 0 to >= 0), wrapping."""
    before, after = -int(offsets[0]), int(offsets[-1])
    padded = np.concatenate([values[HUE_ROWS - before :], values, values[:after]])
    return np.convolve(padded, np.ones(offsets.size), mode="valid")


def _hue_gap(a: NDArray[np.intp] | int, b: NDArray[np.intp] | int) -> NDArray[np.intp]:
    """Degrees between hue rows ``a`` and ``b`` the short way round the wheel, 0..180."""
    d = np.abs(np.asarray(a) - np.asarray(b)) % HUE_ROWS
    return np.minimum(d, HUE_ROWS - d)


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
    ``stickiness`` from the next table on (the slots move only on a new table), keeping the
    slots; ``count`` fixes the output size when the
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
        self._apply_settings(config)
        self._topic = f"hue_slots.{self.id}"
        self._last_stamp: float | None = None  # the timestamp of the last table seen
        self._stamp = 0.0  # the timestamp of the table the held slots come from
        self._rows: list[int] = [_EMPTY] * self._count  # what each slot row holds: a centre row, neutral, empty
        self._held: MatrixPayload | None = None  # the slots written on every pull

    def _apply_settings(self, config: Config) -> None:
        """Take every setting but ``count``."""
        self._vividness = float(config.vividness)
        self._min_coverage = float(config.min_coverage)
        self._stickiness = float(config.stickiness)
        self._width = int(config.slice_width)
        middle = HUE_ROWS // 2
        self._slice = slice_rows(middle, self._width) - middle  # a slice's rows, as offsets from its centre row
        half = self._width // 2
        self._triangle = (half + 1 - np.abs(np.arange(-half, half + 1))).astype(np.float64)
        self._near = np.arange(1 - self._width, self._width)  # centres closer than a slice width

    def update_config(self, config: Config) -> None:
        """Take new settings while running, keeping the slots.

        Raises:
            ValueError: If ``count`` changed: no setting is taken; restart the node to change it.
        """
        if int(config.count) != self._count:
            raise ValueError(
                f"HueSlots {self.id}: count cannot change on a reload ({self._count} -> {config.count}); "
                "no setting was applied; restart the node to change it"
            )
        self._apply_base_config(config)
        self._apply_settings(config)

    def _select(self, table: NDArray[np.float64], floor: float, limit: int) -> list[tuple[int, int | None]]:
        """Up to ``limit`` slots, best first, as (centre row or ``_NEUTRAL``, the slot row it held or None).

        A shown hue slot is tracked first, strongest first: its slice stays, unless one
        within ``slice_width`` of it holds ``stickiness`` times its score, or a stronger
        slot's slice took its place; then it moves to the best such place, or is gone if
        there is none. New slices go where they hold the highest score, best first. No two
        centres are closer than ``slice_width``, so slices never overlap. A candidate needs
        coverage ``floor`` (a shown one ``floor / stickiness``) and is ranked by its
        slice's score (a shown one's times ``stickiness``). The neutral cells are one more
        candidate, scored and kept the same way.
        """
        sticky = self._stickiness
        hue = table[:HUE_ROWS]
        score = hue[:, Col.N] + self._vividness * hue[:, Col.CHROMA] / CHROMA_SCALE
        cover = _circular_sum(hue[:, Col.N], self._slice)
        slice_score = _circular_sum(score, self._slice)
        centred = _circular_conv(score, self._triangle)
        rank = slice_score * (1.0 + _TIE * centred / max(float(centred.max()), _EPS))
        usable = cover > _EPS
        blocked = np.zeros(HUE_ROWS, dtype=bool)
        everywhere = np.arange(HUE_ROWS)

        picked: list[tuple[float, int, int | None]] = []  # (rank score, centre, row held)
        shown = [(row, centre) for row, centre in enumerate(self._rows) if centre >= 0]
        for row, old in sorted(shown, key=lambda item: -slice_score[item[1]]):
            near = np.flatnonzero(usable & ~blocked & (_hue_gap(everywhere, old) <= self._width))
            centre = old
            if near.size:
                best = int(near[rank[near].argmax()])
                if blocked[old] or slice_score[best] > sticky * slice_score[old]:
                    centre = best
            if blocked[centre] or cover[centre] <= _EPS or cover[centre] * sticky < floor:
                continue  # gone
            picked.append((float(slice_score[centre]) * sticky, centre, row))
            blocked[(centre + self._near) % HUE_ROWS] = True

        candidates = np.where(usable & ~blocked & (cover >= floor), rank, -np.inf)
        for _ in range(limit):
            centre = int(candidates.argmax())
            if candidates[centre] == -np.inf:
                break
            picked.append((float(slice_score[centre]), centre, None))
            candidates[(centre + self._near) % HUE_ROWS] = -np.inf

        cells = float(table[NEUTRAL_ROW, Col.N])
        held = self._rows.index(_NEUTRAL) if _NEUTRAL in self._rows else None
        margin = 1.0 if held is None else sticky
        if cells > _EPS and cells * margin >= floor:
            vivid = 1.0 + self._vividness * float(table[NEUTRAL_ROW, Col.CHROMA]) / cells / CHROMA_SCALE
            picked.append((cells * vivid * margin, _NEUTRAL, held))
        picked.sort(key=lambda item: -item[0])
        return [(centre, row) for _, centre, row in picked[:limit]]

    def _assign(self, chosen: list[tuple[int, int | None]]) -> list[int]:
        """The new slot rows: a kept slot stays in its row, a new one takes a row its kind freed, or the lowest free.

        Of the rows freed this table, a new hue slot takes the one whose old hue slot was
        nearest by hue; the new neutral slot takes the neutral slot's old row. A row the
        other kind freed is not preferred: with none of its own kind, a new slot takes the
        lowest free row.
        """
        rows = [_EMPTY] * self._count
        for centre, row in chosen:
            if row is not None:
                rows[row] = centre
        freed = [r for r, old in enumerate(self._rows) if old != _EMPTY and rows[r] == _EMPTY]
        for centre, row in chosen:
            if row is not None:
                continue
            own = [r for r in freed if (self._rows[r] == _NEUTRAL) == (centre == _NEUTRAL)]
            if own:
                new_row = min(own, key=lambda r: (0 if centre == _NEUTRAL else int(_hue_gap(self._rows[r], centre)), r))
                freed.remove(new_row)
            else:
                new_row = rows.index(_EMPTY)
                if new_row in freed:
                    freed.remove(new_row)
            rows[new_row] = centre
        return rows

    def _decide(self, payload: HueTablePayload) -> MatrixPayload:
        """Move the slots for a new table, and build the slots matrix."""
        chosen: list[tuple[int, int | None]] = []
        if lit(payload) > PART_EPS:
            table = np.asarray(payload.data, dtype=np.float64)
            chosen = self._select(table, self._min_coverage, self._count)
            if not chosen:  # nothing reaches min_coverage: the best one anyway
                chosen = self._select(table, 0.0, 1)
        self._rows = self._assign(chosen)

        slots = np.full((self._count, SLOT_COLUMNS), np.nan, dtype=np.float32)
        slots[:, SlotCol.KIND] = SlotKind.EMPTY
        for row, centre in enumerate(self._rows):
            if centre == _NEUTRAL:
                slots[row, SlotCol.KIND] = SlotKind.NEUTRAL
            elif centre != _EMPTY:
                slots[row] = (SlotKind.HUE, float(centre), float(self._width))
        return MatrixPayload(slots)

    async def pull(self, tick: TickContext) -> None:
        """On a new table, move the slots; then write ``slots``. Nothing before a table has come."""
        frame = self.inputs.table.read()
        if frame is not None and frame.timestamp != self._last_stamp:
            self._last_stamp = self._stamp = frame.timestamp
            table = frame.payload
            assert isinstance(table, HueTablePayload)  # the port takes only hue tables
            self._held = self._decide(table)
        if self._held is None:
            return
        self.outputs.slots.write(
            Frame(topic=self._topic, timestamp=self._stamp, payload=self._held.detached(), metadata=self._metadata)
        )
