"""Bins and slots: positions as fractions of a range, the bins of a table, and slots of bins.

A **binned table** is an R x C matrix whose first ``bins`` rows are bins over a range of
positions 0..1 (bin i covers ``i / bins`` to ``(i + 1) / bins``) and whose last ``extras`` rows
are **extra rows**: rows picked or summed on their own, never as part of a window (ROOT's
underflow and overflow bins, generalised). A hue table is one: 360 bins over the hue wheel in
turns (circular), then a neutral and a dark row. ``Binning`` says how many bins there are and
whether position 1 wraps to 0 (circular, like an angle) or the ends stop (linear).

A **slot** is one row of a slots matrix (``SlotCol``, k x 3): a window of bins (``RANGE``), one
extra row (``EXTRA``), or nothing (``EMPTY``). ``encode_slots`` writes slots and ``slot_rows``
reads them: the one encoder and the one decoder of the layout, so what a picker scored is what a
summer sums. ``pick`` and ``assign`` are the slot decision (peak picking with hysteresis, then
greedy nearest-track assignment); ``slot_sums`` is the segment sum that reads it.

Every position, width and share here is a fraction 0..1; bin indices and spans are internal and
converted only by ``Binning``. A bin count is derived from the rows it describes
(``Binning.from_rows``), never restated.

This module is pure numpy (no colour, no I/O): the one home of binning and slot rules.
``rasl.color.hue_table`` and the slot nodes (``SlotPicker``, ``SlotSum``, ``HueColor``) use it.
"""

from __future__ import annotations

import math
from collections.abc import Sequence
from dataclasses import dataclass
from enum import IntEnum
from typing import Final

import numpy as np
from numpy.typing import NDArray

PART_EPS: Final = 1e-6
"""A part (of a picture, a table's ``n`` column) at or under this counts as none."""


class SlotKind(IntEnum):
    """What one row of a slots matrix (``SlotCol``) holds."""

    EMPTY = 0
    """No slot: it sums to 0 (zero sums, a black colour, share 0)."""
    RANGE = 1
    """A window of bins: ``Binning.rows`` of its centre and width."""
    EXTRA = 2
    """One extra row: the table row ``bins + index``."""


class SlotCol(IntEnum):
    """The columns of a slots matrix: k x 3, one row per slot. A tagged union: ``KIND`` says what the others mean."""

    KIND = 0
    """``SlotKind``, as a float (0, 1 or 2)."""
    CENTRE = 1
    """``RANGE``: the centre of its centre bin, ``(b + 0.5) / bins``, in [0, 1). ``EXTRA``: the extra row's
    index, 0 for the first row after the bins. ``EMPTY``: NaN."""
    WIDTH = 2
    """``RANGE``: its span of bins over the bins, ``span / bins``, in (0, 1]. Any other kind: NaN."""


SLOT_COLUMNS: Final = len(SlotCol)
"""Columns of a slots matrix."""

SLOTS_LAYOUT: Final = (
    "k x 3, one row per slot: kind (0 empty, 1 range of bins, 2 extra row), centre (a range: its centre bin's "
    "centre as a fraction 0..1 of the range, a turn for hue; an extra row: its index after the bins, from 0; "
    "else NaN), width (a range: its bins over all bins, 0..1; else NaN)"
)
"""The layout of a slots matrix in words: what every slots port's description starts from."""

_NO_ROWS: Final = np.zeros(0, dtype=np.intp)
"""The rows an empty or malformed slot names: none (read-only, so no caller changes it)."""
_NO_ROWS.setflags(write=False)


