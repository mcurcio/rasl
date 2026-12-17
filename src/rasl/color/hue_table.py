"""The hue table: one picture (or a smoothed run of pictures) summed by hue, and every rule about it.

A hue table is a 362 x 7 float32 matrix (``HueTablePayload``). Hue is in turns (0..1, a
full circle). Rows 0..359 are the bins of the hue wheel (``HUE_BINNING``: row i holds the
coloured cells of OKLCH hue i/360 to (i + 1)/360 turn); row 360 (``NEUTRAL_ROW``) holds
its lit neutral cells; row 361 (``DARK_ROW``) its dark cells, the table's two extra rows
(``rasl.signal.bins``). Each value is a sum over that row's cells divided by the number of
all cells (``Col`` names the columns), so the ``n`` column sums to 1.

Because every value is a sum divided by all cells, any weighted average of tables
(weights >= 0, summing to 1) is the table of the pooled pictures: ``Smooth`` can filter
a hue table with one share for every value and it stays a valid table.

This module is pure numpy: the dark limit, the neutral test, the hue binning, the layout,
the distance between two tables, the colour of summed rows and every reading live here and
nowhere else. The nodes that use them (``HueHistogram``, ``HueStats``, ``HueColor``,
``HueDistance``, ``Accent``) are adapters. Bins, windows and slots in general live in
``rasl.signal.bins``; the ``HueSlots`` and ``HueSlice`` graph types (``rasl:palette``) build
the hue layer from generic nodes.

Example:
    >>> import numpy as np
    >>> table = measure(read_cells(MatrixPayload(np.array([[1.0, 0.0, 0.0], [0.0, 0.0, 0.0]], np.float32))), 0.07)
    >>> round(dark(table), 3), round(brightness(table), 3)
    (0.5, 1.0)
"""

from __future__ import annotations

import math
from collections.abc import Sequence
from enum import IntEnum
from typing import ClassVar, Final, NamedTuple

import numpy as np
from numpy.typing import NDArray

from rasl.color.base import ColorPayload
from rasl.color.light import peak_light, srgb_encode
from rasl.color.models import clamp_to_model
from rasl.color.payloads import OklabColorPayload, as_model
from rasl.signal import FramePayload, MatrixPayload, PayloadCoercionError, bins, payload

HUE_ROWS: Final = 360
"""Rows of coloured cells, the hue bins: row i holds OKLCH hues i/360 to (i + 1)/360 turn."""

NEUTRAL_ROW: Final = 360
"""The row of lit neutral cells (chroma under ``min_saturation`` times lightness)."""

DARK_ROW: Final = 361
"""The row of dark cells (``is_dark``)."""

ROWS: Final = 362
"""Rows of a hue table."""

DARK_PEAK: Final = 0.11
"""Largest sRGB channel under which a cell is dark, the same for every hue.

Video black is not 0: limited-range video puts black at code 16 of 255, and capture
noise of 3/255 around it brings the largest channel of thousands of noisy cells up to
about 28/255. 0.11 (code 28) keeps all of that dark, so a picture that is 90% black
lights 10% of the lights whatever the source's range.
"""

MIN_SATURATION: Final = 0.07
"""Default OKLCH chroma over lightness under which a lit cell is neutral (``is_coloured``).

The one default of every node setting that feeds ``is_coloured`` (``HueHistogram`` and
``Accent``'s ``min_saturation``); ``Palette`` gives both one value (``param`` fan-out).
"""

MIN_SATURATION_FLOOR: Final = 0.02
"""The least ``min_saturation`` a node setting takes: above 8-bit grey noise."""

MIN_SATURATION_CEILING: Final = 0.5
"""The most ``min_saturation`` a node setting takes."""

TABLE_LAYOUT: Final = (
    "362 x 7: rows 0-359 the coloured cells by OKLCH hue, row i hues i/360 to (i + 1)/360 turn, "
    "360 the lit neutral cells, 361 the dark cells; columns n, peak, L, a, b, chroma, satw, each a "
    "sum over the row's cells divided by all cells"
)
"""The layout of a hue table in words: what every hue-table port's description starts from."""


HUE_BINNING: Final = bins.Binning(HUE_ROWS, True)
"""The hue bins of a table: ``HUE_ROWS`` bins round the hue wheel in turns, circular."""


