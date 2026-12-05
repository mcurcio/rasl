"""Palette transform node: a picture's main hues, found as peaks of its colour around the hue wheel."""

from __future__ import annotations

import math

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

_DARK_LIGHTNESS = 0.15
"""OKLab lightness under which a cell is dark: it lights nothing, nor is it the accent (unless all are)."""

_BINS = 360
"""Hue histogram bins: one per degree of OKLCH hue."""

_HALF_WINDOW = 9
"""A peak's window: the bins within this many degrees of its centre (19 degrees in all).

A hue slot's colour and its coverage test come from the cells in its window only.
"""

_SEPARATION = 20
"""Fewest degrees between two peaks' centres; with ``_HALF_WINDOW`` 9 their windows never overlap.

Neighbouring named hues sit further apart than this (red 29 and orange 53 degrees,
yellow 110 and green 142, blue 264 and violet 294), while the tints of one sRGB hue
drift about this much (pure blue to a pale tint of it: 264 to 285; red: 29 to 18).
"""

_KEEP_MARGIN = 1.2
"""Edge a slot already shown has over a newcomer.

Its score counts this many times over, and it stays while it covers ``min_coverage /
_KEEP_MARGIN`` of the picture, so a slot at the last place or at the coverage limit
does not come and go from frame to frame.
"""

_PROBE_LIGHTNESS = 0.1
"""OKLab lightness at which a slot's colour is first rendered, before it is raised to full brightness.

Low enough that the chromaticity of any cell at least ``_DARK_LIGHTNESS`` bright stays
under 1 in linear sRGB there (an OKLab scale of 0.1 / 0.15 is 0.3 in linear light), so
the clip in ``convert`` removes only negative (out of gamut) channels.
"""

_EPS = 1e-9
_LIT_EPS = 1e-6
"""Smoothed lit part under which the picture counts as all dark (an exponential filter never reaches 0)."""

# The measurement of a frame, and the smoothed state: one vector, every total a fraction of all cells.
_N, _W, _A, _B, _Q = range(5)  # per hue bin: cells, chroma, OKLab a, OKLab b, chroma x chroma / L
_HIST = _BINS * 5
_NEUTRAL_N, _NEUTRAL_W, _NEUTRAL_L, _NEUTRAL_A, _NEUTRAL_B = range(_HIST, _HIST + 5)  # cells, chroma, L, a, b
_DARK = _HIST + 5  # dark cells
_LIGHTNESS = _HIST + 6  # OKLab L of all cells
_SIZE = _HIST + 7

_OFFSETS = np.arange(-_HALF_WINDOW, _HALF_WINDOW + 1)
_FLAT = np.ones(_OFFSETS.size)
_TRIANGLE = (_HALF_WINDOW + 1 - np.abs(_OFFSETS)).astype(np.float64)
_SUPPRESS = np.arange(1 - _SEPARATION, _SEPARATION)


def _circular_conv(values: NDArray[np.float64], kernel: NDArray[np.float64]) -> NDArray[np.float64]:
    """``values`` (one per hue bin) convolved with a symmetric odd-length ``kernel``, wrapping at 360."""
    half = kernel.size // 2
    padded = np.concatenate([values[-half:], values, values[:half]])
    return np.convolve(padded, kernel, mode="valid")


def _hue_gap(a: NDArray[np.intp] | int, b: NDArray[np.intp] | int) -> NDArray[np.intp]:
    """Degrees between hue bins ``a`` and ``b`` the short way round the wheel, 0..180."""
    d = np.abs(np.asarray(a) - np.asarray(b)) % _BINS
    return np.minimum(d, _BINS - d)


