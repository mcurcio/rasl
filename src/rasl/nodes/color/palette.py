"""Palette transform node: a picture's main hues, each counted over a slice of the hue wheel around it."""

from __future__ import annotations

import math
from typing import Literal

import numpy as np
from numpy.typing import NDArray
from pydantic import Field

from rasl.color import ColorPayload, RgbColorPayload, convert
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame, MatrixPayload
from rasl.units import Duration

_CHROMA_SCALE = 0.2
"""OKLCH chroma that doubles a candidate's score at vividness 1 (about a vivid sRGB colour)."""

_DARK_PEAK = 0.11
"""Largest sRGB channel under which a cell is dark: it counts as off, and is not the accent (unless all are).

Measured on the largest channel, the same for every hue: deep blue (0, 0, 0.35) is as lit
as grey 0.35, while on OKLab lightness it would read darker than grey 0.2. Video black is
not 0: limited-range ("TV") video puts black at code 16 of 255, and capture noise of 3/255
around it brings the largest channel of 5000 noisy cells up to 27.8/255. 0.11 (code 28)
keeps all of that dark, so a picture that is 90% black lights 10% of the lights whatever
the source's range. It costs the darkest shadows of a dark scene (under about a tenth of
the video range above black).
"""

_BINS = 360
"""Hue histogram bins: one per degree of OKLCH hue."""

_KEEP_MARGIN = 1.2
"""Edge a slot already shown has: over a newcomer, and its place over a nearby better one.

Its score counts this many times over and it stays while it covers ``min_coverage /
_KEEP_MARGIN`` of the picture, so a slot at the last place or at the coverage limit does
not come and go; and its slice stays put until one within ``slice_width`` of it scores
this many times higher, so noise on a gradient does not move it.
"""

_PROBE_LIGHTNESS = 0.1
"""OKLab lightness at which a slot's colour is first rendered, before it is raised to full brightness.

Low enough that any sRGB chromaticity stays under 1 in linear light there: the darkest
colour at full brightness, pure blue, has lightness 0.452, and (0.1 / 0.452) cubed is
0.011. So the clip in ``convert`` removes only negative (out of gamut) channels.
"""

_EPS = 1e-9
_LIT_EPS = 1e-6
"""Smoothed lit part under which the picture counts as all dark (an exponential filter never reaches 0)."""

# The measurement of a frame, and the smoothed state: one vector, every total a fraction of all cells.
_N, _W, _A, _B, _Q = range(5)  # per hue bin: cells, chroma, OKLab a, OKLab b, chroma x chroma / L
_HIST = _BINS * 5
_NEUTRAL_N, _NEUTRAL_W, _NEUTRAL_L, _NEUTRAL_A, _NEUTRAL_B = range(_HIST, _HIST + 5)  # cells, chroma, L, a, b
_DARK = _HIST + 5  # dark cells
_LIT_PEAK = _HIST + 6  # largest sRGB channel summed over the lit cells
_DARK_LEVEL = _HIST + 7  # largest sRGB channel summed over the dark cells
_SIZE = _HIST + 8

# A row of the palette holds a hue slot (its centre bin, 0..359), the neutral slot, or nothing
_NEUTRAL_ROW = -1
_EMPTY = -2

_TIE = 1e-6
"""Weight of the triangle-summed score in a slice's rank: it only breaks ties between equal slices.

Of the places where a slice holds the same colour, it picks the one whose colour sits
nearest the slice's centre.
"""


def _circular_conv(values: NDArray[np.float64], kernel: NDArray[np.float64]) -> NDArray[np.float64]:
    """``values`` (one per hue bin) convolved with a symmetric odd-length ``kernel``, wrapping at 360."""
    half = kernel.size // 2
    padded = np.concatenate([values[-half:], values, values[:half]])
    return np.convolve(padded, kernel, mode="valid")


def _circular_sum(values: NDArray[np.float64], offsets: NDArray[np.intp]) -> NDArray[np.float64]:
    """For each hue bin c, the sum of ``values`` over bins ``c + offsets`` (consecutive, from <= 0 to >= 0), wrapping."""
    before, after = -int(offsets[0]), int(offsets[-1])
    padded = np.concatenate([values[_BINS - before :], values, values[:after]])
    return np.convolve(padded, np.ones(offsets.size), mode="valid")