class Col(IntEnum):
    """The columns of a hue table: each a sum over the row's cells, divided by all cells."""

    N = 0
    """Cells."""
    PEAK = 1
    """Largest sRGB channel."""
    L = 2
    """OKLab lightness."""
    A = 3
    """OKLab a."""
    B = 4
    """OKLab b."""
    CHROMA = 5
    """OKLCH chroma."""
    SATW = 6
    """Chroma times saturation: chroma x (chroma / L), 0 for a cell with L = 0."""


COLUMNS: Final = len(Col)
"""Columns of a hue table."""

_SUM_TOLERANCE = 1e-4
"""How far the ``n`` column of a valid table may sum from 1 (float32 rounding of averaged tables)."""

_CHROMA_LIMIT = 1.0
"""Largest OKLab chroma a cell is read with (``read_cells``): over twice any real colour's
(sRGB's largest is about 0.32), so it changes only a fault's values."""

_ZERO_CHROMA = 1e-9
"""OKLCH chroma at or under which a lit cell has no hue: it is neutral at any ``min_saturation``."""

_NO_CELLS = 1e-9
"""A summed ``n`` (or chroma) at or under which a slot counts no cell: its colour is black."""

_COLUMN_INDEX = np.arange(COLUMNS, dtype=np.intp)


@payload("hue_table")
class HueTablePayload(MatrixPayload):
    """A hue table (see the module): 362 x 7 float32, every value a sum over cells / all cells.

    The constructor is the one check of a table's validity, so a port typed with it holds
    only valid tables. Following the owner's rule on implicit coercion (``FramePayload.
    coerces_from``, 2026-11-16), a plain matrix wired into a hue-table port builds; each of
    its frames is checked here when the port retypes it, and one that is not a valid table
    fails the reading node (``PayloadCoercionError``, raised by ``_from_data``).
    """

    __slots__ = ()
    domain: ClassVar[str] = "hue_table"
    components: ClassVar[int] = COLUMNS

    def __init__(self, data: NDArray[np.float32]) -> None:
        """Take ``data`` as a hue table.

        Raises:
            ValueError: If its shape is not 362 x 7, a value is not finite, an ``n``
                value is negative, or the ``n`` column does not sum to 1 within 1e-4.
        """
        arr = np.asarray(data, dtype=np.float32)
        if arr.shape != (ROWS, COLUMNS):
            raise ValueError(f"a hue table is {ROWS} x {COLUMNS}, got shape {arr.shape!r}")
        if not np.isfinite(arr).all():
            raise ValueError("a hue table holds only finite values")
        cells = arr[:, Col.N]
        if (cells < 0.0).any():
            raise ValueError("a hue table's n column holds no negative value")
        total = float(cells.sum(dtype=np.float64))
        if abs(total - 1.0) > _SUM_TOLERANCE:
            raise ValueError(f"a hue table's n column sums to 1, got {total!r}")
        super().__init__(arr)

    @classmethod
    def _from_data(cls, data: NDArray[np.float32]) -> "HueTablePayload":
        """A plain matrix's data as a hue table, for a port that retypes it.

        Raises:
            PayloadCoercionError: If the data is not a valid table (the constructor's
                ``ValueError``, its message kept).
        """
        try:
            return cls(data)
        except ValueError as error:
            raise PayloadCoercionError(str(error)) from error


class Cells(NamedTuple):
    """A picture's cells as the hue table reads them."""

    lab: NDArray[np.float64]
    """N x 3 OKLab."""
    peak: NDArray[np.float64]
    """N values: each cell's largest sRGB channel, 0..1."""


