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
that use them (``HueHistogram``, ``HueStats``, ``HueSlices``, ``HueDistance``, ``Accent``)
are adapters.

Example:
    >>> import numpy as np
    >>> table = measure(np.array([[1.0, 0.0, 0.0], [0.0, 0.0, 0.0]], np.float32), 0.07)
    >>> round(dark(table), 3), round(brightness(table), 3)
    (0.5, 1.0)
"""

from __future__ import annotations

from enum import IntEnum
from typing import ClassVar, Final

import numpy as np
from numpy.typing import NDArray

from rasl.signal import MatrixPayload, payload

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
        super().__init__(data)

    @classmethod
    def _from_data(cls, data: NDArray[np.float32]) -> "HueTablePayload":
        """A plain matrix's data as a hue table, for a port that retypes it.

        Raises:
            PayloadCoercionError: If the data is not a valid table (the constructor's
                ``ValueError``, its message kept).
        """
        raise NotImplementedError


def is_dark(srgb: NDArray[np.float32]) -> NDArray[np.bool_]:
    """Which cells are dark: largest sRGB channel under ``DARK_PEAK``, whatever the hue.

    Args:
        srgb: N x 3 sRGB values (any N, 0 included).

    Returns:
        N booleans.
    """
    raise NotImplementedError


def measure(srgb: NDArray[np.float32], min_saturation: float) -> HueTablePayload:
    """One picture's hue table.

    A cell is dark when ``is_dark``; else neutral when its OKLCH chroma is under
    ``min_saturation`` times its OKLab lightness (or is 0); else coloured, in the hue row
    ``floor(hue in degrees) mod 360``.

    Args:
        srgb: N x 3 sRGB values in 0..1 (the caller clips and replaces NaN), N >= 1.
        min_saturation: Chroma over lightness under which a lit cell is neutral, > 0.

    Raises:
        ValueError: If ``srgb`` is not N x 3 with N >= 1.
    """
    raise NotImplementedError


def distance(x: HueTablePayload, y: HueTablePayload) -> float:
    """How far apart two tables are, >= 0; 0 for equal tables.

    The sum of: half the L1 change of the kinds (coloured part, neutral part, dark part);
    when both have a coloured part over ``PART_EPS``, the circular earth mover's distance
    between their hue distributions (each hue row's cells over its coloured part) in
    degrees / 180, times the smaller coloured part; and the change of ``brightness``.

    It does not grow with the frame rate or the cell count: for a still picture it sees
    only capture noise, and a cell jittering across a 1-degree row boundary costs about
    1 degree, not a whole row.
    """
    raise NotImplementedError


def lit(table: HueTablePayload) -> float:
    """The part of the picture that is lit: 1 minus the dark row's ``n``, 0..1."""
    raise NotImplementedError


def dark(table: HueTablePayload) -> float:
    """The part of the picture that is dark: the dark row's ``n``, 0..1."""
    raise NotImplementedError


def neutral(table: HueTablePayload) -> float:
    """The part of the picture that is lit and neutral: the neutral row's ``n``, 0..1."""
    raise NotImplementedError


def brightness(table: HueTablePayload) -> float:
    """The lit cells' mean largest sRGB channel, 0..1; 0 when ``lit`` is under ``PART_EPS``."""
    raise NotImplementedError


def dark_depth(table: HueTablePayload) -> float:
    """The dark cells' mean largest sRGB channel, 0..``DARK_PEAK``; 0 when ``dark`` is under ``PART_EPS``."""
    raise NotImplementedError


def saturation(table: HueTablePayload) -> float:
    """The coloured cells' chroma-weighted mean saturation (sum of ``SATW`` / sum of ``CHROMA``
    over the hue rows), >= 0; 0 when their chroma sums under ``PART_EPS``."""
    raise NotImplementedError


def hues(table: HueTablePayload) -> NDArray[np.float64]:
    """The coloured cells' chroma share per degree: 360 values, row i for hues i to i + 1.

    Each row is its share of the hue rows' chroma, scaled so the rows sum to the coloured
    part (so ``dark + neutral + hues.sum() == 1``). All 0 when the chroma sums under
    ``PART_EPS``.
    """
    raise NotImplementedError