@dataclass(frozen=True, slots=True)
class Binning:
    """How a table's bins cover the positions 0..1: how many, and whether 1 wraps to 0.

    Attributes:
        bins: Bins, >= 1. Bin i covers positions ``i / bins`` to ``(i + 1) / bins``.
        circular: True: positions wrap (an angle in turns, such as hue) and every window fits.
            False: the ends stop, and only windows that fit inside are windows
            (numpy ``convolve`` ``mode="valid"``).
    """

    bins: int
    circular: bool

    def __post_init__(self) -> None:
        """Check the bins.

        Raises:
            ValueError: If ``bins`` is under 1.
        """
        if self.bins < 1:
            raise ValueError(f"a binning has at least 1 bin, got {self.bins!r}")

    @classmethod
    def from_rows(cls, rows: int, extras: int, circular: bool) -> "Binning":
        """The binning of a table of ``rows`` rows whose last ``extras`` rows are extra rows: ``rows - extras`` bins.

        Raises:
            ValueError: If ``extras`` is negative or ``rows - extras`` is under 1.
        """
        if extras < 0:
            raise ValueError(f"extra rows are 0 or more, got {extras!r}")
        if rows - extras < 1:
            raise ValueError(f"a table of {rows} rows with {extras} extra rows leaves no bin")
        return cls(rows - extras, circular)

    def bin(self, position: float) -> int:
        """The bin a position falls in: ``digitize`` of one position."""
        return int(self.digitize(np.asarray([position], dtype=np.float64))[0])

    def digitize(self, positions: NDArray[np.float64]) -> NDArray[np.intp]:
        """The bin each position falls in: ``floor(position * bins)``, then mod ``bins`` (circular) or clipped
        to 0..bins - 1 (linear). Any finite position, negative included; same shape as ``positions``.

        The one rule from position to bin, so ``bin(centre(b)) == b`` for every bin, its centre held in float32.
        """
        scaled = np.floor(np.asarray(positions, dtype=np.float64) * self.bins).astype(np.intp)
        if self.circular:
            return np.asarray(scaled % self.bins, dtype=np.intp)
        return np.asarray(np.clip(scaled, 0, self.bins - 1), dtype=np.intp)

    def centre(self, b: int) -> float:
        """Bin ``b``'s centre, ``(b + 0.5) / bins``, in [0, 1): what a slot names it by.

        Raises:
            ValueError: If ``b`` is not in 0..bins - 1.
        """
        if not 0 <= b < self.bins:
            raise ValueError(f"bin {b!r} is not in 0..{self.bins - 1}")
        return (b + 0.5) / self.bins

    def span(self, width: float) -> int:
        """Whole bins in a width (a fraction of the range): ``width * bins`` rounded half to even (Python
        ``round``), at most ``bins``. ``span(width(s)) == s`` for every span, the width held in float32.

        Raises:
            ValueError: If ``width`` is not finite or the span is under 1.
        """
        if not math.isfinite(width):
            raise ValueError(f"a width is finite, got {width!r}")
        span = min(round(width * self.bins), self.bins)
        if span < 1:
            raise ValueError(f"a width of {width!r} is under one of {self.bins} bins")
        return span

    def width(self, span: int) -> float:
        """A span of bins as a width, ``span / bins``, in (0, 1]: what a slot writes.

        Raises:
            ValueError: If ``span`` is not in 1..bins.
        """
        self._check_span(span)
        return span / self.bins

    def _check_span(self, span: int) -> None:
        """Raise ``ValueError`` unless ``span`` is 1..bins."""
        if not 1 <= span <= self.bins:
            raise ValueError(f"a span is 1..{self.bins} bins, got {span!r}")

    def _offsets(self, span: int) -> NDArray[np.intp]:
        """A window's bins as offsets from its centre bin: ``-(span // 2)`` to ``span - span // 2 - 1``."""
        return np.arange(-(span // 2), span - span // 2, dtype=np.intp)

    def rows(self, centre: float, width: float) -> NDArray[np.intp]:
        """The bins of the window ``span(width)`` bins wide centred on ``bin(centre)``, in order from its first.

        With ``c = bin(centre)`` and ``w = span(width)``: bins ``c + j`` for ``j`` from ``-(w // 2)`` to
        ``w - w // 2 - 1`` (one more after the centre than before when ``w`` is even), wrapped mod ``bins``
        (circular) or, linear, those inside 0..bins - 1 (a window over an end is cut there).

        Raises:
            ValueError: As ``span`` does, or if ``centre`` is not finite.
        """
        if not math.isfinite(centre):
            raise ValueError(f"a centre is finite, got {centre!r}")
        window = self.bin(centre) + self._offsets(self.span(width))
        if self.circular:
            return np.asarray(window % self.bins, dtype=np.intp)
        return window[(window >= 0) & (window < self.bins)]

    def gap(self, a: NDArray[np.intp] | int, b: NDArray[np.intp] | int) -> NDArray[np.intp]:
        """Bins between bins ``a`` and ``b`` (broadcast): the short way round, 0..bins // 2 (circular), or
        ``|a - b|`` (linear)."""
        d = np.abs(np.asarray(a, dtype=np.intp) - np.asarray(b, dtype=np.intp))
        if not self.circular:
            return d
        d = d % self.bins
        return np.minimum(d, self.bins - d)

    def window_sums(self, values: NDArray[np.float64], span: int) -> NDArray[np.float64]:
        """For each bin c, the sum of ``values`` over the window of ``span`` bins centred on c (``rows``'s offsets).

        Circular: windows wrap (scipy ``uniform_filter1d(mode="wrap")`` times ``span``; done in numpy, which has
        no scipy dependency). Linear: ``-inf`` for a centre whose window does not fit inside the bins.

        Args:
            values: One value per bin (``bins`` values).
            span: Bins per window, 1..bins.

        Raises:
            ValueError: If ``values`` is not ``bins`` long or ``span`` is not in 1..bins.
        """
        values = np.asarray(values, dtype=np.float64).reshape(-1)
        if values.size != self.bins:
            raise ValueError(f"window sums take {self.bins} values, one per bin, got {values.size}")
        self._check_span(span)
        before, after = span // 2, span - span // 2 - 1
        ones = np.ones(span)
        if self.circular:
            padded = np.concatenate([values[self.bins - before :], values, values[:after]])
            return np.asarray(np.convolve(padded, ones, mode="valid"), dtype=np.float64)
        sums = np.full(self.bins, -np.inf)
        sums[before : self.bins - after] = np.convolve(values, ones, mode="valid")
        return sums


def slot_kind(slot: NDArray[np.float64]) -> SlotKind:
    """The kind one slots row is read as: its ``KIND`` rounded, when finite and 1 or 2; else ``EMPTY``.

    Reads ``KIND`` only. The one reading of the kind column (``slot_rows`` and ``HueColor`` use it).
    """
    kind = float(slot[SlotCol.KIND])
    if math.isfinite(kind) and round(kind) in (SlotKind.RANGE, SlotKind.EXTRA):
        return SlotKind(round(kind))
    return SlotKind.EMPTY


def slot_rows(slot: NDArray[np.float64], binning: Binning, extras: int) -> NDArray[np.intp]:
    """The table rows one slots row names (3 values, ``SlotCol``).

    ``RANGE``: ``binning.rows(centre, width)``. ``EXTRA``: the one row ``binning.bins + round(centre)``.
    Empty (no rows) for an ``EMPTY`` row and for a malformed one: a non-finite ``CENTRE``, or for a
    ``RANGE`` a non-finite ``WIDTH``, a centre outside [0, 1) or a width outside (0, 1] or under one bin
    (so a degree literal such as ``[1, 29, 40]`` names nothing), or for an ``EXTRA`` an index outside
    0..extras - 1. Never raises for a 3-value row.

    The conformance boundary of the layout: ``SlotSum`` reads slots only through it, and
    ``slot_rows(encode_slots(...)[j], ...)`` is the window ``pick`` scored.
    """
    kind = slot_kind(slot)
    centre = float(slot[SlotCol.CENTRE])
    if kind is SlotKind.EMPTY or not math.isfinite(centre):
        return _NO_ROWS
    if kind is SlotKind.EXTRA:
        index = round(centre)
        return np.asarray([binning.bins + index], dtype=np.intp) if 0 <= index < extras else _NO_ROWS
    width = float(slot[SlotCol.WIDTH])
    if not (math.isfinite(width) and 0.0 <= centre < 1.0 and 0.0 < width <= 1.0):
        return _NO_ROWS
    if round(width * binning.bins) < 1:
        return _NO_ROWS
    return binning.rows(centre, width)


def encode_slots(held: Sequence[int | None], binning: Binning, span: int) -> NDArray[np.float32]:
    """The slots matrix of what each slot row holds (``assign``'s result): ``len(held)`` x 3 float32.

    A bin b (< ``binning.bins``): ``[RANGE, centre(b), width(span)]``. A row ``bins + e``: ``[EXTRA, e, NaN]``.
    None: ``[EMPTY, NaN, NaN]``.

    Raises:
        ValueError: If ``span`` is not in 1..bins, or a held row is negative.
    """
    width = binning.width(span)
    slots = np.full((len(held), SLOT_COLUMNS), np.nan, dtype=np.float32)
    slots[:, SlotCol.KIND] = SlotKind.EMPTY
    for j, row in enumerate(held):
        if row is None:
            continue
        if row < 0:
            raise ValueError(f"a held row is 0 or more, got {row!r}")
        if row < binning.bins:
            slots[j] = (SlotKind.RANGE, binning.centre(row), width)
        else:
            slots[j, SlotCol.KIND] = SlotKind.EXTRA
            slots[j, SlotCol.CENTRE] = row - binning.bins
    return slots


def slot_sums(
    table: NDArray[np.float64], slots: NDArray[np.float64], binning: Binning
) -> NDArray[np.float64]:
    """Each slot's rows of ``table`` summed column by column: k x C (segment sum, ``np.add.reduceat``'s idiom).

    Row j is the sum of ``table[slot_rows(slots[j], binning, extras)]``, with ``extras = R - binning.bins``;
    a row of zeros for an empty or malformed slot. Slots may overlap: a row in two slots counts in both.

    Args:
        table: R x C, R = ``binning.bins`` + extras.
        slots: k x 3 (``SlotCol``), k >= 0.

    Raises:
        ValueError: If ``table`` has fewer than ``binning.bins`` rows or ``slots`` is not k x 3.
    """
    values = np.asarray(table, dtype=np.float64)
    if values.ndim != 2 or values.shape[0] < binning.bins:
        raise ValueError(
            f"a table of {binning.bins} bins is R x C with R >= {binning.bins}, got {values.shape!r}"
        )
    rows = np.asarray(slots, dtype=np.float64)
    if rows.ndim != 2 or rows.shape[1] != SLOT_COLUMNS:
        raise ValueError(f"slots are k x {SLOT_COLUMNS}, got {rows.shape!r}")
    extras = values.shape[0] - binning.bins
    sums = np.zeros((rows.shape[0], values.shape[1]), dtype=np.float64)
    for j, slot in enumerate(rows):
        named = slot_rows(slot, binning, extras)
        if named.size:
            sums[j] = values[named].sum(axis=0)
    return sums


@dataclass(frozen=True, slots=True)
class Candidate:
    """One slot ``pick`` chose.

    Attributes:
        row: What it holds: a bin (its window's centre bin), or ``bins + e`` for extra row e.
        held: The slot row it keeps (it was shown there), or None for a new slot.
    """

    row: int
    held: int | None


def pick(
    cover: NDArray[np.float64],
    score: NDArray[np.float64],
    binning: Binning,
    *,
    count: int,
    span: int,
    min_coverage: float,
    stickiness: float,
    shown: Sequence[int | None],
    part: float | None = None,
) -> list[Candidate]:
    """Up to ``count`` slots for one table, best first: windows of ``span`` bins and extra rows.

    ``cover`` and ``score`` give each table row's part and score (>= 0; negatives are taken as 0); their
    first ``binning.bins`` rows are bins, the rest extra rows. A window's cover and score are
    ``binning.window_sums`` of them; an extra row competes alone with its own. A shown window is tracked
    first, strongest first: it stays unless a window within ``span`` bins holds ``stickiness`` times its
    score, or a stronger slot took its place; then it moves to the best such place, or is gone. New windows
    go where they score highest, ranked with a triangle-weighted tie-break (weight 1e-6) that prefers the
    window whose score sits nearest its centre. No two centres are closer than ``span`` bins
    (``binning.gap``). A candidate needs cover ``min_coverage`` (a shown one ``min_coverage / stickiness``),
    and a shown one's score counts ``stickiness`` times. When none reaches ``min_coverage``, the best one is
    taken anyway. ``[]`` when ``part`` (else ``cover``'s sum) is ``PART_EPS`` or less, and when no window or
    extra row holds cover over 1e-9. Computed in float64.

    Args:
        cover: R values, R = ``binning.bins`` + extras (extras >= 0, derived, never passed).
        score: R values on the same rows.
        binning: The bins of the first rows.
        count: Most slots, >= 1.
        span: Bins per window, 1..bins (``binning.span`` of a width).
        min_coverage: Least cover a new slot needs, 0..1.
        stickiness: A shown slot's edge, >= 1.
        shown: What each slot row held after the last table (``assign``'s result), ``count`` long.
        part: The part of the whole the rows stand for, measured elsewhere (a picture's lit part, where cover
            leaves a row out); None: ``cover``'s sum.

    Raises:
        ValueError: If ``cover`` and ``score`` differ in length, have fewer than ``binning.bins`` rows, or
            ``shown`` is not ``count`` long.
    """
    cover = np.maximum(np.asarray(cover, dtype=np.float64).reshape(-1), 0.0)
    score = np.maximum(np.asarray(score, dtype=np.float64).reshape(-1), 0.0)
    if cover.size != score.size:
        raise ValueError(f"cover and score are on the same rows, got {cover.size} and {score.size}")
    if cover.size < binning.bins:
        raise ValueError(f"a table of {binning.bins} bins has at least {binning.bins} rows, got {cover.size}")
    if len(shown) != count:
        raise ValueError(f"shown names what each of the {count} slot rows held, got {len(shown)}")
    if (float(cover.sum()) if part is None else float(part)) <= PART_EPS:
        return []
    chosen = _select(cover, score, binning, span, min_coverage, stickiness, shown, count)
    if not chosen:  # nothing reaches min_coverage: the best one anyway
        chosen = _select(cover, score, binning, span, 0.0, stickiness, shown, 1)
    return chosen


_EPS: Final = 1e-9
"""A cover or score at or under this is none (a window or extra row with no part)."""

_TIE: Final = 1e-6
"""Weight of the triangle-summed score in a window's rank: it only breaks ties between windows of equal score,
taking the one whose score sits nearest its centre."""


def _triangle_sums(values: NDArray[np.float64], binning: Binning, span: int) -> NDArray[np.float64]:
    """``values`` (one per bin) convolved with the triangle ``half + 1 - |j|``, j = -half..half, half = span // 2.

    Wraps when circular; values beyond the ends count as zeros when linear. One value per bin.
    """
    half = span // 2
    kernel = (half + 1 - np.abs(np.arange(-half, half + 1))).astype(np.float64)
    bins = binning.bins
    if binning.circular:
        tiles = -(-half // bins) + 1  # enough copies for a kernel wider than the bins
        ring = np.tile(values, 2 * tiles + 1)
        start = tiles * bins - half
        padded = ring[start : start + bins + 2 * half]
    else:
        padded = np.concatenate([np.zeros(half), values, np.zeros(half)])
    return np.asarray(np.convolve(padded, kernel, mode="valid"), dtype=np.float64)


def _near(binning: Binning, centre: int, offsets: NDArray[np.intp]) -> NDArray[np.intp]:
    """The bins ``centre + offsets``: wrapped mod ``bins`` (circular), or those inside the bins (linear)."""
    near = centre + offsets
    if binning.circular:
        return np.asarray(near % binning.bins, dtype=np.intp)
    return near[(near >= 0) & (near < binning.bins)]


def _select(
    cover: NDArray[np.float64],
    score: NDArray[np.float64],
    binning: Binning,
    span: int,
    floor: float,
    sticky: float,
    shown: Sequence[int | None],
    limit: int,
) -> list[Candidate]:
    """Up to ``limit`` slots, best first, each needing cover ``floor`` (``pick``'s rules, one pass)."""
    bins = binning.bins
    win_cover = binning.window_sums(cover[:bins], span)
    slice_score = binning.window_sums(score[:bins], span)
    centred = _triangle_sums(score[:bins], binning, span)
    rank = slice_score * (1.0 + _TIE * centred / max(float(centred.max()), _EPS))
    usable = win_cover > _EPS
    blocked = np.zeros(bins, dtype=bool)
    everywhere = np.arange(bins)
    offsets = np.arange(1 - span, span)  # centres closer than a span

    picked: list[tuple[float, int, int | None]] = []  # (score, row, slot row held)
    windows = [(j, row) for j, row in enumerate(shown) if row is not None and 0 <= row < bins]
    for j, old in sorted(windows, key=lambda item: -slice_score[item[1]]):
        near = np.flatnonzero(usable & ~blocked & (binning.gap(everywhere, old) <= span))
        centre = old
        if near.size:
            best = int(near[rank[near].argmax()])
            if blocked[old] or slice_score[best] > sticky * slice_score[old]:
                centre = best
        if blocked[centre] or win_cover[centre] <= _EPS or win_cover[centre] * sticky < floor:
            continue  # gone
        picked.append((float(slice_score[centre]) * sticky, centre, j))
        blocked[_near(binning, centre, offsets)] = True

    candidates = np.where(usable & ~blocked & (win_cover >= floor), rank, -np.inf)
    for _ in range(limit):
        centre = int(candidates.argmax())
        if candidates[centre] == -np.inf:
            break
        picked.append((float(slice_score[centre]), centre, None))
        candidates[_near(binning, centre, offsets)] = -np.inf

    for row in range(bins, cover.size):
        held = shown.index(row) if row in shown else None
        margin = 1.0 if held is None else sticky
        part = float(cover[row])
        if part > _EPS and part * margin >= floor:
            picked.append((float(score[row]) * margin, row, held))
    picked.sort(key=lambda item: -item[0])
    return [Candidate(row, held) for _, row, held in picked[:limit]]


def assign(chosen: Sequence[Candidate], shown: Sequence[int | None], binning: Binning) -> list[int | None]:
    """What each slot row holds now: a kept slot stays in its row, a new one takes a row its kind freed.

    Of the rows freed this table (held before, not kept), a new window takes the one whose old window was
    nearest (``binning.gap``), and a new extra row takes one that held the same extra row, else another extra
    row; ties go to the lowest row. A row the other kind (window or extra) freed is not preferred: with none
    of its own kind, a new slot takes the lowest free row. ``len(shown)`` long; None for an empty row.

    Raises:
        ValueError: If more slots are chosen than there are rows, or two keep one row.
    """
    if len(chosen) > len(shown):
        raise ValueError(f"{len(chosen)} slots chosen for {len(shown)} slot rows")
    rows: list[int | None] = [None] * len(shown)
    for slot in chosen:
        if slot.held is None:
            continue
        if not 0 <= slot.held < len(shown):
            raise ValueError(f"slot row {slot.held!r} is not one of the {len(shown)} rows")
        if rows[slot.held] is not None:
            raise ValueError(f"two slots keep slot row {slot.held}")
        rows[slot.held] = slot.row
    bins = binning.bins
    freed = [j for j, old in enumerate(shown) if old is not None and rows[j] is None]
    for slot in chosen:
        if slot.held is not None:
            continue
        window = slot.row < bins
        own = [j for j in freed if (shown[j] < bins) == window]  # type: ignore[operator]
        if own:
            if window:
                new = min(own, key=lambda j: (int(binning.gap(shown[j], slot.row)), j))  # type: ignore[arg-type]
            else:
                new = min(own, key=lambda j: (shown[j] != slot.row, j))
            freed.remove(new)
        else:
            new = rows.index(None)
            if new in freed:
                freed.remove(new)
        rows[new] = slot.row
    return rows
