"""The hue table: one picture (or a smoothed run of pictures) summed by hue, and every rule about it.

A hue table is a 362 x 7 float32 matrix (``HueTablePayload``). Rows 0..359 are one per
degree of OKLCH hue and hold the picture's coloured cells; row 360 (``NEUTRAL_ROW``) holds
its lit neutral cells; row 361 (``DARK_ROW``) its dark cells. Each value is a sum over
that row's cells divided by the number of all cells (``Col`` names the columns), so the
``n`` column sums to 1.

Because every value is a sum divided by all cells, any weighted average of tables
(weights >= 0, summing to 1) is the table of the pooled pictures: ``Smooth`` can filter
a hue table with one share for every value and it stays a valid table.

This module is pure numpy: the dark limit, the neutral test, hue binning, the layout,
the distance between two tables and every reading live here and nowhere else. The nodes
that use them (``HueHistogram``, ``HueStats``, ``HueSlots``, ``HueSlice``, ``HueDistance``,
``Accent``) are adapters.

Example:
    >>> import numpy as np
    >>> table = measure(np.array([[1.0, 0.0, 0.0], [0.0, 0.0, 0.0]], np.float32), 0.07)
    >>> round(dark(table), 3), round(brightness(table), 3)
    (0.5, 1.0)
"""

from __future__ import annotations

import math
from collections.abc import Sequence
from enum import IntEnum
from typing import ClassVar, Final

import numpy as np
from numpy.typing import NDArray

from rasl.color.convert import convert
from rasl.signal import MatrixPayload, PayloadCoercionError, bins, payload

HUE_ROWS: Final = 360
"""Rows of coloured cells: one per degree of OKLCH hue, row i holding hues i to i + 1 degrees."""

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

PART_EPS: Final = 1e-6
"""A part (lit, dark, neutral, coloured) under this counts as none: its readings are 0."""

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
    "362 x 7: rows 0-359 the coloured cells by degree of OKLCH hue, 360 the lit neutral cells, "
    "361 the dark cells; columns n, peak, L, a, b, chroma, satw, each a sum over the row's cells "
    "divided by all cells"
)
"""The layout of a hue table in words: what every hue-table port's description starts from."""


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

_ZERO_CHROMA = 1e-9
"""OKLCH chroma at or under which a lit cell has no hue: it is neutral at any ``min_saturation``."""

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


def is_dark(srgb: NDArray[np.float32]) -> NDArray[np.bool_]:
    """Which cells are dark: largest sRGB channel under ``DARK_PEAK``, whatever the hue.

    Args:
        srgb: N x 3 sRGB values (any N, 0 included).

    Returns:
        N booleans.
    """
    cells = np.asarray(srgb, dtype=np.float32).reshape(-1, 3)
    return np.asarray(cells.max(axis=1, initial=-np.inf) < DARK_PEAK, dtype=np.bool_)


def is_coloured(srgb: NDArray[np.float32], min_saturation: float) -> NDArray[np.bool_]:
    """Which cells are coloured: not dark (``is_dark``), with OKLCH chroma at least
    ``min_saturation`` times OKLab lightness and above 0. The others that are not dark are
    neutral.

    The one cell test ``measure`` (the table's rows) and ``Accent`` (its candidates) share,
    so the two never disagree on what has colour.

    Args:
        srgb: N x 3 sRGB values in 0..1 (any N, 0 included; the caller clips and replaces NaN).
        min_saturation: Chroma over lightness under which a lit cell is neutral, > 0.

    Returns:
        N booleans.
    """
    cells = np.asarray(srgb, dtype=np.float32).reshape(-1, 3)
    lab = convert(cells, "srgb", "oklab").astype(np.float64)
    return _coloured(cells, lab[:, 0], np.hypot(lab[:, 1], lab[:, 2]), min_saturation)


def _coloured(
    cells: NDArray[np.float32], lightness: NDArray[np.float64], chroma: NDArray[np.float64], min_saturation: float
) -> NDArray[np.bool_]:
    """``is_coloured`` of N x 3 sRGB ``cells`` whose OKLab lightness and OKLCH chroma are already known.

    The rule itself, so ``measure`` classifies by it without converting the cells twice.
    """
    return ~is_dark(cells) & (chroma >= min_saturation * lightness) & (chroma > _ZERO_CHROMA)


def measure(srgb: NDArray[np.float32], min_saturation: float) -> HueTablePayload:
    """One picture's hue table.

    A cell is coloured when ``is_coloured``, in the hue row ``floor(hue in degrees) mod 360``;
    else dark when ``is_dark``; else neutral (lit, with OKLCH chroma under ``min_saturation``
    times its OKLab lightness, or 0).

    Args:
        srgb: N x 3 sRGB values in 0..1 (the caller clips and replaces NaN), N >= 1.
        min_saturation: Chroma over lightness under which a lit cell is neutral, > 0.

    Raises:
        ValueError: If ``srgb`` is not N x 3 with N >= 1.
    """
    cells = np.asarray(srgb, dtype=np.float32)
    if cells.ndim != 2 or cells.shape[1] != 3 or cells.shape[0] == 0:
        raise ValueError(f"measure takes N x 3 sRGB rows with N >= 1, got shape {cells.shape!r}")
    lab = convert(cells, "srgb", "oklab").astype(np.float64)
    lightness, a, b = lab[:, 0], lab[:, 1], lab[:, 2]
    chroma = np.hypot(a, b)
    peak = cells.max(axis=1).astype(np.float64)

    lit = ~is_dark(cells)
    coloured = _coloured(cells, lightness, chroma, min_saturation)
    rows = np.full(cells.shape[0], DARK_ROW, dtype=np.intp)
    rows[lit] = NEUTRAL_ROW
    rows[coloured] = np.floor(np.degrees(np.arctan2(b[coloured], a[coloured]))).astype(np.intp) % HUE_ROWS
    satw = np.divide(chroma * chroma, lightness, out=np.zeros_like(chroma), where=lightness > 0.0)

    values = np.column_stack([np.ones_like(peak), peak, lightness, a, b, chroma, satw])
    table = np.bincount(
        (rows[:, None] * COLUMNS + _COLUMN_INDEX).ravel(), weights=values.ravel(), minlength=ROWS * COLUMNS
    ).reshape(ROWS, COLUMNS)
    return HueTablePayload((table / cells.shape[0]).astype(np.float32))