def read_cells(payload: FramePayload) -> Cells:
    """A picture's cells as the hue table reads them: the one reading of a picture.

    The payload is read as a colour (``ColorPayload.coerce``: a plain N x 3 matrix is sRGB),
    each NaN value read as 0 and the rows kept inside their own model (``clamp_to_model``), and
    an OKLab chroma over ``_CHROMA_LIMIT`` (an infinite or huge a, b or OKLCH chroma) held to it,
    hue kept.
    ``lab`` is those rows in OKLab (read as they are for an OKLab picture, so an out-of-gamut
    cell keeps its own hue), ``peak`` each cell's largest sRGB channel, from its linear light
    (``peak_light``) clipped to 0..1. For an sRGB picture that is the picture clipped to 0..1,
    NaN as 0 (to float64 rounding, which moves no cell across ``DARK_PEAK``).

    Raises:
        PayloadCoercionError: (a ValueError) if ``payload`` is not a matrix, or a plain matrix
            whose columns are not 3.
    """
    color = ColorPayload.coerce(payload)
    assert isinstance(color, ColorPayload)  # coerce returns this type or raises
    clean = color.detached()
    clean.data[...] = clamp_to_model(np.nan_to_num(np.asarray(color.data), nan=0.0), color.model)
    lab = np.asarray(as_model(clean, OklabColorPayload).data, dtype=np.float64)
    # OKLab's a and b, and OKLCH's chroma, have no upper bound: a fault upstream (inf, which
    # nan_to_num made the largest float, or 1e30) is held to _CHROMA_LIMIT with its hue kept,
    # so the table's squares stay finite
    chroma = np.hypot(lab[:, 1], lab[:, 2])
    over = chroma > _CHROMA_LIMIT
    if over.any():
        lab[over, 1:] *= (_CHROMA_LIMIT / chroma[over])[:, None]
        clean = OklabColorPayload(lab.astype(np.float32))
    return Cells(lab, np.clip(srgb_encode(peak_light(clean)), 0.0, 1.0))


def is_dark(peak: NDArray[np.float64]) -> NDArray[np.bool_]:
    """Which cells are dark: largest sRGB channel under ``DARK_PEAK``, whatever the hue.

    Args:
        peak: Each cell's largest sRGB channel (``Cells.peak``; any N, 0 included).

    Returns:
        N booleans.
    """
    # DARK_PEAK as float32 is the limit a float32 picture's largest channel was always compared with
    return np.asarray(np.asarray(peak) < np.float32(DARK_PEAK), dtype=np.bool_)


def is_coloured(cells: Cells, min_saturation: float) -> NDArray[np.bool_]:
    """Which cells are coloured: not dark (``is_dark``), with OKLCH chroma at least
    ``min_saturation`` times OKLab lightness and above 0. The others that are not dark are
    neutral.

    The one cell test ``measure`` (the table's rows) and ``Accent`` (its candidates) share,
    so the two never disagree on what has colour.

    Args:
        cells: The picture's cells (``read_cells``; any N, 0 included).
        min_saturation: Chroma over lightness under which a lit cell is neutral, > 0.

    Returns:
        N booleans.
    """
    return _coloured(cells.peak, cells.lab[:, 0], np.hypot(cells.lab[:, 1], cells.lab[:, 2]), min_saturation)


def _coloured(
    peak: NDArray[np.float64],
    lightness: NDArray[np.float64],
    chroma: NDArray[np.float64],
    min_saturation: float,
) -> NDArray[np.bool_]:
    """``is_coloured`` of cells whose largest sRGB channel, OKLab lightness and OKLCH chroma are already known.

    The rule itself, so ``measure`` classifies by it without computing the chroma twice.
    """
    return ~is_dark(peak) & (chroma >= min_saturation * lightness) & (chroma > _ZERO_CHROMA)


def measure(cells: Cells, min_saturation: float) -> HueTablePayload:
    """One picture's hue table.

    A cell is coloured when ``is_coloured``, in the hue bin of its hue in turns
    (``HUE_BINNING.digitize``: ``floor(turns x 360) mod 360``);
    else dark when ``is_dark``; else neutral (lit, with OKLCH chroma under ``min_saturation``
    times its OKLab lightness, or 0).

    Args:
        cells: The picture's cells (``read_cells``), N >= 1.
        min_saturation: Chroma over lightness under which a lit cell is neutral, > 0.

    Raises:
        ValueError: If ``cells`` holds no cell.
    """
    count = cells.peak.shape[0]
    if count == 0:
        raise ValueError("measure takes at least one cell")
    lightness, a, b = cells.lab[:, 0], cells.lab[:, 1], cells.lab[:, 2]
    chroma = np.hypot(a, b)
    peak = cells.peak

    lit = ~is_dark(peak)
    coloured = _coloured(peak, lightness, chroma, min_saturation)
    rows = np.full(count, DARK_ROW, dtype=np.intp)
    rows[lit] = NEUTRAL_ROW
    rows[coloured] = HUE_BINNING.digitize(np.arctan2(b[coloured], a[coloured]) / (2 * np.pi))
    satw = np.divide(chroma * chroma, lightness, out=np.zeros_like(chroma), where=lightness > 0.0)

    values = np.column_stack([np.ones_like(peak), peak, lightness, a, b, chroma, satw])
    table = np.bincount(
        (rows[:, None] * COLUMNS + _COLUMN_INDEX).ravel(), weights=values.ravel(), minlength=ROWS * COLUMNS
    ).reshape(ROWS, COLUMNS)
    return HueTablePayload((table / count).astype(np.float32))


