"""HueSlices transform node: a hue table's main colours, each counted over a slice of the hue wheel."""

from __future__ import annotations

import math
from typing import Literal

import numpy as np
from numpy.typing import NDArray
from pydantic import Field

from rasl.color import OklabColorPayload
from rasl.color.hue_table import (
    HUE_ROWS,
    NEUTRAL_ROW,
    PART_EPS,
    ROWS,
    Col,
    HueTablePayload,
    dark,
    lit,
    neutral,
)
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame, FramePayload, MatrixPayload

KEEP_MARGIN = 1.2
"""Edge a slot already shown has: over a newcomer, and its place over a nearby better one.

Its score counts this many times over and it stays while it covers ``min_coverage /
KEEP_MARGIN`` of the picture, so a slot at the last place or at the coverage limit does
not come and go; and its slice stays put until one within ``slice_width`` of it scores
this many times higher, so noise on a gradient does not move it.
"""

CHROMA_SCALE = 0.2
"""OKLCH chroma that doubles a candidate's score at vividness 1 (about a vivid sRGB colour)."""

EMPTY_KIND, HUE_KIND, NEUTRAL_KIND, OFF_KIND = 0, 1, 2, 3
"""The values of the ``kinds`` output: an empty row, a hue slot, the neutral slot, the off row."""

_EPS = 1e-9
"""A coverage, share or count under this is none."""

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