def _hue_gap(a: NDArray[np.intp] | int, b: NDArray[np.intp] | int) -> NDArray[np.intp]:
    """Degrees between hue bins ``a`` and ``b`` the short way round the wheel, 0..180."""
    d = np.abs(np.asarray(a) - np.asarray(b)) % _BINS
    return np.minimum(d, _BINS - d)


@node("PaletteNode", "Palette")
class PaletteNode(BaseNode):
    """Finds the picture's ``count`` main colours and how much of it each one lights.

    Meant for a TV picture sent as a few hundred cells (HyperHDR's 16x9 grid, say): a
    plain average of such a picture is a washed-out grey, while this node keeps its
    vivid dominant colours.

    Every cell is one of three kinds. Dark: largest sRGB channel under 0.11 (black, and
    the black of limited-range video, code 16 of 255, with its noise), the same limit
    for every hue; it counts as off.
    Neutral: lit, with OKLCH chroma under ``min_saturation`` times its lightness (grey,
    white, snow, a faint tint): its light at full brightness would be near white.
    Coloured: the rest.

    Smoothing. Each new frame is measured (a 360-bin histogram of the coloured cells'
    OKLCH hue, one bin per degree; the neutral cells' totals; the dark part; the lit
    cells' largest channels), and the measurement moves a held state by an exponential filter
    with time constant ``smoothing``: after one ``smoothing`` a change is 63% taken up,
    after three 95%. The filter follows the ticks' ``dt``, not the frame rate. So a cell
    that changes for one frame barely shows, and shares do not jitter. The first frame
    is taken as it is. Everything below is read from the smoothed state.

    Slices. A hue slot is a slice of the hue wheel ``slice_width`` degrees wide, centred
    on the colour of one of the picture's top hues. Each hue bin scores ``cells x (1 +
    vividness x mean chroma / 0.2)``: how much colour sits at that hue, weighted by its
    colourfulness. The first slice goes where it holds the highest score, the next where
    it holds the most without overlapping the first, and so on (slice centres at least
    ``slice_width`` apart); of equal places, the one whose colour sits nearest the
    centre. So hues closer than ``slice_width`` share one slice and one slot (pure blue
    and a pale tint of it, 20 degrees apart, are one sky; a hue that is 15 degrees wide
    is one colour), while hues further apart get their own (red and orange, 24 degrees
    apart, with the default 22). A slice counts only when it covers at least
    ``min_coverage`` of the whole picture. The neutral cells form one more candidate,
    scored the same way. The best ``count`` candidates, ranked by the score inside the
    slice, become the slots. A slot already shown has an edge of 1.2: its score counts
    1.2 times and it stays while it covers ``min_coverage / 1.2``, so a near tie or a hue
    at the limit does not flash in and out; and its slice stays put until one within
    ``slice_width`` of it holds 1.2 times its score, so noise on a gradient does not move
    it, while a hue that drifts away is followed (the slot keeps its row). When no
    candidate reaches ``min_coverage`` but part of the picture is lit, the best one is
    taken anyway, so a lit picture never shows as all off.

    A slot's colour. A hue slot's hue is the chroma-weighted mean hue of the cells
    inside its slice, and its saturation (chroma over lightness) their chroma-weighted
    mean: always a hue the picture holds, and as vivid as its cells. The neutral slot's
    colour is the neutral cells' mean colour, so its saturation is under
    ``min_saturation`` and snow comes out white or pale blue. Every slot colour is then
    raised to full brightness: the same light scaled until its largest sRGB channel is
    1, which keeps its OKLCH hue and its ratio of chroma to lightness (channels out of
    the sRGB gamut are clipped to 0 first). So a dark scene still gives clean colours;
    how bright the picture is comes out on ``brightness``.

    Shares are fractions of all cells. Dark cells always count as off: their part is the
    off row's share. A coloured cell inside a slice counts to that slot, and a neutral
    cell to the neutral slot. The rest are not counted: coloured cells outside every
    slice, and the neutral cells when the neutral slot missed the cut (one rule for any
    lit cell with no slot shown). ``uncounted`` says where their part goes: ``spread``
    leaves them out, so the slots shown share the whole lit part in proportion to what
    they count; ``off`` adds it to the off row, like black. Either way a picture that is
    90% black and 10% one hue gives that hue 0.1 and the off row 0.9.

    ``colors`` and ``shares`` have a fixed size of ``count + 1`` rows: ``count`` slot
    rows, then the off row (black, the dark share, plus the uncounted part with ``off``).
    A slot keeps its row while it lasts, whatever its rank and wherever its hue drifts;
    a row with no slot is black with share 0. A new slot takes the row of a slot that
    went in the same frame (the one whose hue was nearest), or else the lowest free row,
    so a change of slots never moves the colours of the others. ``shares`` sum to 1.

    ``brightness`` (1 x 1, 0..1) undoes the lift to full brightness: it is the mean of
    the lit cells' largest sRGB channel, smoothed the same way; 0 when no cell is lit.
    Multiplying the full-brightness, sRGB-encoded colours by it gives lights at the
    level the screen shows them: a screen of full red gives 1 (full red lights), a
    screen of grey 0.5 gives 0.5. The dark part already turns its share of the lights
    off, so it is not counted again here.

    ``accent`` is the single most colourful cell (highest OKLCH chroma) that is not
    dark; when every cell is dark, the most colourful of them all. It is that cell's
    colour as it came in, from the newest frame, not smoothed.

    The measurements behind the palette are outputs too, all read from the smoothed
    state, each 1 x 1 in 0..1 unless said otherwise:

    - ``dark``: the part of the whole picture that is dark (the off row's share, without
      the uncounted part ``uncounted off`` adds to it).
    - ``dark_depth``: how deep the dark part is: the dark cells' mean largest sRGB
      channel, from 0 (true black) up to the 0.11 limit (limited-range video black reads
      0.063); 0 when no cell is dark.
    - ``neutral``: the part of the whole picture that is lit and neutral.
    - ``uncounted``: the part of the whole picture that is lit but counted to no slot:
      coloured cells outside every slice, and the neutral cells when the neutral slot
      missed the cut. With ``uncounted off`` it is in the off row's share (off row =
      ``dark`` + ``uncounted``); with ``spread`` the slots' shares already include it.
    - ``saturation``: the coloured cells' mean saturation (chroma over lightness,
      chroma-weighted, the measure the slot colours use); 0 when no cell is coloured.
    - ``hues`` (360 x 1): the coloured cells' chroma-weighted OKLCH hue histogram. Row
      i covers hues i to i + 1 degrees; each row is its share of the coloured cells'
      chroma, scaled so the rows sum to the part of the whole picture that is coloured
      (so ``dark``, ``neutral`` and the sum of ``hues`` add up to 1). All 0 when no cell
      is coloured.

    The input is a color payload of any model, or a plain matrix of N x 3 rows taken
    as sRGB (values outside 0..1 are clipped, NaN read as 0). A new frame is one whose
    timestamp differs from the last one seen; a re-read of the same frame writes the
    held result again. Nothing is written before the first frame; from then on every
    output is written on every pull. When frames stop, the last result holds: gate the
    lights on a separate "picture is off" signal (``Threshold``) if they should go dark.

    A config reload keeps the smoothed state and the slots and takes new
    ``vividness``, ``min_saturation``, ``min_coverage``, ``slice_width``, ``uncounted``
    and ``smoothing`` at once. ``count`` sets the output sizes, which are fixed when the
    graph is built: a reload that changes it is refused whole (the node keeps all its old
    settings and logs the error); restart the node to change it.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 432; }
            node Reshape cells { components 3; connect capture; }
            node Palette screen {
                count 4;
                vividness 1.5;
                min_saturation 0.07;
                min_coverage 0.03;
                slice_width 22;
                uncounted spread;
                smoothing 300ms;
                connect cells;
            }
            node ConsoleSink main_colors { fps 1; connect screen.colors; }
            node ConsoleSink level { fps 1; connect screen.brightness; }
            node ConsoleSink sparkle { fps 1; connect screen.accent; }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of a Palette node."""

        count: int = Field(4, ge=1, le=64, description="How many colour slots the palette holds (plus one off row)")
        vividness: float = Field(
            1.0,
            ge=0.0,
            le=4.0,
            description="How much chroma raises a candidate's score; 0 ranks by coverage alone",
        )
        min_saturation: float = Field(
            0.07,
            ge=0.02,
            le=0.5,
            description=(
                "OKLCH chroma over lightness under which a lit cell counts as neutral (grey, white, a faint tint); "
                "at least 0.02, above 8-bit grey noise"
            ),
        )
        min_coverage: float = Field(
            0.03,
            ge=0.0,
            le=1.0,
            description="Least part of the whole picture a hue's slice, or the neutral cells, must cover to take a slot",
        )
        slice_width: int = Field(
            22,
            ge=5,
            le=120,
            description="Degrees of hue each slot's slice covers, centred on its hue; slices never overlap",
        )
        uncounted: Literal["spread", "off"] = Field(
            "spread",
            description="Lit cells with no slot: 'spread' leaves them out (the slots share their lights), 'off' counts them as off",
        )
        smoothing: Duration = Field(
            Duration("300ms"),
            description="Time constant of the smoothing over frames (e.g. '300ms'); '0ms' turns it off",
        )

    inputs = PortGroup.inputs(input=InputPortSpec((MatrixPayload, ColorPayload)))
    outputs = PortGroup.outputs(
        colors=OutputPortSpec(RgbColorPayload),
        shares=OutputPortSpec(MatrixPayload, components=1),
        brightness=OutputPortSpec(MatrixPayload, components=1, count=1),
        accent=OutputPortSpec(RgbColorPayload, count=1),
        dark=OutputPortSpec(MatrixPayload, components=1, count=1),
        dark_depth=OutputPortSpec(MatrixPayload, components=1, count=1),
        neutral=OutputPortSpec(MatrixPayload, components=1, count=1),
        uncounted=OutputPortSpec(MatrixPayload, components=1, count=1),
        saturation=OutputPortSpec(MatrixPayload, components=1, count=1),
        hues=OutputPortSpec(MatrixPayload, components=1, count=_BINS),
    )

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._count = int(config.count)
        # The output sizes are fixed by config (rasl-00l): count slots, then the off row
        self.outputs = PortGroup.outputs(
            colors=OutputPortSpec(RgbColorPayload, count=self._count + 1),
            shares=OutputPortSpec(MatrixPayload, components=1, count=self._count + 1),
            brightness=OutputPortSpec(MatrixPayload, components=1, count=1),
            accent=OutputPortSpec(RgbColorPayload, count=1),
            dark=OutputPortSpec(MatrixPayload, components=1, count=1),
            dark_depth=OutputPortSpec(MatrixPayload, components=1, count=1),
            neutral=OutputPortSpec(MatrixPayload, components=1, count=1),
            uncounted=OutputPortSpec(MatrixPayload, components=1, count=1),
            saturation=OutputPortSpec(MatrixPayload, components=1, count=1),
            hues=OutputPortSpec(MatrixPayload, components=1, count=_BINS),
        )
        self._apply_settings(config)
        self._topic = f"palette.{self.id}"

        self._last_stamp: float | None = None
        self._elapsed = 0.0  # seconds of ticks since the state last moved
        self._state: NDArray[np.float64] | None = None  # the smoothed measurement (layout at _SIZE)
        self._rows: list[int] = [_EMPTY] * self._count  # what each slot row holds: a centre bin, neutral, empty
        self._held: dict[str, ColorPayload | MatrixPayload] | None = None  # each output's payload, by port

    def _apply_settings(self, config: Config) -> None:
        self._vividness = float(config.vividness)
        self._min_saturation = float(config.min_saturation)
        self._min_coverage = float(config.min_coverage)
        self._width = int(config.slice_width)
        self._slice = np.arange(-(self._width // 2), self._width - self._width // 2)  # a slice's bins, by centre
        half = self._width // 2
        self._triangle = (half + 1 - np.abs(np.arange(-half, half + 1))).astype(np.float64)
        self._near = np.arange(1 - self._width, self._width)  # centres closer than a slice width
        self._spread = config.uncounted == "spread"
        self._tau = float(config.smoothing.seconds)

    def update_config(self, config: Config) -> None:
        """Take new settings while running, keeping the smoothed state and the slots.

        Raises:
            ValueError: If ``count`` changed: the output sizes were fixed when the graph
                was built, so the node takes none of the new settings and keeps its old
                ones until it is restarted.
        """
        if int(config.count) != self._count:
            raise ValueError(
                f"Palette {self.id}: count cannot change on a reload ({self._count} -> {config.count}); "
                "no setting was applied; restart the node to change it"
            )
        self._apply_base_config(config)
        self._apply_settings(config)

    @staticmethod
    def _to_srgb(frame: Frame) -> NDArray[np.float32]:
        """The frame's cells as sRGB, shape (N, 3), in 0..1 with NaN read as 0.

        Raises:
            ValueError: If a plain matrix is not N x 3.
        """
        payload = frame.payload
        if isinstance(payload, RgbColorPayload):
            data = np.asarray(payload, dtype=np.float32)
        elif isinstance(payload, ColorPayload):
            data = np.asarray(payload.to_model(RgbColorPayload), dtype=np.float32)
        else:
            data = np.asarray(payload, dtype=np.float32)
            if data.ndim != 2 or data.shape[1] != 3:
                raise ValueError(f"Palette takes N x 3 sRGB rows, got shape {data.shape!r}")
        return np.clip(np.nan_to_num(data, nan=0.0), 0.0, 1.0)

    def _measure(
        self, lab: NDArray[np.float64], chroma: NDArray[np.float64], peak: NDArray[np.float64]
    ) -> NDArray[np.float64]:
        """One frame's measurement (layout at ``_SIZE``) from its cells' OKLab ``lab`` (N, 3), ``chroma`` and
        largest sRGB channel ``peak``."""
        lit = peak >= _DARK_PEAK
        coloured = lit & (chroma >= self._min_saturation * lab[:, 0]) & (chroma > _EPS)
        neutral = lit & ~coloured
        out = np.zeros(_SIZE, dtype=np.float64)

        col = lab[coloured]
        c = chroma[coloured]
        bins = np.floor(np.degrees(np.arctan2(col[:, 2], col[:, 1]))).astype(np.intp) % _BINS
        hist = out[:_HIST].reshape(_BINS, 5)
        for column, weights in ((_N, None), (_W, c), (_A, col[:, 1]), (_B, col[:, 2]), (_Q, c * c / col[:, 0])):
            hist[:, column] = np.bincount(bins, weights=weights, minlength=_BINS)

        out[_NEUTRAL_N] = neutral.sum()
        out[_NEUTRAL_W] = chroma[neutral].sum()
        out[_NEUTRAL_L : _NEUTRAL_B + 1] = lab[neutral].sum(axis=0)
        out[_DARK] = (~lit).sum()
        out[_LIT_PEAK] = peak[lit].sum()
        out[_DARK_LEVEL] = peak[~lit].sum()
        return out / lab.shape[0]

    def _smooth(self, measured: NDArray[np.float64]) -> NDArray[np.float64]:
        """Move the state toward ``measured`` by the exponential share for the ticks since the last move."""
        if self._state is None or self._tau <= 0.0:
            self._state = measured
        else:
            alpha = 1.0 - math.exp(-self._elapsed / self._tau)
            self._state = self._state + alpha * (measured - self._state)
        self._elapsed = 0.0
        return self._state

    def _select(self, state: NDArray[np.float64], floor: float, limit: int) -> list[tuple[int, int | None]]:
        """Up to ``limit`` slots, best first, as (centre bin or ``_NEUTRAL_ROW``, the row it held or None).

        A shown hue slot is tracked first, strongest first: its slice stays, unless one
        within ``slice_width`` of it holds ``_KEEP_MARGIN`` times its score, or a stronger
        slot's slice took its place; then it moves to the best such place, or is gone if
        there is none. New slices go where they hold the highest score, best first. No two
        centres are closer than ``slice_width``, so slices never overlap. A candidate needs
        coverage ``floor`` (a shown one ``floor / _KEEP_MARGIN``) and is ranked by its
        slice's score (a shown one's times ``_KEEP_MARGIN``).
        """
        hist = state[:_HIST].reshape(_BINS, 5)
        score = hist[:, _N] + self._vividness * hist[:, _W] / _CHROMA_SCALE
        cover = _circular_sum(hist[:, _N], self._slice)
        slice_score = _circular_sum(score, self._slice)
        centred = _circular_conv(score, self._triangle)
        rank = slice_score * (1.0 + _TIE * centred / max(float(centred.max()), _EPS))
        usable = cover > _EPS
        blocked = np.zeros(_BINS, dtype=bool)
        everywhere = np.arange(_BINS)

        picked: list[tuple[float, int, int | None]] = []  # (rank score, centre, row held)
        shown = [(row, centre) for row, centre in enumerate(self._rows) if centre >= 0]
        for row, old in sorted(shown, key=lambda item: -slice_score[item[1]]):
            near = np.flatnonzero(usable & ~blocked & (_hue_gap(everywhere, old) <= self._width))
            centre = old
            if near.size:
                best = int(near[rank[near].argmax()])
                if blocked[old] or slice_score[best] > _KEEP_MARGIN * slice_score[old]:
                    centre = best
            if blocked[centre] or cover[centre] <= _EPS or cover[centre] * _KEEP_MARGIN < floor:
                continue  # gone
            picked.append((float(slice_score[centre]) * _KEEP_MARGIN, centre, row))
            blocked[(centre + self._near) % _BINS] = True

        candidates = np.where(usable & ~blocked & (cover >= floor), rank, -np.inf)
        for _ in range(limit):
            centre = int(candidates.argmax())
            if candidates[centre] == -np.inf:
                break
            picked.append((float(slice_score[centre]), centre, None))
            candidates[(centre + self._near) % _BINS] = -np.inf

        neutral = state[_NEUTRAL_N]
        held = self._rows.index(_NEUTRAL_ROW) if _NEUTRAL_ROW in self._rows else None
        neutral_margin = 1.0 if held is None else _KEEP_MARGIN
        if neutral > _EPS and neutral * neutral_margin >= floor:
            vivid = 1.0 + self._vividness * state[_NEUTRAL_W] / neutral / _CHROMA_SCALE
            picked.append((float(neutral * vivid * neutral_margin), _NEUTRAL_ROW, held))
        picked.sort(key=lambda item: -item[0])
        return [(centre, row) for _, centre, row in picked[:limit]]

    def _assign(self, chosen: list[tuple[int, int | None]]) -> list[int]:
        """The new rows: a kept slot stays in its row, a new one takes a row freed this frame or the lowest free.

        Of the rows freed this frame, a new slot takes the one whose old slot was nearest
        (by hue; the neutral slot takes the neutral slot's row first).
        """
        rows = [_EMPTY] * self._count
        for centre, row in chosen:
            if row is not None:
                rows[row] = centre
        freed = [r for r, old in enumerate(self._rows) if old != _EMPTY and rows[r] == _EMPTY]

        def distance(row: int, centre: int) -> int:
            old = self._rows[row]
            if (old == _NEUTRAL_ROW) != (centre == _NEUTRAL_ROW):
                return _BINS
            return 0 if centre == _NEUTRAL_ROW else int(_hue_gap(old, centre))

        for centre, row in chosen:
            if row is not None:
                continue
            if freed:
                new_row = min(freed, key=lambda r: (distance(r, centre), r))
                freed.remove(new_row)
            else:
                new_row = rows.index(_EMPTY)
            rows[new_row] = centre
        return rows

    @staticmethod
    def _full_brightness(lab: NDArray[np.float64]) -> NDArray[np.float32]:
        """sRGB rows of the OKLab colours ``lab`` (L > 0), each scaled so its largest channel is 1.

        Scaling an OKLab colour by k scales its linear-light sRGB by k cubed, so the light
        keeps its OKLCH hue and its ratio of chroma to lightness. Negative (out of gamut)
        channels are clipped to 0 first.
        """
        probe = lab / np.maximum(lab[:, :1], _EPS) * _PROBE_LIGHTNESS
        linear = convert(convert(probe.astype(np.float32), "oklab", "srgb"), "srgb", "linear")
        peak = np.maximum(linear.max(axis=1, keepdims=True), _EPS)
        return convert((linear / peak).astype(np.float32), "linear", "srgb")

    def _palette(self, state: NDArray[np.float64]) -> tuple[NDArray[np.float32], NDArray[np.float32], float]:
        """Pick the slots from the smoothed ``state``.

        Returns:
            (colors, shares, uncounted): ``count + 1`` rows each, and the part of the whole
            picture that is lit but counted to no slot.
        """
        lit = 1.0 - state[_DARK]
        chosen: list[tuple[int, int | None]] = []
        if lit > _LIT_EPS:
            chosen = self._select(state, self._min_coverage, self._count)
            if not chosen:  # nothing reaches min_coverage: the best one anyway
                chosen = self._select(state, 0.0, 1)
        self._rows = self._assign(chosen)

        hist = state[:_HIST].reshape(_BINS, 5)
        colors = np.zeros((self._count + 1, 3), dtype=np.float32)
        shares = np.zeros(self._count + 1, dtype=np.float64)
        used: list[int] = []
        lab_rows: list[tuple[float, float, float]] = []
        for row, centre in enumerate(self._rows):
            if centre == _EMPTY:
                continue
            if centre == _NEUTRAL_ROW:
                lab_rows.append(tuple(state[_NEUTRAL_L : _NEUTRAL_B + 1]))
                shares[row] = state[_NEUTRAL_N]
            else:
                inside = hist[(centre + self._slice) % _BINS].sum(axis=0)
                hue = math.atan2(inside[_B], inside[_A])
                saturation = inside[_Q] / max(inside[_W], _EPS)
                lab_rows.append((1.0, saturation * math.cos(hue), saturation * math.sin(hue)))
                shares[row] = inside[_N]
            used.append(row)
        if used:
            colors[used] = self._full_brightness(np.asarray(lab_rows, dtype=np.float64))

        counted = float(shares[:-1].sum())
        uncounted = max(lit - counted, 0.0)
        shares[-1] = state[_DARK]
        if self._spread and counted > _EPS:
            shares[:-1] *= lit / counted
        else:
            shares[-1] += uncounted
        shares = np.clip(shares, 0.0, None)
        return colors, (shares / max(shares.sum(), _EPS)).astype(np.float32), uncounted

    def _compute(self, frame: Frame) -> None:
        """Measure a new frame, smooth it in, and hold every output's payload."""
        srgb = self._to_srgb(frame)
        if srgb.shape[0] == 0:
            return
        lab = convert(srgb, "srgb", "oklab").astype(np.float64)
        chroma = np.hypot(lab[:, 1], lab[:, 2])
        peak = srgb.max(axis=1).astype(np.float64)
        state = self._smooth(self._measure(lab, chroma, peak))
        colors, shares, uncounted = self._palette(state)

        hist = state[:_HIST].reshape(_BINS, 5)
        lit, dark = 1.0 - state[_DARK], state[_DARK]
        coloured, chroma_total = float(hist[:, _N].sum()), float(hist[:, _W].sum())
        hues = hist[:, _W] * (coloured / chroma_total) if chroma_total > _EPS else np.zeros(_BINS)

        bright = peak >= _DARK_PEAK
        pool = bright if bright.any() else np.ones_like(bright)  # every cell dark: the most colourful of them
        accent = srgb[int(np.where(pool, chroma, -1.0).argmax())][None, :]

        def one(value: float) -> MatrixPayload:
            """A 1 x 1 matrix of ``value`` clipped to 0..1."""
            return MatrixPayload(np.array([[min(max(value, 0.0), 1.0)]], dtype=np.float32))

        self._held = {
            "colors": RgbColorPayload(colors),
            "shares": MatrixPayload(shares.reshape(-1, 1)),
            "brightness": one(state[_LIT_PEAK] / lit if lit > _LIT_EPS else 0.0),
            "accent": RgbColorPayload(accent.astype(np.float32)),
            "dark": one(dark),
            "dark_depth": one(state[_DARK_LEVEL] / dark if dark > _LIT_EPS else 0.0),
            "neutral": one(state[_NEUTRAL_N]),
            "uncounted": one(uncounted),
            "saturation": one(hist[:, _Q].sum() / chroma_total if chroma_total > _EPS else 0.0),
            "hues": MatrixPayload(np.clip(hues, 0.0, 1.0).astype(np.float32).reshape(-1, 1)),
        }

    async def pull(self, tick: TickContext) -> None:
        """On a new frame, update the palette; then write every output.

        Writes ``colors`` (RgbColorPayload, count + 1 rows), ``shares`` (MatrixPayload,
        count + 1 x 1, summing to 1), ``accent`` (RgbColorPayload, 1 x 3), ``hues``
        (MatrixPayload, 360 x 1) and the 1 x 1 matrices ``brightness``, ``dark``,
        ``dark_depth``, ``neutral``, ``uncounted`` and ``saturation`` (each 0..1) on
        every pull once a frame has been seen; nothing before. ``tick.dt`` adds up between frames and sets how far the next
        frame moves the smoothed state.

        Raises:
            ValueError: If the input is a plain matrix that is not N x 3.
        """
        self._elapsed += float(tick.dt)
        frame = self.inputs.input.read()
        if frame is not None and frame.timestamp != self._last_stamp:
            self._last_stamp = frame.timestamp
            self._compute(frame)
        if self._held is None:
            return
        for name, payload in self._held.items():
            getattr(self.outputs, name).write(
                Frame(
                    topic=self._topic,
                    timestamp=tick.wall_time,
                    payload=type(payload)(np.array(payload.data, copy=True)),
                    metadata=self._metadata,
                )
            )
