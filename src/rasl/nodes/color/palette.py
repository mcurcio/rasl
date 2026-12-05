"""Palette transform node: a picture's main hues, found by clustering cell hues in OKLab."""

from __future__ import annotations

import math

import numpy as np
from numpy.typing import NDArray
from pydantic import Field

from rasl.color import ColorPayload, RgbColorPayload, convert
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame, MatrixPayload

_CHROMA_SCALE = 0.2
"""OKLCH chroma that doubles a slot's score at vividness 1 (about a vivid sRGB colour)."""

_DISTINCT_DEGREES = 20.0
"""OKLCH hue angle under which two hues count as one colour.

Neighbouring named hues sit further apart than this (red 29 and orange 53 degrees,
yellow 110 and green 142, blue 264 and violet 294), while the tints of one sRGB hue
drift less (pure blue to a pale tint of it: 264 to 285; red: 29 to 18), so the shades
of a colour count as one and red and orange as two.
"""

_DISTINCT_COS = math.cos(math.radians(_DISTINCT_DEGREES))
"""Cosine of ``_DISTINCT_DEGREES``: two unit hue directions closer than it are one colour."""

_DARK_LIGHTNESS = 0.15
"""OKLab lightness under which a cell is dark: it is not grouped, nor the accent (unless all are)."""

_MOVE_UP_MARGIN = 1.1
"""A slot moves above the one ranked before it only when its score beats that one by this factor."""

_COHERENT = 0.5
"""How much a slot's hues must agree to keep their full chroma.

The agreement is the length of the mean of the cells' unit hue directions: 1 when every
cell has the same hue, 0 when the hues cancel out. Below this the slot's chroma fades
in a straight line to grey at 0, so a slot of opposite hues (possible only when the
picture has more hues than slots) is grey rather than a vivid colour neither has.
"""

_EPS = 1e-9