def distance(x: HueTablePayload, y: HueTablePayload) -> float:
    """How far apart two tables are, >= 0; 0 for equal tables.

    The sum of: half the L1 change of the kinds (coloured part, neutral part, dark part);
    when both have a coloured part over ``PART_EPS``, the circular earth mover's distance
    between their hue distributions (each hue row's cells over its coloured part) in turns
    / 0.5, times the smaller coloured part; and the change of ``brightness``, times the
    smaller lit part.

    It does not grow with the frame rate or the cell count: for a still picture it sees
    only capture noise, and a cell jittering across a bin boundary (1/360 turn) costs about
    one bin's width, not a whole row. Each part is weighted by the share of the picture it is
    measured over, so a few cells crossing the dark limit cost their share, not a
    brightness change of the whole picture.
    """
    tx, ty = _rows(x), _rows(y)
    kinds_x, kinds_y = _kinds(tx), _kinds(ty)
    total = 0.5 * float(np.abs(kinds_x - kinds_y).sum())
    coloured_x, coloured_y = float(kinds_x[0]), float(kinds_y[0])
    if coloured_x > bins.PART_EPS and coloured_y > bins.PART_EPS:
        gap = np.cumsum(tx[:HUE_ROWS, Col.N] / coloured_x - ty[:HUE_ROWS, Col.N] / coloured_y)
        # gap is in bins (1/360 turn each): / 360 gives turns, then / 0.5 (the farthest two hues are apart)
        total += min(coloured_x, coloured_y) * float(np.abs(gap - np.median(gap)).sum()) / 180.0
    lit_x, lit_y = 1.0 - float(kinds_x[2]), 1.0 - float(kinds_y[2])
    return total + min(lit_x, lit_y) * abs(_brightness(tx) - _brightness(ty))


def _rows(table: HueTablePayload) -> NDArray[np.float64]:
    """The table's values as float64, 362 x 7."""
    return np.asarray(table.data, dtype=np.float64)


def _kinds(values: NDArray[np.float64]) -> NDArray[np.float64]:
    """The parts of the three kinds of cell: (coloured, neutral, dark)."""
    return np.array([values[:HUE_ROWS, Col.N].sum(), values[NEUTRAL_ROW, Col.N], values[DARK_ROW, Col.N]])


def _part(numerator: float, part: float) -> float:
    """``numerator / part``, or 0 when ``part`` is under ``PART_EPS``."""
    return numerator / part if part >= bins.PART_EPS else 0.0


def _brightness(values: NDArray[np.float64]) -> float:
    """``brightness`` of a table's float64 values."""
    return _part(float(values[: NEUTRAL_ROW + 1, Col.PEAK].sum()), 1.0 - float(values[DARK_ROW, Col.N]))


def lit(table: HueTablePayload) -> float:
    """The part of the picture that is lit: 1 minus the dark row's ``n``, 0..1."""
    return 1.0 - dark(table)


def dark(table: HueTablePayload) -> float:
    """The part of the picture that is dark: the dark row's ``n``, 0..1."""
    return float(table.data[DARK_ROW, Col.N])


def neutral(table: HueTablePayload) -> float:
    """The part of the picture that is lit and neutral: the neutral row's ``n``, 0..1."""
    return float(table.data[NEUTRAL_ROW, Col.N])