def distance(x: HueTablePayload, y: HueTablePayload) -> float:
    """How far apart two tables are, >= 0; 0 for equal tables.

    The sum of: half the L1 change of the kinds (coloured part, neutral part, dark part);
    when both have a coloured part over ``PART_EPS``, the circular earth mover's distance
    between their hue distributions (each hue row's cells over its coloured part) in
    degrees / 180, times the smaller coloured part; and the change of ``brightness``, times
    the smaller lit part.

    It does not grow with the frame rate or the cell count: for a still picture it sees
    only capture noise, and a cell jittering across a 1-degree row boundary costs about
    1 degree, not a whole row. Each part is weighted by the share of the picture it is
    measured over, so a few cells crossing the dark limit cost their share, not a
    brightness change of the whole picture.
    """
    tx, ty = _rows(x), _rows(y)
    kinds_x, kinds_y = _kinds(tx), _kinds(ty)
    total = 0.5 * float(np.abs(kinds_x - kinds_y).sum())
    coloured_x, coloured_y = float(kinds_x[0]), float(kinds_y[0])
    if coloured_x > PART_EPS and coloured_y > PART_EPS:
        gap = np.cumsum(tx[:HUE_ROWS, Col.N] / coloured_x - ty[:HUE_ROWS, Col.N] / coloured_y)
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
    return numerator / part if part >= PART_EPS else 0.0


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
    if values[:, Col.N].sum() < PART_EPS or chroma <= 0.0:
        return 0.0
    return float(values[:, Col.SATW].sum()) / chroma


def hues(table: HueTablePayload) -> NDArray[np.float64]:
    """The coloured cells' chroma share per degree: 360 values, row i for hues i to i + 1.

    Each row is its share of the hue rows' chroma, scaled so the rows sum to the coloured
    part (so ``dark + neutral + hues.sum() == 1``, within ``PART_EPS``). All 0 when the
    coloured part is under ``PART_EPS``.
    """
    values = _rows(table)[:HUE_ROWS]
    coloured = float(values[:, Col.N].sum())
    chroma = values[:, Col.CHROMA]
    total = float(chroma.sum())
    if coloured < PART_EPS or total <= 0.0:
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
    raise NotImplementedError



class SlotKind(IntEnum):
    """What one row of a slots matrix (``SlotCol``) holds."""

    EMPTY = 0
    """No slot: the row's colour is black and its share 0."""
    HUE = 1
    """A slice of the hue wheel (``slice_rows`` of its centre and width)."""
    NEUTRAL = 2
    """The lit neutral cells (``NEUTRAL_ROW``)."""


class SlotCol(IntEnum):
    """The columns of a slots matrix: k x 3, one row per slot, written by ``HueSlots``, read by ``HueSlice``."""

    KIND = 0
    """``SlotKind``, as a float (0, 1 or 2)."""
    CENTRE = 1
    """A hue slot's centre, in degrees of OKLCH hue, 0 <= centre < 360; NaN for any other kind."""
    WIDTH = 2
    """A hue slot's width, in degrees, 1..360; NaN for any other kind."""


SLOT_COLUMNS: Final = len(SlotCol)
"""Columns of a slots matrix."""

SLOTS_LAYOUT: Final = (
    "k x 3, one row per slot: kind (0 empty, 1 hue, 2 neutral), centre in degrees of OKLCH hue "
    "(NaN unless hue), width in degrees (NaN unless hue)"
)
"""The layout of a slots matrix in words: what every slots port's description starts from."""


def slice_rows(centre_deg: float, width_deg: float) -> NDArray[np.intp]:
    """The hue rows a hue slot covers, in order round the wheel from its first row.

    With ``c = floor(centre_deg)`` and ``w = min(round(width_deg), 360)``: rows
    ``(c + j) mod 360`` for ``j`` from ``-(w // 2)`` to ``w - w // 2 - 1``, so ``w`` rows
    centred on row ``c`` (one more after it than before when ``w`` is even). ``HueSlots``
    picks a slice by its centre row, so a slots row it writes names exactly the rows it chose.

    Raises:
        ValueError: If ``centre_deg`` or ``width_deg`` is not finite, or ``w`` is under 1.
    """
    if not (math.isfinite(centre_deg) and math.isfinite(width_deg)):
        raise ValueError(f"a hue slot's centre and width are finite, got {centre_deg!r} and {width_deg!r}")
    width = min(round(width_deg), HUE_ROWS)
    if width < 1:
        raise ValueError(f"a hue slot is at least 1 degree wide, got {width_deg!r}")
    centre = math.floor(centre_deg) % HUE_ROWS
    return (centre + np.arange(-(width // 2), width - width // 2, dtype=np.intp)) % HUE_ROWS
