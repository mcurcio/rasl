"""Bands: band widths from shares, repeat, blend in OKLab, drift, and what it writes (OKLab)."""

from __future__ import annotations

import time

import numpy as np
import pytest

from rasl.color import OklabColorPayload, RgbColorPayload, color_rows, convert
from rasl.config.build import parse_config
from rasl.graph.node import TickContext, get_outputs
from rasl.nodes.effects.bands import BandsNode
from rasl.signal import Frame, MatrixPayload

RED = [1.0, 0.0, 0.0]
GREEN = [0.0, 1.0, 0.0]
BLUE = [0.0, 0.0, 1.0]


class _Driver:
    """Feeds one Bands node and pulls it on a clock."""

    def __init__(self, **settings: object) -> None:
        self.node = BandsNode(BandsNode.Config(id="b", **settings))
        self.pulls = 0
        self.t = 0.0

    def feed(self, colors: list[list[float]] | None, shares: list[float] | None, kind=MatrixPayload) -> None:
        """Write new frames on both inputs (None leaves that input as it was); ``colors`` as ``kind``."""
        if colors is not None:
            self.node.inputs.colors._write(
                Frame(topic="c", timestamp=self.t, payload=kind(np.array(colors, dtype=np.float32)))
            )
        if shares is not None:
            self.node.inputs.shares._write(
                Frame(topic="s", timestamp=self.t, payload=MatrixPayload(np.array(shares, dtype=np.float32).reshape(-1, 1)))
            )

    async def pull_lab(self, dt: float = 0.025) -> np.ndarray | None:
        """One pull; the written OKLab colors (count x 3), or None when nothing was written."""
        self.t += dt
        await self.node.pull(TickContext(tick=self.pulls, t=self.t, dt=dt, wall_time=self.t))
        self.pulls += 1
        out = self.node.outputs.out._publish()
        if out is None:
            return None
        assert type(out.payload) is OklabColorPayload
        return np.array(out.payload.data, dtype=np.float32)

    async def pull(self, dt: float = 0.025) -> np.ndarray | None:
        """One pull; the written colors read as sRGB (count x 3), or None when nothing was written."""
        lab = await self.pull_lab(dt)
        return None if lab is None else color_rows(OklabColorPayload(lab), RgbColorPayload)


def _is(row: np.ndarray, color: list[float]) -> bool:
    return bool(np.allclose(row, color, atol=0.02))


@pytest.mark.asyncio
async def test_two_equal_shares_split_in_half() -> None:
    d = _Driver(count=100, blend=0.0)
    d.feed([RED, GREEN], [1, 1])
    out = await d.pull()
    assert out is not None and out.shape == (100, 3)
    assert all(_is(r, RED) for r in out[:50]) and all(_is(r, GREEN) for r in out[50:])


@pytest.mark.asyncio
async def test_shares_three_to_one() -> None:
    d = _Driver(count=100, blend=0.0)
    d.feed([RED, GREEN], [3, 1])
    out = await d.pull()
    assert out is not None
    reds = sum(_is(r, RED) for r in out)
    assert reds == 75 and sum(_is(r, GREEN) for r in out) == 25
    d.feed(None, [30, 10])  # only the ratio matters
    again = await d.pull()
    assert again is not None and np.allclose(again, out)


@pytest.mark.asyncio
async def test_repeat_doubles_the_pattern() -> None:
    once = _Driver(count=100, blend=0.0)
    once.feed([RED, GREEN], [1, 1])
    twice = _Driver(count=100, repeat=2, blend=0.0)
    twice.feed([RED, GREEN], [1, 1])
    a, b = await once.pull(), await twice.pull()
    assert a is not None and b is not None
    assert np.allclose(b[:50], a[::2][:50], atol=0.02) and np.allclose(b[:50], b[50:], atol=1e-6)
    assert [_is(r, RED) for r in b[:25]] == [True] * 25 and _is(b[30], GREEN)


@pytest.mark.asyncio
async def test_drift_moves_pattern_by_dt_times_drift() -> None:
    d = _Driver(count=100, blend=0.0, drift=20.0)
    d.feed([RED, GREEN], [1, 1])
    await d.pull(dt=0.0)  # offset 0
    out = await d.pull(dt=0.5)  # 10 lights toward higher numbers
    assert out is not None
    assert _is(out[9], GREEN) and _is(out[10], RED) and _is(out[59], RED) and _is(out[60], GREEN)
    back = _Driver(count=100, blend=0.0, drift=-20.0)
    back.feed([RED, GREEN], [1, 1])
    out = await back.pull(dt=0.5)
    assert out is not None and _is(out[39], RED) and _is(out[40], GREEN) and _is(out[89], GREEN) and _is(out[90], RED)


