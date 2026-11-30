"""Palette transform node: a picture's main colours, found by clustering in OKLab."""

from __future__ import annotations

import numpy as np
from numpy.typing import NDArray
from pydantic import Field

from rasl.color import ColorPayload, RgbColorPayload, convert
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame, MatrixPayload

_CHROMA_SCALE = 0.2
"""OKLCH chroma that doubles a slot's score at vividness 1 (about a vivid sRGB colour)."""

_DISTINCT = 0.03
"""OKLab distance under which two colours count as one when seeding a slot."""

_ACCENT_MIN_LIGHTNESS = 0.15
"""OKLab lightness under which a cell is too dark to be the accent (unless all are)."""

_MOVE_UP_MARGIN = 1.1
"""A slot moves above the one ranked before it only when its score beats that one by this factor."""

_COHERENT = 0.5
"""How much a slot's hues must agree to keep their full chroma.

The agreement is the length of the cells' summed (a, b) over the sum of their chromas:
1 when every cell has the same hue, 0 when the hues cancel out. Below this the slot's
chroma fades in a straight line to grey at 0, so a slot of opposite hues is grey and
does not take a vivid colour from a small leftover of the sum.
"""

_EPS = 1e-9


@node("PaletteNode", "Palette")
class PaletteNode(BaseNode):
    """Finds the picture's ``count`` main colours, ranked by how much of it they cover.

    Meant for a TV picture sent as a few hundred cells (HyperHDR's 16x9 grid, say): a
    plain average of such a picture is a washed-out grey, while this node keeps its
    strong colours. Each new frame, the cells are grouped by colour (k-means in OKLab,
    ``iterations`` steps) into ``count`` slots. A slot's colour is its cells' mean
    lightness and mean hue, with the chroma (colourfulness) of its cells on average,
    so a group of similar reds stays as red as its cells rather than turning duller
    as a plain average of them would. The hue is the direction of the cells' summed
    (a, b): greys add nothing to it. When the cells' hues disagree (red with cyan, say)
    the chroma fades toward grey: a slot keeps its full chroma while the length of the
    summed (a, b) is at least half the sum of the cells' chromas, and is grey when the
    hues cancel out.

    Slots are ranked by ``share x (1 + vividness x chroma / 0.2)``: ``share`` is the
    fraction of the cells in the slot, and a colourful slot is raised above a duller
    one that covers a little more. ``vividness 0`` ranks by share alone. A slot moves
    up only when its score beats the slot above it by more than 10%, so two near-equal
    slots do not swap places from frame to frame.

    The grouping starts from the last frame's slots, so the palette follows a changing
    picture smoothly and a slot keeps its colour while the picture holds still; with few
    ``iterations`` it settles over several frames. The steps stop early once no cell
    changes slot, since more would change nothing. The
    first frame seeds the slots without randomness: the most colourful cell first,
    then each next slot at the cell farthest from every slot so far. A slot left with
    no cells is seeded again on the next frame at the cell farthest from the others.
    A picture with fewer distinct colours than ``count`` (cells closer than 0.03 in
    OKLab count as one colour) fills the rest with share 0, repeating the last real
    colour, so ``colors`` always has ``count`` rows.

    ``accent`` is the single most colourful cell (highest OKLCH chroma) that is not
    dark (OKLab lightness 0.15 or more); when every cell is that dark, the most
    colourful of them all. It is that cell's colour as it came in.

    The input is a color payload of any model, or a plain matrix of N x 3 rows taken
    as sRGB (values outside 0..1 are clipped, NaN read as 0). A new frame is one whose
    timestamp differs from the last one seen; a re-read of the same frame writes the
    held result again. Nothing is written before the first frame; from then on all
    three outputs are written on every pull. A slot's colour is clipped into sRGB,
    so a very vivid mix can shift a little in hue at the edge of the gamut.

    A config reload keeps the palette and its order and takes new ``vividness`` and
    ``iterations`` at once. ``count`` sets the output sizes, which are fixed when the
    graph is built: a reload that changes it is refused whole (the node keeps all its
    old settings and logs the error); restart the node to change it.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 432; }
            node Reshape cells { components 3; connect capture; }
            node Palette screen {
                count 4;
                vividness 1.5;
                iterations 4;
                connect cells;
            }
            node ConsoleSink main_colors { fps 1; connect screen.colors; }
            node ConsoleSink sparkle { fps 1; connect screen.accent; }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of a Palette node."""

        count: int = Field(4, ge=1, le=8, description="How many colours the palette holds")
        vividness: float = Field(
            1.0,
            ge=0.0,
            le=4.0,
            description="How much a slot's chroma raises its rank; 0 ranks by share of the picture alone",
        )
        iterations: int = Field(4, ge=1, le=20, description="k-means steps run on each new frame")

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
        self._centres: NDArray[np.float64] | None = None  # (count, 3) OKLab, by slot
        self._live = np.zeros(self._count, dtype=bool)  # slots that had cells last frame
        self._order: NDArray[np.intp] | None = None  # slot indices, highest rank first
        self._held: tuple[NDArray[np.float32], NDArray[np.float32], NDArray[np.float32]] | None = None

    def _apply_settings(self, config: Config) -> None:
        self._vividness = float(config.vividness)
        self._iterations = int(config.iterations)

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

    @staticmethod
    def _farthest(lab: NDArray[np.float64], centres: NDArray[np.float64]) -> tuple[int, float]:
        """The cell farthest from every centre given, and its distance to the nearest one."""
        d2 = ((lab[:, None, :] - centres[None, :, :]) ** 2).sum(axis=2).min(axis=1)
        index = int(d2.argmax())
        return index, float(np.sqrt(d2[index]))

    def _seed(self, lab: NDArray[np.float64], chroma: NDArray[np.float64]) -> None:
        """Fill the slots without cells: farthest-point seeding, from the most colourful cell.

        Slots that had cells keep their centres. A slot stays dead when no cell is at least
        ``_DISTINCT`` from every live centre.
        """
        if self._centres is None:
            self._centres = np.repeat(lab[int(chroma.argmax())][None, :], self._count, axis=0)
            self._live[:] = False
            self._live[0] = True
        for slot in np.flatnonzero(~self._live):
            index, distance = self._farthest(lab, self._centres[self._live])
            if distance < _DISTINCT:
                break
            self._centres[slot] = lab[index]
            self._live[slot] = True

    def _cluster(
        self, lab: NDArray[np.float64], chroma: NDArray[np.float64]
    ) -> NDArray[np.float64]:
        """Run the k-means steps from the current centres; returns each slot's cell count.

        Only live slots take part. A slot's new centre is its cells' mean L, with the
        direction of their summed (a, b) and their mean chroma, faded toward grey when
        their hues disagree (``_COHERENT``). A slot left without cells keeps its centre
        and is marked dead. Stops early once no cell changes slot.
        """
        assert self._centres is not None
        live = np.flatnonzero(self._live)
        counts = np.zeros(self._count, dtype=np.float64)
        rows = np.arange(lab.shape[0])
        assigned: NDArray[np.intp] | None = None
        for _ in range(self._iterations):
            centres = self._centres[live]
            d2 = ((lab[:, None, :] - centres[None, :, :]) ** 2).sum(axis=2)
            nearest = d2.argmin(axis=1)
            if assigned is not None and np.array_equal(nearest, assigned):
                break  # the same cells again give the same centres
            assigned = nearest
            members = np.zeros((lab.shape[0], live.size), dtype=np.float64)
            members[rows, nearest] = 1.0
            n = members.sum(axis=0)
            has = n > 0
            safe = np.where(has, n, 1.0)
            mean_l = (members.T @ lab[:, 0]) / safe
            sum_c = members.T @ chroma
            sum_ab = members.T @ lab[:, 1:]
            norm = np.hypot(sum_ab[:, 0], sum_ab[:, 1])
            agreement = norm / np.maximum(sum_c, _EPS)  # 1: one hue; 0: hues cancel
            fade = np.minimum(1.0, agreement / _COHERENT)
            scale = np.where(norm > _EPS, fade * (sum_c / safe) / np.maximum(norm, _EPS), 0.0)
            updated = np.column_stack([mean_l, sum_ab * scale[:, None]])
            self._centres[live[has]] = updated[has]
            counts[:] = 0.0
            counts[live] = n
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

        self._seed(lab, chroma)
        counts = self._cluster(lab, chroma)
        assert self._centres is not None

        shares = counts / counts.sum()
        slot_chroma = np.hypot(self._centres[:, 1], self._centres[:, 2])
        scores = shares * (1.0 + self._vividness * slot_chroma / _CHROMA_SCALE)
        self._order = self._rank(scores)

        ranked = self._order
        colors = convert(self._centres[ranked].astype(np.float32), "oklab", "srgb")
        ranked_shares = shares[ranked]
        real = np.flatnonzero(ranked_shares > 0)
        colors[real[-1] + 1 :] = colors[real[-1]]  # empty slots rank last; they repeat the last real colour

        pool = lab[:, 0] >= _ACCENT_MIN_LIGHTNESS
        if not pool.any():
            pool[:] = True  # every cell is dark: take the most colourful of them
        accent = srgb[int(np.where(pool, chroma, -1.0).argmax())][None, :]

        self._held = (
            colors.astype(np.float32),
            ranked_shares.astype(np.float32).reshape(-1, 1),
            accent.astype(np.float32),
        )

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