@node("HueSlicesNode", "HueSlices")
class HueSlicesNode(BaseNode):
    """Picks a hue table's ``count`` main colours (slots), and the part of the picture each one lights.

    A hue slot is a slice of the hue wheel ``slice_width`` degrees wide, centred on one of
    the table's top hues; each hue row scores ``cells x (1 + vividness x mean chroma /
    0.2)``. Slices go where they hold the most score, centres at least ``slice_width``
    apart, so hues closer than that share one slot. A slice counts only when it covers at
    least ``min_coverage`` of the whole picture. The neutral cells are one more candidate,
    scored and margined the same way. A slot already shown has an edge of 1.2 (its score,
    its coverage limit, and its place against a better slice nearby). When no candidate
    reaches ``min_coverage`` but part of the picture is lit, the best one is taken anyway:
    a lit picture never shows all off.

    Every output has a fixed size of ``count + 1`` rows (1 for ``uncounted``): ``count``
    slot rows, then the off row. A slot keeps its row while it lasts; a new one takes a
    row its own kind freed in the same table (the nearest hue; the neutral slot's row),
    else the lowest free. Decisions move once per new table (a new timestamp): re-reads
    of a table change nothing.

    - ``colors`` (OKLab): a hue slot's colour at its own lightness: the hue of the slice's
      summed a and b, chroma over lightness = summed ``SATW`` / summed chroma, lightness =
      summed L / cells; the neutral slot's mean L, a, b; empty and off rows black (L = 0).
    - ``shares`` (>= 0, summing to 1): a slot's cells; the off row the dark part (plus the
      uncounted part with ``uncounted off``). With ``spread`` the slots shown share the
      whole lit part in proportion to what they count.
    - ``uncounted`` (1 x 1, 0..1): the lit part counted to no slot.
    - ``kinds``: 0 empty, 1 hue slot, 2 neutral slot, 3 off row.
    - ``centres``: a hue slot's slice centre in degrees, 0..359; 0 for any other row.

    Every output is written on every pull once a table has come; nothing before. A config
    reload takes new ``slice_width``, ``min_coverage``, ``vividness`` and ``uncounted`` at
    once, keeping the slots; ``count`` fixes the output sizes when the graph is built, so
    a reload that changes it is refused whole.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 432; }
            node Reshape cells { components 3; connect capture; }
            node HueHistogram table { connect cells; }
            node HueSlices slots { count 4; slice_width 22; connect table; }
            node ConsoleSink show { fps 1; connect slots.shares; }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of a HueSlices node."""

        count: int = Field(4, ge=1, le=64, description="How many colour slots (plus one off row)")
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
        uncounted: Literal["spread", "off"] = Field(
            "spread",
            description="Lit cells with no slot: 'spread' leaves them out (the slots share their part), 'off' counts them as off",
        )

    inputs = PortGroup.inputs(input=InputPortSpec(HueTablePayload, count=ROWS))
    outputs = PortGroup.outputs(
        colors=OutputPortSpec(OklabColorPayload),
        shares=OutputPortSpec(MatrixPayload, components=1),
        uncounted=OutputPortSpec(MatrixPayload, components=1, count=1),
        kinds=OutputPortSpec(MatrixPayload, components=1),
        centres=OutputPortSpec(MatrixPayload, components=1),
    )

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._count = int(config.count)
        rows = self._count + 1
        self.outputs = PortGroup.outputs(
            colors=OutputPortSpec(OklabColorPayload, count=rows),
            shares=OutputPortSpec(MatrixPayload, components=1, count=rows),
            uncounted=OutputPortSpec(MatrixPayload, components=1, count=1),
            kinds=OutputPortSpec(MatrixPayload, components=1, count=rows),
            centres=OutputPortSpec(MatrixPayload, components=1, count=rows),
        )
        self._apply_settings(config)
        self._topic = f"hue_slices.{self.id}"
        self._last_stamp: float | None = None  # the timestamp of the last table seen
        self._stamp = 0.0  # the timestamp of the table the held outputs come from
        self._rows: list[int] = [_EMPTY] * self._count  # what each slot row holds: a centre row, neutral, empty
        self._held: dict[str, FramePayload] | None = None  # each output's payload, by port

    def _apply_settings(self, config: Config) -> None:
        """Take every setting but ``count``."""
        self._vividness = float(config.vividness)
        self._min_coverage = float(config.min_coverage)
        self._width = int(config.slice_width)
        self._slice = np.arange(-(self._width // 2), self._width - self._width // 2)  # a slice's rows, by centre
        half = self._width // 2
        self._triangle = (half + 1 - np.abs(np.arange(-half, half + 1))).astype(np.float64)
        self._near = np.arange(1 - self._width, self._width)  # centres closer than a slice width
        self._spread = config.uncounted == "spread"

    def update_config(self, config: Config) -> None:
        """Take new settings while running, keeping the slots.

        Raises:
            ValueError: If ``count`` changed: no setting is taken; restart the node to change it.
        """
        if int(config.count) != self._count:
            raise ValueError(
                f"HueSlices {self.id}: count cannot change on a reload ({self._count} -> {config.count}); "
                "no setting was applied; restart the node to change it"
            )
        self._apply_base_config(config)
        self._apply_settings(config)

    def _select(self, table: NDArray[np.float64], floor: float, limit: int) -> list[tuple[int, int | None]]:
        """Up to ``limit`` slots, best first, as (centre row or ``_NEUTRAL``, the slot row it held or None).

        A shown hue slot is tracked first, strongest first: its slice stays, unless one
        within ``slice_width`` of it holds ``KEEP_MARGIN`` times its score, or a stronger
        slot's slice took its place; then it moves to the best such place, or is gone if
        there is none. New slices go where they hold the highest score, best first. No two
        centres are closer than ``slice_width``, so slices never overlap. A candidate needs
        coverage ``floor`` (a shown one ``floor / KEEP_MARGIN``) and is ranked by its
        slice's score (a shown one's times ``KEEP_MARGIN``). The neutral cells are one more
        candidate, scored and margined the same way.
        """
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
                if blocked[old] or slice_score[best] > KEEP_MARGIN * slice_score[old]:
                    centre = best
            if blocked[centre] or cover[centre] <= _EPS or cover[centre] * KEEP_MARGIN < floor:
                continue  # gone
            picked.append((float(slice_score[centre]) * KEEP_MARGIN, centre, row))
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
        margin = 1.0 if held is None else KEEP_MARGIN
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

    def _decide(self, payload: HueTablePayload) -> dict[str, FramePayload]:
        """Move the slots for a new table, and build every output's payload."""
        table = np.asarray(payload.data, dtype=np.float64)
        lit_part = lit(payload)
        chosen: list[tuple[int, int | None]] = []
        if lit_part > PART_EPS:
            chosen = self._select(table, self._min_coverage, self._count)
            if not chosen:  # nothing reaches min_coverage: the best one anyway
                chosen = self._select(table, 0.0, 1)
        self._rows = self._assign(chosen)

        rows = self._count + 1
        colors = np.zeros((rows, 3), dtype=np.float64)
        shares = np.zeros(rows, dtype=np.float64)
        kinds = np.full(rows, EMPTY_KIND, dtype=np.float32)
        centres = np.zeros(rows, dtype=np.float32)
        kinds[-1] = OFF_KIND
        for row, centre in enumerate(self._rows):
            if centre == _EMPTY:
                continue
            if centre == _NEUTRAL:
                cells = neutral(payload)
                colors[row] = table[NEUTRAL_ROW, Col.L : Col.B + 1] / max(cells, _EPS)
                shares[row] = cells
                kinds[row] = NEUTRAL_KIND
                continue
            inside = table[(centre + self._slice) % HUE_ROWS].sum(axis=0)
            lightness = inside[Col.L] / max(inside[Col.N], _EPS)
            saturation = inside[Col.SATW] / max(inside[Col.CHROMA], _EPS)
            hue = math.atan2(inside[Col.B], inside[Col.A])
            colors[row] = (lightness, lightness * saturation * math.cos(hue), lightness * saturation * math.sin(hue))
            shares[row] = inside[Col.N]
            kinds[row] = HUE_KIND
            centres[row] = centre

        counted = float(shares[:-1].sum())
        uncounted = max(lit_part - counted, 0.0)
        shares[-1] = dark(payload)
        if self._spread and counted > _EPS:
            shares[:-1] *= lit_part / counted
        else:
            shares[-1] += uncounted
        shares = np.clip(shares, 0.0, None)
        shares /= max(float(shares.sum()), _EPS)

        return {
            "colors": OklabColorPayload(colors.astype(np.float32)),
            "shares": MatrixPayload(shares.astype(np.float32).reshape(-1, 1)),
            "uncounted": MatrixPayload(np.array([[min(uncounted, 1.0)]], dtype=np.float32)),
            "kinds": MatrixPayload(kinds.reshape(-1, 1)),
            "centres": MatrixPayload(centres.reshape(-1, 1)),
        }

    async def pull(self, tick: TickContext) -> None:
        """On a new table, move the slots; then write every output."""
        frame = self.inputs.input.read()
        if frame is not None and frame.timestamp != self._last_stamp:
            self._last_stamp = self._stamp = frame.timestamp
            table = frame.payload
            assert isinstance(table, HueTablePayload)  # the port takes only hue tables
            self._held = self._decide(table)
        if self._held is None:
            return
        for name, payload in self._held.items():
            getattr(self.outputs, name).write(
                Frame(topic=self._topic, timestamp=self._stamp, payload=payload.detached(), metadata=self._metadata)
            )