@pytest.mark.asyncio
async def test_blend_zero_hard_edges_and_blend_gives_oklab_midpoint() -> None:
    hard = _Driver(count=100, blend=0.0)
    hard.feed([RED, GREEN], [1, 1])
    out = await hard.pull()
    assert out is not None
    assert all(_is(r, RED) or _is(r, GREEN) for r in out)

    soft = _Driver(count=100, blend=0.5)
    soft.feed([RED, GREEN], [1, 1])
    out = await soft.pull()
    assert out is not None
    middle = [r for r in out if not _is(r, RED) and not _is(r, GREEN)]
    assert middle, "an edge has intermediate colors"
    lab = convert(np.array([RED, GREEN], dtype=np.float32), "srgb", "oklab")
    expected = convert(lab.mean(axis=0, keepdims=True), "oklab", "srgb")[0]
    # the light nearest the edge at 50 is close to the OKLab midpoint
    assert np.allclose(out[49:51].mean(axis=0), expected, atol=0.05)
    assert not np.allclose(expected, np.array([0.5, 0.5, 0.0]), atol=0.03)  # not an sRGB average


@pytest.mark.asyncio
async def test_blend_is_seamless_across_the_wrap() -> None:
    d = _Driver(count=100, blend=0.5)
    d.feed([RED, GREEN], [1, 1])
    out = await d.pull()
    assert out is not None
    assert not _is(out[0], RED) or not _is(out[99], GREEN)  # edges at both ends are soft


@pytest.mark.asyncio
async def test_small_share_change_moves_colors_a_little() -> None:
    d = _Driver(count=100, blend=0.5)
    d.feed([RED, GREEN], [50, 50])
    a = await d.pull()
    d.feed(None, [50.5, 49.5])
    b = await d.pull()
    assert a is not None and b is not None
    assert not np.array_equal(a, b) and float(np.abs(a - b).max()) < 0.15


@pytest.mark.asyncio
async def test_zero_and_tiny_shares_are_dropped() -> None:
    d = _Driver(count=100, blend=0.0, min_share=0.05)
    d.feed([RED, GREEN, BLUE], [1, 0.01, 1])
    out = await d.pull()
    assert out is not None
    assert not any(_is(r, GREEN) for r in out)
    assert sum(_is(r, RED) for r in out) == 50 and sum(_is(r, BLUE) for r in out) == 50


@pytest.mark.asyncio
async def test_writes_nothing_without_input_or_with_zero_shares() -> None:
    d = _Driver(count=10)
    assert await d.pull() is None
    d.feed([RED, GREEN], None)
    assert await d.pull() is None
    d.feed(None, [0, 0])
    assert await d.pull() is None
    d.feed(None, [1, 1])
    assert await d.pull() is not None


@pytest.mark.asyncio
async def test_update_config_keeps_drift_offset() -> None:
    d = _Driver(count=100, blend=0.0, drift=20.0)
    d.feed([RED, GREEN], [1, 1])
    await d.pull(dt=0.0)
    await d.pull(dt=0.5)
    d.node.update_config(BandsNode.Config(id="b", count=100, blend=0.0, drift=0.0))
    out = await d.pull(dt=1.0)
    assert out is not None and _is(out[9], GREEN) and _is(out[10], RED)


@pytest.mark.asyncio
async def test_pull_is_well_under_a_millisecond() -> None:
    d = _Driver(count=530, repeat=2, blend=0.3, drift=3.0)
    rng = np.random.default_rng(1)
    d.feed(rng.random((6, 3)).tolist(), rng.random(6).tolist())
    for _ in range(20):
        await d.pull()
    start = time.perf_counter()
    for _ in range(200):
        await d.pull()
    per_pull = (time.perf_counter() - start) / 200
    assert per_pull < 0.001, f"{per_pull * 1000:.2f} ms per pull"