def coloured(table: HueTablePayload) -> float:
    """The part of the picture that is coloured: ``n`` summed over the hue rows, 0..1.

    ``dark + neutral + coloured == 1`` (within float32 rounding).
    """
    return float(table.data[:HUE_ROWS, Col.N].sum(dtype=np.float64))


def brightness(table: HueTablePayload) -> float:
    """The lit cells' mean largest sRGB channel, 0..1; 0 when ``lit`` is under ``PART_EPS``.

    The ``peak`` sum over the hue rows and the neutral row, divided by ``lit``.
    """
    return _brightness(_rows(table))


def dark_depth(table: HueTablePayload) -> float:
    """The dark cells' mean largest sRGB channel, 0..``DARK_PEAK``; 0 when ``dark`` is under ``PART_EPS``."""
    return _part(float(table.data[DARK_ROW, Col.PEAK]), dark(table))


def saturation(table: HueTablePayload) -> float:
    """The coloured cells' chroma-weighted mean saturation, >= 0.

    The sum of ``SATW`` over the sum of ``CHROMA``, over the hue rows; 0 when the coloured
    part is under ``PART_EPS``.
    """
    values = _rows(table)[:HUE_ROWS]
    chroma = float(values[:, Col.CHROMA].sum())
    if values[:, Col.N].sum() < bins.PART_EPS or chroma <= 0.0:
        return 0.0
    return float(values[:, Col.SATW].sum()) / chroma


def hues(table: HueTablePayload) -> NDArray[np.float64]:
    """The coloured cells' chroma share per 1/360 turn: 360 values, row i for hues i/360 to (i + 1)/360 turn.

    Each row is its share of the hue rows' chroma, scaled so the rows sum to the coloured
    part (so ``dark + neutral + hues.sum() == 1``, within ``PART_EPS``). All 0 when the
    coloured part is under ``PART_EPS``.
    """
    values = _rows(table)[:HUE_ROWS]
    coloured = float(values[:, Col.N].sum())
    chroma = values[:, Col.CHROMA]
    total = float(chroma.sum())
    if coloured < bins.PART_EPS or total <= 0.0:
        return np.zeros(HUE_ROWS, dtype=np.float64)
    return chroma * (coloured / total)


def slot_colors(sums: NDArray[np.float64], kinds: Sequence[bins.SlotKind]) -> NDArray[np.float64]:
    """The OKLab colour of each of k summed slots: k x 3, each at its own lightness.

    ``sums`` row j is slot j's table rows summed (``Col`` columns; ``bins.slot_sums``) and
    ``kinds[j]`` its kind (``bins.slot_kind``). A ``RANGE`` slot keeps its saturation:
    lightness = sum L / sum n, chroma over lightness = sum SATW / sum CHROMA (1e-9 at least),
    hue = atan2(sum b, sum a). An ``EXTRA`` slot is the mean colour: (sum L, sum a, sum b) / sum n.
    An ``EMPTY`` slot, and any whose sum n is 1e-9 or less, is black (0, 0, 0).

    Raises:
        ValueError: If ``sums`` is not k x ``COLUMNS`` or ``kinds`` is not k long.
    """
    values = np.asarray(sums, dtype=np.float64)
    if values.ndim != 2 or values.shape[1] != COLUMNS:
        raise ValueError(f"slot sums are k x {COLUMNS}, got {values.shape!r}")
    if len(kinds) != values.shape[0]:
        raise ValueError(
            f"slot colours take one kind per row of sums: {values.shape[0]} rows, {len(kinds)} kinds"
        )
    colors = np.zeros((values.shape[0], 3), dtype=np.float64)
    for row, (inside, kind) in enumerate(zip(values, kinds)):
        cells = inside[Col.N]
        if kind == bins.SlotKind.EMPTY or cells <= _NO_CELLS:
            continue
        if kind == bins.SlotKind.EXTRA:
            colors[row] = inside[Col.L : Col.B + 1] / cells
            continue
        lightness = inside[Col.L] / cells
        saturation = inside[Col.SATW] / max(inside[Col.CHROMA], _NO_CELLS)
        hue = math.atan2(inside[Col.B], inside[Col.A])
        colors[row] = (
            lightness,
            lightness * saturation * math.cos(hue),
            lightness * saturation * math.sin(hue),
        )
    return colors
