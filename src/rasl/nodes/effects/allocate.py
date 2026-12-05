"""Allocate node: a string's lights shared out among a few colours by their shares, each light keeping its colour."""

from __future__ import annotations

import numpy as np
from numpy.typing import NDArray
from pydantic import Field

from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.nodes._payload_utils import clone_payload_like
from rasl.signal import Frame, MatrixPayload

_UNASSIGNED = -1


def apportion(quotas: NDArray[np.float64], current: NDArray[np.intp]) -> NDArray[np.intp]:
    """Whole numbers of lights for ``quotas`` (non-negative, summing to a whole number), kept near ``current``.

    Each result is the quota rounded down or up (so it is always within one light of
    it) and the results sum to the quotas' sum. Of those, the one nearest ``current``:
    a row keeps its count while that count is the quota rounded either way, and only as
    many rows as the sum needs move by one, the rows with the largest remainder going up
    and those furthest over their quota going down (ties to the lower row). So counts
    track the quotas exactly as largest-remainder rounding does, and a quota that hovers
    near a whole number does not make a light flick back and forth.

    A quota within a millionth of the total of a whole number counts as that number,
    so shares sent as float32 round as they were meant.

    Args:
        quotas: Each row's quota of lights, shape (k,).
        current: Each row's lights now, shape (k,).

    Returns:
        Each row's new number of lights, shape (k,), summing to ``round(quotas.sum())``.
    """
    total = int(round(float(quotas.sum())))
    slack = 1e-6 * max(total, 1)  # float32 shares: a quota within this of a whole number is that number
    low = np.floor(quotas + slack).astype(np.intp)
    high = np.maximum(np.ceil(quotas - slack).astype(np.intp), low)
    counts = np.clip(current, low, high)
    short = total - int(counts.sum())
    if short > 0:  # rows still under their rounded-up quota, largest remainder first
        room = np.flatnonzero(counts < high)
        order = room[np.argsort(-(quotas[room] - counts[room]), kind="stable")]
        counts[order[:short]] += 1
    elif short < 0:  # rows over their rounded-down quota, furthest over first
        room = np.flatnonzero(counts > low)
        order = room[np.argsort(-(counts[room] - quotas[room]), kind="stable")]
        counts[order[:-short]] -= 1
    return counts