@node("PaletteNode", "Palette")
class PaletteNode(BaseNode):
    """Finds the picture's ``count`` main hues, ranked by how much of it they cover.

    Meant for a TV picture sent as a few hundred cells (HyperHDR's 16x9 grid, say): a
    plain average of such a picture is a washed-out grey, while this node keeps its
    distinct strong colours, the dominant one and the ones beside it.

    Which cells are grouped: only coloured ones. A cell whose OKLCH chroma
    (colourfulness) is under ``min_chroma`` (grey, white, a faint tint) or whose OKLab
    lightness is under 0.15 (black and near-black, whose hue is mostly noise) takes no
    part. ``shares`` are fractions of the cells that do take part, so a picture of black
    bars, grey and two colours gives those two colours, with shares summing to 1.

    How they are grouped: by hue alone. Each new frame, the coloured cells are grouped
    into ``count`` slots by k-means on their hue (``iterations`` steps), ignoring
    lightness and chroma, so a dark blue and a light blue share a slot. A cell's hue is
    the unit direction of its OKLab (a, b), and the distance between two hues is the
    squared chord between those directions, ``2 - 2 cos(angle)``: it grows with the hue
    angle, does not wrap at 0/360 degrees as a plain angle would, and its mean (the one
    k-means needs) is the direction of the summed unit vectors (spherical k-means), so
    every step lowers the total distance.

    A slot's colour is its cells' mean lightness and that mean hue, with its cells'
    average chroma, so a group of reds stays as red as its cells rather than turning
    duller as a plain average of them would. When the cells' hues disagree (red with
    cyan in one slot, when the picture has more hues than ``count``) the chroma fades
    toward grey: a slot keeps its full chroma while the mean of its cells' unit hue
    directions is at least half a unit long, and is grey when the hues cancel out.

    Slots are ranked by ``share x (1 + vividness x chroma / 0.2)``: ``share`` is the
    fraction of the coloured cells in the slot, and a colourful slot is raised above a
    duller one that covers a little more. ``vividness 0`` ranks by share alone. A slot
    moves up only when its score beats the slot above it by more than 10%, so two
    near-equal slots do not swap places from frame to frame.

    The grouping starts from the last frame's slots, so the palette follows a changing
    picture smoothly and a slot keeps its colour while the picture holds still; with few
    ``iterations`` it settles over several frames. The steps stop early once no cell
    changes slot, since more would change nothing. The first frame seeds the slots
    without randomness: the most colourful cell first, then each next slot at the cell
    whose hue is farthest from every slot so far. A slot left with no cells is seeded
    again on the next frame at the cell farthest in hue from the others.

    Hues less than 20 degrees apart count as one colour: a slot is seeded only at a cell
    at least that far from every slot, and after the steps two slots closer than that
    merge (the smaller one's cells join the rest, one more step), so one hue spread over
    a few degrees does not take two slots, and at most 17 slots ever hold cells. A
    picture with fewer distinct hues than ``count`` (``count`` goes up to 64) fills the
    rest with share 0, repeating the last real colour, so ``colors`` always has
    ``count`` rows.

    A picture with no coloured cell (all grey, white or black) gives one slot of the
    cells' mean OKLab colour with share 1, then share 0 slots repeating it. The slots
    found before are kept through such a frame, so the palette picks up where it left
    off when colour returns.

    ``accent`` is the single most colourful cell (highest OKLCH chroma) that is not
    dark (OKLab lightness 0.15 or more); when every cell is that dark, the most
    colourful of them all. It is that cell's colour as it came in.

    The input is a color payload of any model, or a plain matrix of N x 3 rows taken
    as sRGB (values outside 0..1 are clipped, NaN read as 0). A new frame is one whose
    timestamp differs from the last one seen; a re-read of the same frame writes the
    held result again. Nothing is written before the first frame; from then on all
    three outputs are written on every pull. A slot's colour is clipped into sRGB,
    so a very vivid mix can shift a little in hue at the edge of the gamut.

    A config reload keeps the palette and its order and takes new ``vividness``,
    ``iterations`` and ``min_chroma`` at once. ``count`` sets the output sizes, which
    are fixed when the graph is built: a reload that changes it is refused whole (the
    node keeps all its old settings and logs the error); restart the node to change it.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 432; }
            node Reshape cells { components 3; connect capture; }
            node Palette screen {
                count 4;
                vividness 1.5;
                iterations 4;
                min_chroma 0.04;
                connect cells;
            }
            node ConsoleSink main_colors { fps 1; connect screen.colors; }
            node ConsoleSink sparkle { fps 1; connect screen.accent; }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of a Palette node."""

        count: int = Field(4, ge=1, le=64, description="How many colours the palette holds")
        vividness: float = Field(
            1.0,
            ge=0.0,
            le=4.0,
            description="How much a slot's chroma raises its rank; 0 ranks by share of the picture alone",
        )
        iterations: int = Field(4, ge=1, le=20, description="k-means steps run on each new frame")
        min_chroma: float = Field(
            0.04,
            ge=0.0,
            le=0.2,
            description="OKLCH chroma under which a cell counts as grey and is left out of the palette",
        )

    inputs = PortGroup.inputs(input=InputPortSpec((MatrixPayload, ColorPayload)))
    outputs = PortGroup.outputs(
        colors=OutputPortSpec(RgbColorPayload),
        shares=OutputPortSpec(MatrixPayload, components=1),
        accent=OutputPortSpec(RgbColorPayload, count=1),
    )

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._count = int(config.count)
        # The output sizes are fixed by config (rasl-00l)
        self.outputs = PortGroup.outputs(
            colors=OutputPortSpec(RgbColorPayload, count=self._count),
            shares=OutputPortSpec(MatrixPayload, components=1, count=self._count),
            accent=OutputPortSpec(RgbColorPayload, count=1),
        )
        self._apply_settings(config)
        self._topic = f"palette.{self.id}"

        self._last_stamp: float | None = None
        self._centres = np.zeros((self._count, 3), dtype=np.float64)  # OKLab colour, by slot
        self._dirs = np.zeros((self._count, 2), dtype=np.float64)  # unit hue direction (a, b), by slot
        self._live = np.zeros(self._count, dtype=bool)  # slots that had cells last frame
        self._order: NDArray[np.intp] | None = None  # slot indices, highest rank first
        self._held: tuple[NDArray[np.float32], NDArray[np.float32], NDArray[np.float32]] | None = None

    def _apply_settings(self, config: Config) -> None:
        self._vividness = float(config.vividness)
        self._iterations = int(config.iterations)
        self._min_chroma = float(config.min_chroma)

    def update_config(self, config: Config) -> None:
        """Take new settings while running, keeping the palette and its order.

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

    def _seed(self, hue: NDArray[np.float64], lab: NDArray[np.float64], chroma: NDArray[np.float64]) -> None:
        """Fill the slots without cells: farthest-hue seeding, from the most colourful cell.

        ``hue`` is the coloured cells' unit (a, b) directions, (N, 2); ``lab`` and
        ``chroma`` are theirs too. Slots that had cells keep their centres. With no live
        slot (the first frame) the first dead slot takes the most colourful cell. Each
        other dead slot takes the cell whose hue is farthest from every live slot, and
        stays dead when that cell is within ``_DISTINCT_DEGREES`` of one.
        """
        for slot in np.flatnonzero(~self._live):
            if self._live.any():
                closeness = (hue @ self._dirs[self._live].T).max(axis=1)  # cosine to the nearest slot
                index = int(closeness.argmin())
                if closeness[index] > _DISTINCT_COS:
                    break
            else:
                index = int(chroma.argmax())
            self._centres[slot] = lab[index]
            self._dirs[slot] = hue[index]
            self._live[slot] = True

    def _step(
        self, hue: NDArray[np.float64], lab: NDArray[np.float64], chroma: NDArray[np.float64]
    ) -> tuple[NDArray[np.intp], NDArray[np.float64]]:
        """Give each coloured cell to its nearest live slot by hue, then move those slots.

        Returns the slot each cell went to (an index into the live slots) and how many
        cells each live slot holds. A slot's new hue is the direction of its cells'
        summed unit hues; its colour is their mean L, that hue and their mean chroma,
        faded toward grey when their hues disagree (``_COHERENT``). A slot with no cells
        keeps its centre.
        """
        live = np.flatnonzero(self._live)
        nearest = (hue @ self._dirs[live].T).argmax(axis=1)  # nearest hue: the largest cosine
        members = np.zeros((hue.shape[0], live.size), dtype=np.float64)
        members[np.arange(hue.shape[0]), nearest] = 1.0
        n = members.sum(axis=0)
        has = n > 0
        safe = np.where(has, n, 1.0)
        sum_u = members.T @ hue
        norm = np.hypot(sum_u[:, 0], sum_u[:, 1])
        turned = has & (norm > _EPS)  # a slot whose hues cancel exactly keeps its direction
        self._dirs[live[turned]] = sum_u[turned] / norm[turned, None]
        fade = np.minimum(1.0, (norm / safe) / _COHERENT)  # norm / n: 1 for one hue, 0 when they cancel
        slot_chroma = fade * (members.T @ chroma) / safe
        mean_l = (members.T @ lab[:, 0]) / safe
        updated = np.column_stack([mean_l, self._dirs[live] * slot_chroma[:, None]])
        self._centres[live[has]] = updated[has]
        return nearest, n

    def _cluster(
        self, hue: NDArray[np.float64], lab: NDArray[np.float64], chroma: NDArray[np.float64]
    ) -> NDArray[np.float64]:
        """Run the k-means steps from the current slots, merge same-hue slots; returns each slot's cell count.

        Only live slots take part. Stops early once no cell changes slot. Then, while two
        live slots are closer in hue than ``_DISTINCT_DEGREES``, the one with fewer cells
        is dropped and one more step gives its cells to the rest. A slot left without
        cells keeps its centre and is marked dead.
        """
        counts = np.zeros(self._count, dtype=np.float64)
        assigned: NDArray[np.intp] | None = None
        for _ in range(self._iterations):
            nearest, n = self._step(hue, lab, chroma)
            counts[:] = 0.0
            counts[self._live] = n
            if assigned is not None and np.array_equal(nearest, assigned):
                break  # the same cells again give the same centres
            assigned = nearest
        self._live = counts > 0
        while self._live.sum() > 1:
            live = np.flatnonzero(self._live)
            cos = self._dirs[live] @ self._dirs[live].T
            np.fill_diagonal(cos, -np.inf)
            i, j = np.unravel_index(int(cos.argmax()), cos.shape)
            if cos[i, j] <= _DISTINCT_COS:
                break
            drop = max(live[i], live[j], key=lambda slot: (-counts[slot], slot))  # fewer cells; then the later slot
            self._live[drop] = False
            _, n = self._step(hue, lab, chroma)
            counts[:] = 0.0
            counts[self._live] = n
            self._live = counts > 0
        return counts

    def _rank(self, scores: NDArray[np.float64]) -> NDArray[np.intp]:
        """Slot indices, highest score first, keeping the last order unless beaten by 10%.

        The first frame sorts by score. Later frames start from the last order and let a
        slot move up past the one above it only when its score is more than
        ``_MOVE_UP_MARGIN`` times that one's.
        """
        if self._order is None:
            return np.argsort(-scores, kind="stable")
        order = list(self._order)
        moved = True
        while moved:
            moved = False
            for i in range(len(order) - 1):
                if scores[order[i + 1]] > scores[order[i]] * _MOVE_UP_MARGIN:
                    order[i], order[i + 1] = order[i + 1], order[i]
                    moved = True
        return np.asarray(order, dtype=np.intp)

    def _compute(self, frame: Frame) -> None:
        """Find the palette and the accent of a new frame and hold them."""
        srgb = self._to_srgb(frame)
        if srgb.shape[0] == 0:
            return
        lab = convert(srgb, "srgb", "oklab").astype(np.float64)
        chroma = np.hypot(lab[:, 1], lab[:, 2])
        bright = lab[:, 0] >= _DARK_LIGHTNESS

        coloured = bright & (chroma >= self._min_chroma) & (chroma > _EPS)
        if coloured.any():
            colors, shares = self._palette(lab[coloured], chroma[coloured])
        else:  # nothing to group: one slot of the cells' mean colour; the slots are kept for later
            mean = convert(lab.mean(axis=0, keepdims=True).astype(np.float32), "oklab", "srgb")
            colors = np.repeat(mean, self._count, axis=0)
            shares = np.zeros(self._count, dtype=np.float64)
            shares[0] = 1.0

        pool = bright if bright.any() else np.ones_like(bright)  # every cell dark: the most colourful of them
        accent = srgb[int(np.where(pool, chroma, -1.0).argmax())][None, :]

        self._held = (
            colors.astype(np.float32),
            shares.astype(np.float32).reshape(-1, 1),
            accent.astype(np.float32),
        )

    def _palette(
        self, lab: NDArray[np.float64], chroma: NDArray[np.float64]
    ) -> tuple[NDArray[np.float32], NDArray[np.float64]]:
        """Group the coloured cells' OKLab ``lab`` (N, 3) by hue; returns sRGB colours and shares, ranked.

        Both have ``count`` rows, highest rank first; empty slots rank last with share 0
        and repeat the last real colour.
        """
        hue = lab[:, 1:] / chroma[:, None]
        self._seed(hue, lab, chroma)
        counts = self._cluster(hue, lab, chroma)

        shares = counts / counts.sum()
        slot_chroma = np.hypot(self._centres[:, 1], self._centres[:, 2])
        scores = shares * (1.0 + self._vividness * slot_chroma / _CHROMA_SCALE)
        self._order = self._rank(scores)

        ranked = self._order
        colors = convert(self._centres[ranked].astype(np.float32), "oklab", "srgb")
        ranked_shares = shares[ranked]
        real = np.flatnonzero(ranked_shares > 0)
        colors[real[-1] + 1 :] = colors[real[-1]]  # empty slots rank last; they repeat the last real colour
        return colors, ranked_shares

    async def pull(self, tick: TickContext) -> None:
        """On a new frame, recompute the palette; then write ``colors``, ``shares``, ``accent``.

        Writes ``colors`` (RgbColorPayload, count x 3, highest rank first), ``shares``
        (MatrixPayload, count x 1, summing to 1) and ``accent`` (RgbColorPayload, 1 x 3) on
        every pull once a frame has been seen; nothing before.

        Raises:
            ValueError: If the input is a plain matrix that is not N x 3.
        """
        frame = self.inputs.input.read()
        if frame is not None and frame.timestamp != self._last_stamp:
            self._last_stamp = frame.timestamp
            self._compute(frame)
        if self._held is None:
            return
        colors, shares, accent = self._held
        for port, payload in (
            (self.outputs.colors, RgbColorPayload(colors.copy())),
            (self.outputs.shares, MatrixPayload(shares.copy())),
            (self.outputs.accent, RgbColorPayload(accent.copy())),
        ):
            port.write(
                Frame(topic=self._topic, timestamp=tick.wall_time, payload=payload, metadata=self._metadata)
            )
