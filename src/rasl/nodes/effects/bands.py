"""Bands node: a few colors laid out along a light string as bands sized by their shares."""

from __future__ import annotations

import numpy as np
from numpy.typing import NDArray
from pydantic import Field

from rasl.color import ColorPayload, OklabColorPayload, color_rows
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame, MatrixPayload


@node("BandsNode", "Bands")
class BandsNode(BaseNode):
    """Lays the input colors along the string as bands as wide as their shares.

    ``colors`` holds k colors of any model (a plain k x 3 matrix is taken as sRGB) and ``shares`` k non-negative numbers (k x 1). The shares are divided by their
    sum, so only their ratio matters: 3:1 gives a band of three quarters of the string and
    one of a quarter. The bands follow the order of the inputs, from the first light to
    the last. A share below ``min_share`` (of the total) is dropped and the others fill
    the string; if every share is that small, the largest one is kept. Shares that are
    negative or not numbers count as 0, and a color that is not a number reads as black.
    If the two inputs differ in length, the extra rows of the longer one are ignored.

    ``repeat`` lays the whole pattern ``repeat`` times along the string, each copy
    ``count / repeat`` lights long. Band edges are fractional positions, not whole lights:
    each light takes the color at its centre, so a small change of shares moves an edge a
    little at a time (with ``blend`` above 0, an edge pixel changes color gradually; with
    ``blend`` 0 an edge still moves one whole light at a time).

    ``blend`` softens each edge. The zone around an edge is ``blend`` times the width of
    the narrower band beside it, centred on the edge, and its colors are mixed in OKLab
    (so the middle of red and green is a clean orange, not a muddy one). The pattern is
    seamless: the last band blends into the first at the point where a copy ends.

    ``drift`` scrolls the pattern by that many lights per second toward higher light
    numbers (negative toward lower), wrapping around. The offset adds up ``tick.dt`` so the
    speed does not depend on how often the node is pulled; ``update_config`` keeps it.
    ``count`` is fixed when the graph is built: a reload that changes it is refused whole
    (the node keeps all its old settings and logs the error); restart the node to change it.

    With no frame on either input, or shares that are all 0 or unusable, the node writes
    nothing, so a ``Crossfade`` that reads it sees no frame and keeps its other input.
    Otherwise it writes an ``OklabColorPayload`` of ``count`` rows on every pull: OKLab is the
    model it mixes in, so it converts nothing on the way out. Put a ``Color`` node after it
    for a sink that needs another model (``toRgb`` in the example).

    Example config:
        graph {
            node literal tints color:srgb [[1, 0.1, 0.1], [0.1, 1, 0.1], [0.1, 0.1, 1]];
            node literal weights matrix [[3], [2], [1]];
            node Bands stripes {
                count 530;
                repeat 2;
                blend 0.3;
                drift 4;
                min_share 0.02;
                connect tints colors;
                connect weights shares;
            }
            node Color toRgb rgb { connect stripes; }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of a Bands node."""

        count: int = Field(..., ge=1, description="Number of lights in the output")
        repeat: int = Field(1, ge=1, description="How many times the pattern repeats along the string")
        blend: float = Field(
            0.3,
            ge=0.0,
            le=1.0,
            description="Fraction of each band edge cross-faded into its neighbour (mixed in OKLab)",
        )
        drift: float = Field(
            0.0,
            description="Lights per second the pattern scrolls; negative scrolls the other way",
        )
        min_share: float = Field(
            0.02,
            ge=0.0,
            le=1.0,
            description="Bands whose share of the total is below this are dropped",
        )

    inputs = PortGroup.inputs(
        colors=InputPortSpec(
            ColorPayload, description="k colours of any model; a plain k x 3 matrix is taken as sRGB"
        ),
        shares=InputPortSpec(MatrixPayload),
    )
    outputs = PortGroup.outputs(out=OutputPortSpec(OklabColorPayload))

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._count = int(config.count)
        # The element count is fixed by config
        self.outputs = PortGroup.outputs(out=OutputPortSpec(OklabColorPayload, count=self._count))
        self._apply_settings(config)
        self._topic = f"bands.{self.id}"
        self._offset = 0.0  # lights, 0 <= offset < count

    def _apply_settings(self, config: Config) -> None:
        self._repeat = int(config.repeat)
        self._blend = float(config.blend)
        self._drift = float(config.drift)
        self._min_share = float(config.min_share)

    def update_config(self, config: Config) -> None:
        """Take new settings while running, keeping the drift offset.

        Raises:
            ValueError: If ``count`` changed: the output size was fixed when the graph was
                built, so the node takes none of the new settings and keeps its old ones
                until it is restarted.
        """
        if int(config.count) != self._count:
            raise ValueError(
                f"Bands {self.id}: count cannot change on a reload ({self._count} -> {config.count}); "
                "no setting was applied; restart the node to change it"
            )
        self._apply_base_config(config)
        self._apply_settings(config)

    def _bands(self, shares: NDArray[np.float64], k: int) -> tuple[NDArray[np.intp], NDArray[np.float64]] | None:
        """Indices of the kept bands and their widths (summing to 1), or None if no share counts."""
        raw = np.nan_to_num(shares[:k], nan=0.0, posinf=0.0, neginf=0.0)
        raw = np.clip(raw, 0.0, None)
        total = float(raw.sum())
        if total <= 0.0:
            return None
        frac = raw / total
        keep = np.flatnonzero(frac >= self._min_share)
        if keep.size == 0 or float(frac[keep].sum()) <= 0.0:
            keep = np.array([int(np.argmax(frac))], dtype=np.intp)
        widths = frac[keep]
        return keep, widths / widths.sum()

    def _layout(self, widths: NDArray[np.float64]) -> tuple[NDArray[np.intp], NDArray[np.float64], NDArray[np.float64]]:
        """For each light: its band, and the mix weights toward the previous and next band."""
        n = self._count
        k = widths.size
        ends = np.cumsum(widths)
        starts = ends - widths
        ends[-1] = 1.0
        lights = np.arange(n, dtype=np.float64) + 0.5 - self._offset
        pos = (lights * (self._repeat / n)) % 1.0  # position within one copy, 0..1
        band = np.minimum(np.searchsorted(ends, pos, side="right"), k - 1)
        zero = np.zeros(n)
        if k == 1 or self._blend <= 0.0:
            return band, zero, zero

        prev_w = np.roll(widths, 1)
        next_w = np.roll(widths, -1)
        half_lo = 0.5 * self._blend * np.minimum(widths, prev_w)[band]
        half_hi = 0.5 * self._blend * np.minimum(widths, next_w)[band]
        d_lo = pos - starts[band]
        d_hi = ends[band] - pos

        def weight(distance: NDArray[np.float64], half: NDArray[np.float64]) -> NDArray[np.float64]:
            """Share of the neighbour at ``distance`` from an edge: 0.5 at the edge, 0 at ``half``."""
            s = np.clip(distance / np.where(half > 0.0, half, 1.0), 0.0, 1.0)
            s = np.where(half > 0.0, s, 1.0)
            return 0.5 * (1.0 - s * s * (3.0 - 2.0 * s))

        return band, weight(d_lo, half_lo), weight(d_hi, half_hi)

    async def pull(self, tick: TickContext) -> None:
        """Advance the drift offset by ``tick.dt`` and write the bands to ``out``.

        Writes nothing when ``colors`` or ``shares`` has no frame, or no share is positive.
        """
        self._offset = (self._offset + self._drift * float(tick.dt)) % self._count

        colors = self.inputs.colors.read()
        shares = self.inputs.shares.read()
        if colors is None or shares is None:
            return
        lab = color_rows(colors.payload, OklabColorPayload)
        lab = np.nan_to_num(lab.reshape(-1, 3), nan=0.0, posinf=0.0, neginf=0.0)  # OKLab 0: black
        weights = np.asarray(shares.payload, dtype=np.float64).reshape(-1)
        k = min(lab.shape[0], weights.size)
        picked = self._bands(weights, k) if k > 0 else None
        if picked is None:
            return
        keep, widths = picked

        band, w_prev, w_next = self._layout(widths)
        palette = lab[keep]
        k_kept = palette.shape[0]
        mixed = (
            (1.0 - w_prev - w_next)[:, None] * palette[band]
            + w_prev[:, None] * palette[(band - 1) % k_kept]
            + w_next[:, None] * palette[(band + 1) % k_kept]
        )
        self.outputs.out.write(
            Frame(
                topic=self._topic,
                timestamp=tick.wall_time,
                payload=OklabColorPayload(np.ascontiguousarray(mixed, dtype=np.float32)),
                metadata=self._metadata,
            )
        )