@node("PaletteNode", "Palette")
class PaletteNode(BaseNode):
    """Finds the picture's ``count`` main hues and how much of it each one lights.

    Meant for a TV picture sent as a few hundred cells (HyperHDR's 16x9 grid, say): a
    plain average of such a picture is a washed-out grey, while this node keeps its
    vivid dominant colours and the ones beside them.

    Every cell is one of three kinds. Dark: OKLab lightness under 0.15 (black and
    near-black); it lights nothing. Neutral: lit, with OKLCH chroma (colourfulness)
    under ``min_chroma`` (grey, white, snow, a faint tint). Coloured: the rest.

    Smoothing. Each new frame is measured (a 360-bin histogram of the coloured cells'
    OKLCH hue, one bin per degree; the neutral cells' totals; the dark part; the mean
    lightness), and the measurement moves a held state by an exponential filter with
    time constant ``smoothing``: after one ``smoothing`` a change is 63% taken up, after
    three 95%. The filter follows the ticks' ``dt``, not the frame rate. So a cell that
    changes for one frame barely shows, and shares do not jitter. The first frame is
    taken as it is. Everything below is read from the smoothed state.

    Which hues make the cut. Each hue bin scores ``cells x (1 + vividness x mean
    chroma / 0.2)``: how much colour sits at that hue, weighted by its colourfulness.
    The scores summed under a triangle 19 degrees wide make a smooth curve around the
    wheel; its local maxima are the peaks' centres, taken greedily, best first, each at
    least 20 degrees from the ones before (so two hues 13 degrees apart give one peak,
    and the slope of one hue's hill never counts as a second). A peak's window
    is the 19 degrees around its centre (two windows never overlap), and a peak counts
    only when its window covers at least ``min_coverage`` of the whole picture. The
    neutral cells form one more candidate, scored the same way. The best ``count``
    candidates by score (summed over a peak's window) become the slots. A slot already
    shown has an edge of 1.2 (its score counts 1.2 times, and it stays while it covers
    ``min_coverage / 1.2``), so a near tie or a hue at the limit does not flash in and
    out. When no candidate reaches ``min_coverage`` but part of the picture is lit, the
    best one is taken anyway, so a lit picture never shows as all off.

    A slot's colour. A hue slot's hue is the chroma-weighted mean hue of the cells in
    its window, and its saturation (chroma over lightness) their chroma-weighted mean:
    always a hue the picture holds, and as vivid as its cells. The neutral slot's colour
    is the neutral cells' mean colour, so snow comes out white or pale blue. Every slot
    colour is then raised to full brightness: the same light scaled until its largest
    sRGB channel is 1, which keeps its OKLCH hue and its ratio of chroma to lightness
    (channels out of the sRGB gamut are clipped to 0 first). So a dark scene still gives
    clean, vivid colours; how bright the picture is comes out on ``brightness``.

    Shares are fractions of all cells, and the lit and dark parts stay honest: the dark
    part is the off row's share, and every lit cell counts to a slot. A coloured cell
    counts to the hue slot whose centre is nearest its own hue (so the cells of a hue
    that missed the cut swell a neighbour's share rather than going dark, without
    pulling its colour toward them); with no hue slot, to the neutral slot. A neutral
    cell counts to the neutral slot, or, when that missed the cut, the neutral cells are
    spread over the slots in proportion to their shares. So a picture that is 90% black
    and 10% one hue gives that hue share 0.1 and the off row 0.9.

    ``colors`` and ``shares`` have a fixed size of ``count + 1`` rows: the hue slots
    first, in a stable order around the hue wheel; then the neutral slot when it made the
    cut; then unused rows (black, share 0); and last the off row (black, the dark share).
    ``shares`` sum to 1, so ``Bands`` lays them out as they are. The order does not follow
    rank, so a change of rank never moves colours along the string: a slot keeps its row
    while it lasts (it follows its hue as it moves, to the new peak within 9 degrees),
    and a new hue slot goes in where its hue falls around the wheel among the others,
    counted from the first slot's hue (with none, from 0 degrees up). A hue slot that
    goes or comes moves the rows after it by one.

    ``brightness`` (1 x 1, 0..1) is the mean OKLab lightness of all cells (dark ones
    count, black as 0), smoothed the same way. OKLab lightness is perceptual and close to
    the sRGB-encoded level of a grey (mid grey 0.5 reads 0.6), so multiplying the
    full-brightness, sRGB-encoded colours by it gives lights about as bright as the
    picture looks; relative luminance would read mid grey as 0.21.

    ``accent`` is the single most colourful cell (highest OKLCH chroma) that is not
    dark; when every cell is dark, the most colourful of them all. It is that cell's
    colour as it came in, from the newest frame, not smoothed.

    The input is a color payload of any model, or a plain matrix of N x 3 rows taken
    as sRGB (values outside 0..1 are clipped, NaN read as 0). A new frame is one whose
    timestamp differs from the last one seen; a re-read of the same frame writes the
    held result again. Nothing is written before the first frame; from then on all four
    outputs are written on every pull.

    A config reload keeps the smoothed state and the slots and takes new
    ``vividness``, ``min_chroma``, ``min_coverage`` and ``smoothing`` at once.
    ``count`` sets the output sizes, which are fixed when the graph is built: a reload
    that changes it is refused whole (the node keeps all its old settings and logs the
    error); restart the node to change it.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 432; }
            node Reshape cells { components 3; connect capture; }
            node Palette screen {
                count 4;
                vividness 1.5;
                min_chroma 0.04;
                min_coverage 0.03;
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
        min_chroma: float = Field(
            0.04,
            ge=0.0,
            le=0.2,
            description="OKLCH chroma under which a lit cell counts as neutral (grey, white) rather than coloured",
        )
        min_coverage: float = Field(
            0.03,
            ge=0.0,
            le=1.0,
            description="Least part of the whole picture a hue, or the neutral cells, must cover to take a slot",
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
        )
        self._apply_settings(config)
        self._topic = f"palette.{self.id}"

        self._last_stamp: float | None = None
        self._elapsed = 0.0  # seconds of ticks since the state last moved
        self._state: NDArray[np.float64] | None = None  # the smoothed measurement (layout at _SIZE)
        self._ring: list[int] = []  # the hue slots' centre bins, in their output order
        self._neutral = False  # whether the neutral slot is shown
        self._held: tuple[NDArray[np.float32], ...] | None = None

    def _apply_settings(self, config: Config) -> None:
        self._vividness = float(config.vividness)
        self._min_chroma = float(config.min_chroma)
        self._min_coverage = float(config.min_coverage)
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

    def _measure(self, lab: NDArray[np.float64], chroma: NDArray[np.float64]) -> NDArray[np.float64]:
        """One frame's measurement (layout at ``_SIZE``) from its cells' OKLab ``lab`` (N, 3) and ``chroma``."""
        lit = lab[:, 0] >= _DARK_LIGHTNESS
        coloured = lit & (chroma >= self._min_chroma) & (chroma > _EPS)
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
        out[_LIGHTNESS] = lab[:, 0].sum()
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

    def _pick(self, state: NDArray[np.float64], floor: float, limit: int) -> tuple[list[int], bool]:
        """Up to ``limit`` slots, best first: hue peak centres (bins), and whether the neutral slot is one.

        A hue candidate is a local maximum of the triangle-summed scores, at least
        ``_SEPARATION`` from a better one, so the slope of one hue's hill never becomes a
        second peak. A candidate needs coverage ``floor`` (a shown one ``floor /
        _KEEP_MARGIN``) and is ranked by its window's score (a shown one's times
        ``_KEEP_MARGIN``).
        """
        hist = state[:_HIST].reshape(_BINS, 5)
        score = hist[:, _N] + self._vividness * hist[:, _W] / _CHROMA_SCALE
        cover = _circular_conv(hist[:, _N], _FLAT)
        window_score = _circular_conv(score, _FLAT)

        margin = np.ones(_BINS)
        for centre in self._ring:
            margin[(centre + _OFFSETS) % _BINS] = _KEEP_MARGIN
        peaky = _circular_conv(score, _TRIANGLE)
        summit = (peaky > np.roll(peaky, 1)) & (peaky >= np.roll(peaky, -1))  # local maxima only
        candidates = np.where(summit & (cover * margin >= floor) & (cover > _EPS), peaky * margin, -np.inf)

        picked: list[tuple[float, int]] = []  # (score, centre bin; -1 for the neutral slot)
        while len(picked) < limit:
            centre = int(candidates.argmax())
            if candidates[centre] == -np.inf:
                break
            picked.append((float(window_score[centre] * margin[centre]), centre))
            candidates[(centre + _SUPPRESS) % _BINS] = -np.inf

        neutral = state[_NEUTRAL_N]
        neutral_margin = _KEEP_MARGIN if self._neutral else 1.0
        if neutral > _EPS and neutral * neutral_margin >= floor:
            vivid = 1.0 + self._vividness * state[_NEUTRAL_W] / neutral / _CHROMA_SCALE
            picked.append((neutral * vivid * neutral_margin, -1))
        picked.sort(key=lambda item: -item[0])
        chosen = [centre for _, centre in picked[:limit]]
        return [c for c in chosen if c >= 0], -1 in chosen

    def _reorder(self, centres: list[int]) -> list[int]:
        """The new hue slots in output order: shown slots keep their order, new ones go in by hue.

        A shown slot follows the new centre within ``_HALF_WINDOW`` of it (the nearest,
        each centre once); a slot with none is gone. A new centre goes in where its hue
        falls around the wheel, counted from the first slot's hue (with no slot left,
        from 0 degrees).
        """
        free = set(centres)
        ring: list[int] = []
        for old in self._ring:
            near = [c for c in free if _hue_gap(c, old) <= _HALF_WINDOW]
            if near:
                follow = min(near, key=lambda c: (int(_hue_gap(c, old)), c))
                free.discard(follow)
                ring.append(follow)
        for centre in sorted(free):
            start = ring[0] if ring else 0
            offsets = [(c - start) % _BINS for c in ring]
            ring.insert(int(np.searchsorted(offsets, (centre - start) % _BINS)), centre)
        return ring

    def _shares(self, state: NDArray[np.float64]) -> NDArray[np.float64]:
        """Each slot's share of all cells: the hue slots in ring order, then the neutral slot if shown."""
        cells = state[:_HIST].reshape(_BINS, 5)[:, _N]
        shares = np.zeros(len(self._ring) + int(self._neutral), dtype=np.float64)
        if self._ring:  # every coloured bin to the nearest hue slot
            gaps = _hue_gap(np.arange(_BINS)[:, None], np.asarray(self._ring)[None, :])
            np.add.at(shares, gaps.argmin(axis=1), cells)
        else:
            shares[-1] = cells.sum()
        if self._neutral:
            shares[-1] += state[_NEUTRAL_N]
        elif shares.sum() > _EPS:  # the neutral cells, spread over the slots
            shares *= 1.0 + state[_NEUTRAL_N] / shares.sum()
        return shares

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

    def _palette(self, state: NDArray[np.float64]) -> tuple[NDArray[np.float32], NDArray[np.float32]]:
        """Pick the slots from the smoothed ``state``; returns (colors, shares), ``count + 1`` rows each."""
        centres: list[int] = []
        neutral = False
        if 1.0 - state[_DARK] > _LIT_EPS:
            centres, neutral = self._pick(state, self._min_coverage, self._count)
            if not centres and not neutral:  # nothing reaches min_coverage: the best one anyway
                centres, neutral = self._pick(state, 0.0, 1)
        self._ring = self._reorder(centres)
        self._neutral = neutral

        hist = state[:_HIST].reshape(_BINS, 5)
        rows = []
        for centre in self._ring:
            window = hist[(centre + _OFFSETS) % _BINS].sum(axis=0)
            hue = math.atan2(window[_B], window[_A])
            saturation = window[_Q] / max(window[_W], _EPS)
            rows.append((1.0, saturation * math.cos(hue), saturation * math.sin(hue)))
        if self._neutral:
            rows.append(tuple(state[_NEUTRAL_L : _NEUTRAL_B + 1]))

        colors = np.zeros((self._count + 1, 3), dtype=np.float32)
        shares = np.zeros(self._count + 1, dtype=np.float64)
        if rows:
            colors[: len(rows)] = self._full_brightness(np.asarray(rows, dtype=np.float64))
            shares[: len(rows)] = self._shares(state)
        shares[-1] = state[_DARK]
        shares = np.clip(shares, 0.0, None)
        return colors, (shares / max(shares.sum(), _EPS)).astype(np.float32)

    def _compute(self, frame: Frame) -> None:
        """Measure a new frame, smooth it in, and hold the four outputs."""
        srgb = self._to_srgb(frame)
        if srgb.shape[0] == 0:
            return
        lab = convert(srgb, "srgb", "oklab").astype(np.float64)
        chroma = np.hypot(lab[:, 1], lab[:, 2])
        state = self._smooth(self._measure(lab, chroma))
        colors, shares = self._palette(state)

        bright = lab[:, 0] >= _DARK_LIGHTNESS
        pool = bright if bright.any() else np.ones_like(bright)  # every cell dark: the most colourful of them
        accent = srgb[int(np.where(pool, chroma, -1.0).argmax())][None, :]

        self._held = (
            colors,
            shares.reshape(-1, 1),
            np.array([[state[_LIGHTNESS]]], dtype=np.float32),
            accent.astype(np.float32),
        )

    async def pull(self, tick: TickContext) -> None:
        """On a new frame, update the palette; then write ``colors``, ``shares``, ``brightness``, ``accent``.

        Writes ``colors`` (RgbColorPayload, count + 1 rows), ``shares`` (MatrixPayload,
        count + 1 x 1, summing to 1), ``brightness`` (MatrixPayload, 1 x 1, 0..1) and
        ``accent`` (RgbColorPayload, 1 x 3) on every pull once a frame has been seen;
        nothing before. ``tick.dt`` adds up between frames and sets how far the next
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
        colors, shares, brightness, accent = self._held
        for port, payload in (
            (self.outputs.colors, RgbColorPayload(colors.copy())),
            (self.outputs.shares, MatrixPayload(shares.copy())),
            (self.outputs.brightness, MatrixPayload(brightness.copy())),
            (self.outputs.accent, RgbColorPayload(accent.copy())),
        ):
            port.write(
                Frame(topic=self._topic, timestamp=tick.wall_time, payload=payload, metadata=self._metadata)
            )