@pytest.mark.asyncio
async def test_min_share_drops_a_band_that_would_otherwise_show() -> None:
    shares = [10, 0.4, 10]  # green is about 2% of the total: about two lights of 100
    shown = _Driver(count=100, blend=0.0, min_share=0.0)
    shown.feed([RED, GREEN, BLUE], shares)
    out = await shown.pull()
    assert out is not None and sum(_is(r, GREEN) for r in out) >= 1
    dropped = _Driver(count=100, blend=0.0, min_share=0.05)
    dropped.feed([RED, GREEN, BLUE], shares)
    out = await dropped.pull()
    assert out is not None and not any(_is(r, GREEN) for r in out)
    assert sum(_is(r, RED) for r in out) == 50 and sum(_is(r, BLUE) for r in out) == 50


@pytest.mark.asyncio
async def test_when_every_share_is_below_min_share_the_largest_fills_the_string() -> None:
    d = _Driver(count=20, blend=0.0, min_share=0.5)
    d.feed([RED, GREEN, BLUE], [1, 1.5, 2])  # 22%, 33%, 44%
    out = await d.pull()
    assert out is not None and all(_is(r, BLUE) for r in out)


@pytest.mark.asyncio
async def test_a_nan_color_reads_as_black() -> None:
    d = _Driver(count=20, blend=0.3)
    d.feed([[float("nan"), 0.0, 0.0], [1.0, 1.0, 1.0]], [1, 1])
    out = await d.pull()
    assert out is not None and not np.isnan(out).any()
    assert _is(out[2], [0.0, 0.0, 0.0])


@pytest.mark.asyncio
async def test_a_new_count_on_reload_is_refused_whole() -> None:
    d = _Driver(count=10, blend=0.0)
    with pytest.raises(ValueError, match="count"):
        d.node.update_config(BandsNode.Config(id="b", count=20, blend=0.5))
    assert d.node._blend == 0.0  # no other setting applied either
    d.feed([RED, GREEN], [1, 1])
    out = await d.pull()
    assert out is not None and out.shape == (10, 3)


LAB_RED, LAB_GREEN, LAB_BLUE = (
    color_rows(RgbColorPayload(np.array([c], dtype=np.float32)), OklabColorPayload)[0].tolist()
    for c in (RED, GREEN, BLUE)
)


@pytest.mark.asyncio
async def test_blend_zero_with_oklab_input_gives_each_light_its_band_row_exactly() -> None:
    d = _Driver(count=30, blend=0.0)
    rows = [[0.5, 0.1, -0.1], [0.7, -0.05, 0.12], [0.3, 0.0, 0.0]]
    d.feed(rows, [1, 1, 1], kind=OklabColorPayload)
    out = await d.pull_lab()
    assert out is not None
    np.testing.assert_array_equal(out[:10], np.tile(np.float32(rows[0]), (10, 1)))
    np.testing.assert_array_equal(out[10:20], np.tile(np.float32(rows[1]), (10, 1)))
    np.testing.assert_array_equal(out[20:], np.tile(np.float32(rows[2]), (10, 1)))


@pytest.mark.asyncio
async def test_the_middle_of_a_red_green_edge_is_their_oklab_mean() -> None:
    # 101 lights, two equal bands: the edge falls on the centre of light 50
    d = _Driver(count=101, blend=0.5)
    d.feed([LAB_RED, LAB_GREEN], [1, 1], kind=OklabColorPayload)
    out = await d.pull_lab(dt=0.0)
    assert out is not None
    np.testing.assert_allclose(out[50], (np.float32(LAB_RED) + np.float32(LAB_GREEN)) / 2, atol=1e-6)


@pytest.mark.asyncio
async def test_a_plain_k_x_3_matrix_is_read_as_srgb() -> None:
    d = _Driver(count=4, blend=0.0)
    d.feed([RED, BLUE], [1, 1])  # MatrixPayload
    out = await d.pull_lab()
    assert out is not None
    np.testing.assert_allclose(out, [LAB_RED, LAB_RED, LAB_BLUE, LAB_BLUE], atol=1e-6)


def test_bands_declares_oklab() -> None:
    plan = parse_config(
        """
graph {
    node literal tints color:srgb [[1, 0, 0], [0, 1, 0]];
    node literal weights matrix [[1], [1]];
    node Bands stripes { count 10; connect tints colors; connect weights shares; }
    node Color toRgb rgb { connect stripes; }
    node ConsoleSink out { fps 10; connect toRgb; }
}
"""
    )
    assert get_outputs(plan.nodes["stripes"]).get("out").spec.resolve_payload_types() == (OklabColorPayload,)