@node("AllocateNode", "Allocate")
class AllocateNode(BaseNode):
    """Shares ``count`` lights out among the input rows by their shares; each light keeps its row.

    ``colors``: k rows of any type and width (colours of any model, scalars, RGBW, ...),
    and ``shares`` k non-negative numbers (k x 1), such as ``Palette``'s ``colors`` and
    ``shares``. A row's share, divided by the shares' sum, is the part of the lights it
    gets; each light shows its row as it is (no conversion, no regrouping), so a black
    row (Palette's off row) turns its lights off.

    Lights are sticky. Each light belongs to one row and keeps it. When a row's share
    shrinks, only as many of its lights as the new count requires leave it, picked at
    random, and they go to the rows that grew, at random. So the number of lights that
    change from one frame to the next is the least the change of shares allows, a
    colour's lights are scattered over the string, and a row that comes or goes does not
    disturb the others' lights. When a row's colour changes but its share does not, its
    lights just take the new colour.

    Rounding. Each row gets its quota (share x ``count``) rounded down or up, so it is
    always within one light of it, and the counts add up to ``count``. A row keeps its
    count while that is still its quota rounded either way; only as many rows as the sum
    needs move by one (largest remainder up, furthest over down). So the counts track
    the shares exactly, and a share that hovers between two counts moves no light.

    The random picks come from one generator, seeded with ``seed`` when the node is
    built (with no seed, each start draws differently). On the first frame every light
    is free and is placed at random. A config reload keeps the assignment and the
    generator: ``count`` and ``seed`` are fixed when the graph is built, so a reload that
    changes either is refused whole (the node keeps its old settings and logs the error);
    restart the node to draw again.

    Shares that are negative or not numbers count as 0, and a row holding a value that
    is not a finite number reads as 0 (black for a colour). If the inputs differ in
    length, the extra rows of the longer one are ignored, and the lights of a row that is
    gone become free. With every share 0, every light is free and 0. With no frame on
    either input it writes nothing; otherwise it writes ``count`` rows of ``colors``'
    type and width on every pull (the nearest base type when the rows picked break that
    type's rule, ``clone_payload_like``), stamped with the later of its inputs'
    timestamps.

    Example config:
        graph {
            node literal tints color:srgb [[1, 0.1, 0.1], [0.1, 0.1, 1], [0, 0, 0]];
            node literal weights matrix [[3], [1], [1]];
            node Allocate lights {
                count 530;
                seed 7;
                connect tints colors;
                connect weights shares;
            }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of an Allocate node."""

        count: int = Field(..., ge=1, description="Number of lights in the output")
        seed: int | None = Field(None, description="Seed for the random picks; unset draws differently each start")

    inputs = PortGroup.inputs(
        colors=InputPortSpec(
            MatrixPayload, description="k rows of any type and width (colours of any model, scalars, ...); kept as they are"
        ),
        shares=InputPortSpec(MatrixPayload, description="k non-negative shares, k x 1; NaN and negative read as 0"),
    )
    outputs = PortGroup.outputs(
        out=OutputPortSpec(
            MatrixPayload, same_as="colors", description="One row of colors per light: colors' type and width"
        )
    )

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._count = int(config.count)
        self._seed = config.seed
        # The type and width follow colors; the element count is fixed by config
        self.outputs = PortGroup.outputs(
            out=OutputPortSpec(
                MatrixPayload,
                same_as="colors",
                count=self._count,
                description="One row of colors per light: colors' type and width",
            )
        )
        self._topic = f"allocate.{self.id}"
        self._rng = np.random.default_rng(config.seed)
        self._row = np.full(self._count, _UNASSIGNED, dtype=np.intp)  # each light's row

    def update_config(self, config: Config) -> None:
        """Take new settings while running, keeping every light's row and the random generator.

        Raises:
            ValueError: If ``count`` or ``seed`` changed: they are fixed when the graph is
                built, so the node takes none of the new settings and keeps its old ones
                until it is restarted.
        """
        if int(config.count) != self._count or config.seed != self._seed:
            raise ValueError(
                f"Allocate {self.id}: count and seed cannot change on a reload "
                f"(count {self._count} -> {config.count}, seed {self._seed} -> {config.seed}); "
                "no setting was applied; restart the node to draw the lights again"
            )
        self._apply_base_config(config)

    def _reallocate(self, shares: NDArray[np.float64]) -> None:
        """Move the fewest lights so each row's count matches ``shares`` (k rows) as ``apportion`` rounds it."""
        k = shares.size
        self._row[self._row >= k] = _UNASSIGNED  # rows that are gone
        assigned = self._row >= 0
        current = np.bincount(self._row[assigned], minlength=k)[:k]
        total = float(shares.sum())
        target = apportion(shares / total * self._count, current) if total > 0.0 else np.zeros(k, np.intp)

        free = [np.flatnonzero(~assigned)]
        for row in np.flatnonzero(current > target):
            mine = np.flatnonzero(self._row == row)
            free.append(self._rng.choice(mine, size=int(current[row] - target[row]), replace=False))
        pool = self._rng.permutation(np.concatenate(free))
        self._row[pool] = _UNASSIGNED
        start = 0
        for row in np.flatnonzero(target > current):
            need = int(target[row] - current[row])
            self._row[pool[start : start + need]] = row
            start += need

    async def pull(self, tick: TickContext) -> None:
        """Share the lights out by ``shares`` and write each light's row colour to ``out``.

        Writes nothing when ``colors`` or ``shares`` has no frame. Reading the same shares
        again moves no light. The frame is stamped with the later of the two inputs'
        timestamps, so reading the same frames again writes the same stamp.
        """
        colors = self.inputs.colors.read()
        shares = self.inputs.shares.read()
        if colors is None or shares is None:
            return
        rows = np.asarray(colors.payload.data, dtype=np.float32)
        rows = np.where(np.isfinite(rows).all(axis=1, keepdims=True), rows, np.float32(0.0))
        weights = np.asarray(shares.payload, dtype=np.float64).reshape(-1)
        k = min(rows.shape[0], weights.size)
        weights = np.clip(np.nan_to_num(weights[:k], nan=0.0, posinf=0.0, neginf=0.0), 0.0, None)

        self._reallocate(weights)
        out = np.zeros((self._count, rows.shape[1]), dtype=np.float32)
        lit = self._row >= 0
        out[lit] = rows[self._row[lit]]
        self.outputs.out.write(
            Frame(
                topic=self._topic,
                timestamp=max(colors.timestamp, shares.timestamp),
                payload=clone_payload_like(colors.payload, out),
                metadata=self._metadata,
            )
        )
