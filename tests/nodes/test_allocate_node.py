"""Allocate: lights shared out by shares, each light keeping its colour."""

from __future__ import annotations

import numpy as np
import pytest

from rasl.color import OklchColorPayload, RgbColorPayload, convert
from rasl.config.build import parse_config
from rasl.graph.node import TickContext
from rasl.nodes.effects.allocate import AllocateNode, apportion
from rasl.signal import Frame, MatrixPayload

RED, GREEN, BLUE, BLACK = (1.0, 0.0, 0.0), (0.0, 1.0, 0.0), (0.0, 0.0, 1.0), (0.0, 0.0, 0.0)


class _Driver:
    """Pulls one Allocate node with the given colours and shares."""

    def __init__(self, count: int = 530, seed: int | None = 1) -> None:
        self.node = AllocateNode(AllocateNode.Config(id="lights", count=count, seed=seed))
        self.n = 0

    async def pull(
        self, colors: list[tuple[float, float, float]] | np.ndarray, shares: list[float]
    ) -> np.ndarray:
        """One pull; returns the lights (count x 3 sRGB)."""
        self.node.inputs.colors._write(
            Frame(topic="c", timestamp=self.n, payload=RgbColorPayload(np.asarray(colors, np.float32)))
        )
        self.node.inputs.shares._write(
            Frame(
                topic="s",
                timestamp=self.n,
                payload=MatrixPayload(np.asarray(shares, np.float32).reshape(-1, 1)),
            )
        )
        await self.node.pull(TickContext(tick=self.n, t=self.n * 0.025, dt=0.025, wall_time=self.n * 0.025))
        self.n += 1
        out = self.node.outputs.out._publish()
        assert out is not None and isinstance(out.payload, RgbColorPayload)
        return np.asarray(out.payload).copy()


def _count(lights: np.ndarray, colour: tuple[float, float, float]) -> int:
    return int(np.all(np.isclose(lights, colour, atol=1e-6), axis=1).sum())


# --- Rounding ------------------------------------------------------------------------------------


def test_apportion_rounds_each_quota_down_or_up_and_keeps_the_sum() -> None:
    quotas = np.array([0.3, 0.3, 0.4]) * 10
    counts = apportion(quotas, np.zeros(3, np.intp))
    assert counts.tolist() == [3, 3, 4]
    counts = apportion(np.array([2.5, 2.5, 5.0]), np.zeros(3, np.intp))
    assert counts.sum() == 10 and np.all(np.abs(counts - [2.5, 2.5, 5.0]) < 1)
    rng = np.random.default_rng(0)
    current = np.zeros(6, np.intp)
    for _ in range(200):
        shares = rng.random(6) ** 3
        quotas = shares / shares.sum() * 530
        new = apportion(quotas, current)
        assert new.sum() == 530 and np.all(np.abs(new - quotas) < 1)
        current = new


def test_apportion_keeps_a_count_while_it_is_still_its_quota_rounded_either_way() -> None:
    current = np.array([3, 7])
    for quotas in ([3.4, 6.6], [2.6, 7.4], [3.0, 7.0], [2.01, 7.99]):
        assert apportion(np.array(quotas), current).tolist() == [3, 7]
    assert apportion(np.array([3.999, 6.001]), np.array([3, 7])).tolist() == [3, 7]
    assert apportion(np.array([4.2, 5.8]), current).tolist() == [4, 6]  # 3 is no longer 4.2 rounded


# --- Sharing out, and keeping it -----------------------------------------------------------------


@pytest.mark.asyncio
async def test_each_colour_gets_its_share_of_the_lights_and_black_turns_lights_off() -> None:
    lights = await _Driver().pull([RED, BLUE, BLACK], [0.3, 0.1, 0.6])
    assert lights.shape == (530, 3)
    assert (_count(lights, RED), _count(lights, BLUE), _count(lights, BLACK)) == (159, 53, 318)
    lights = await _Driver().pull([RED, BLUE], [3.0, 1.0])  # only the ratio counts
    assert (_count(lights, RED), _count(lights, BLUE)) == (398, 132)


@pytest.mark.asyncio
async def test_a_colour_s_lights_are_scattered_over_the_string() -> None:
    lights = await _Driver().pull([RED, BLUE], [0.5, 0.5])
    red = np.all(lights == RED, axis=1)
    assert 0.4 < red[:265].mean() < 0.6 and 0.4 < red[265:].mean() < 0.6
    runs = np.flatnonzero(np.diff(red.astype(int))).size
    assert runs > 200  # not bands: about one change of colour every two lights


@pytest.mark.asyncio
async def test_a_share_change_moves_only_the_lights_it_requires() -> None:
    d = _Driver()
    rng = np.random.default_rng(4)
    shares = np.array([0.4, 0.3, 0.2, 0.1])
    colours = [RED, GREEN, BLUE, BLACK]
    before = await d.pull(colours, shares.tolist())
    rows_before = d.node._row.copy()
    for _ in range(100):
        shares = np.clip(shares + rng.normal(0.0, 0.01, 4), 0.0, None)
        lights = await d.pull(colours, shares.tolist())
        counts_before = np.bincount(rows_before, minlength=4)
        counts = np.bincount(d.node._row, minlength=4)
        assert np.all(np.abs(counts - shares / shares.sum() * 530) < 1)
        moved = int((d.node._row != rows_before).sum())
        assert moved == int(np.clip(counts - counts_before, 0, None).sum())  # the least the counts need
        rows_before = d.node._row.copy()
    assert not np.array_equal(before, lights)


@pytest.mark.asyncio
async def test_the_lights_that_leave_a_row_are_picked_at_random_along_the_string() -> None:
    d = _Driver()
    await d.pull([RED, BLUE], [0.5, 0.5])
    red = np.flatnonzero(d.node._row == 0)
    await d.pull([RED, BLUE], [0.25, 0.75])  # half of red's lights go to blue
    left = red[d.node._row[red] == 1]
    assert left.size == 132
    ranks = np.searchsorted(red, left) / red.size  # where the leavers sit among red's lights, 0..1
    assert 0.35 < float(ranks.mean()) < 0.65 and float(ranks.min()) < 0.1 and float(ranks.max()) > 0.9
    assert 0.3 < float((left >= 265).mean()) < 0.7  # from both halves of the string


@pytest.mark.asyncio
async def test_a_share_hovering_between_two_counts_moves_no_light() -> None:
    d = _Driver(count=100)
    await d.pull([RED, BLUE], [0.3, 0.7])  # 30 and 70 lights
    rows = d.node._row.copy()
    for n in range(50):
        wobble = 0.009 if n % 2 else -0.009  # quotas 29.1 to 30.9: 30 is still one of them rounded
        await d.pull([RED, BLUE], [0.3 + wobble, 0.7 - wobble])
        assert np.array_equal(d.node._row, rows)


@pytest.mark.asyncio
async def test_a_new_colour_for_a_row_recolours_its_lights_without_moving_any() -> None:
    d = _Driver()
    await d.pull([RED, BLUE], [0.5, 0.5])
    rows = d.node._row.copy()
    lights = await d.pull([GREEN, BLUE], [0.5, 0.5])
    assert np.array_equal(d.node._row, rows)
    assert np.array_equal(np.all(lights == GREEN, axis=1), rows == 0)


@pytest.mark.asyncio
async def test_a_row_that_comes_or_goes_in_the_middle_leaves_the_others_lights_alone() -> None:
    d = _Driver()
    await d.pull([RED, GREEN, BLUE, BLACK], [0.4, 0.0, 0.4, 0.2])
    rows = d.node._row.copy()
    await d.pull([RED, GREEN, BLUE, BLACK], [0.3, 0.2, 0.3, 0.2])  # green comes in row 1
    moved = d.node._row != rows
    assert int(moved.sum()) == 106 and set(d.node._row[moved].tolist()) == {1}
    assert np.all(rows[moved] != 3)  # it takes lights only from the rows that shrank (red, blue)
    rows = d.node._row.copy()
    await d.pull([RED, GREEN, BLUE, BLACK], [0.3, 0.0, 0.3, 0.4])  # green goes; the off row takes them
    moved = d.node._row != rows
    assert set(rows[moved].tolist()) == {1} and set(d.node._row[moved].tolist()) == {3}
    rows = d.node._row.copy()
    await d.pull([RED, GREEN], [0.5, 0.5])  # fewer rows: the lights of the rows gone are shared out again
    assert np.array_equal(d.node._row[rows < 2], rows[rows < 2])
    assert np.bincount(d.node._row, minlength=2).tolist() == [265, 265]


@pytest.mark.asyncio
async def test_the_seed_repeats_the_draw_and_a_reread_moves_nothing() -> None:
    a = await _Driver(seed=7).pull([RED, BLUE], [0.5, 0.5])
    b = await _Driver(seed=7).pull([RED, BLUE], [0.5, 0.5])
    c = await _Driver(seed=8).pull([RED, BLUE], [0.5, 0.5])
    assert np.array_equal(a, b) and not np.array_equal(a, c)
    d = _Driver(seed=7)
    first = await d.pull([RED, BLUE], [0.5, 0.5])
    await d.node.pull(TickContext(tick=9, t=1.0, dt=0.025, wall_time=1.0))  # the same frames read again
    again = d.node.outputs.out._publish()
    assert again is not None and np.array_equal(np.asarray(again.payload), first)


@pytest.mark.asyncio
async def test_odd_inputs() -> None:
    d = _Driver(count=10)
    await d.node.pull(TickContext(tick=0, t=0.0, dt=0.0, wall_time=0.0))
    assert d.node.outputs.out._publish() is None  # no frame: nothing written
    lights = await d.pull([RED, BLUE], [0.0, 0.0])
    assert np.array_equal(lights, np.zeros((10, 3)))  # every share 0: every light free and black
    lights = await d.pull([RED, (np.nan, 0.0, 0.0), BLUE], [-1.0, 0.5, np.nan, 0.5])
    assert (
        _count(lights, BLACK) == 10
    )  # red's share counts 0, the NaN colour is black, the 4th share has no colour


# --- Any type and width, kept --------------------------------------------------------------------


async def _allocate(
    colors: MatrixPayload, shares: list[float], count: int = 10, stamps: tuple[float, float] = (1.0, 1.0)
) -> Frame:
    """One pull of a fresh Allocate node of ``count`` lights; returns the frame written."""
    node = AllocateNode(AllocateNode.Config(id="lights", count=count, seed=1))
    node.inputs.colors._write(Frame(topic="c", timestamp=stamps[0], payload=colors))
    node.inputs.shares._write(
        Frame(
            topic="s",
            timestamp=stamps[1],
            payload=MatrixPayload(np.asarray(shares, np.float32).reshape(-1, 1)),
        )
    )
    await node.pull(TickContext(tick=0, t=0.0, dt=0.0, wall_time=1000.0))
    out = node.outputs.out._publish()
    assert out is not None
    return out


@pytest.mark.asyncio
async def test_colours_of_any_model_come_out_in_that_model() -> None:
    oklch = convert(np.asarray([GREEN, BLUE], np.float32), "srgb", "oklch")
    out = await _allocate(OklchColorPayload(oklch), [1.0, 0.0])
    assert type(out.payload) is OklchColorPayload and np.asarray(out.payload).shape == (10, 3)
    np.testing.assert_allclose(np.asarray(out.payload), np.tile(oklch[:1], (10, 1)))


@pytest.mark.asyncio
async def test_rows_of_any_width_are_gathered_as_they_are_never_regrouped() -> None:
    out = await _allocate(MatrixPayload(np.array([[0.25], [0.75]], np.float32)), [1.0, 1.0])
    assert type(out.payload) is MatrixPayload and np.asarray(out.payload).shape == (10, 1)
    assert sorted(np.asarray(out.payload)[:, 0].tolist()) == [0.25] * 5 + [0.75] * 5
    wide = np.arange(12, dtype=np.float32).reshape(2, 6)
    out = await _allocate(MatrixPayload(wide), [0.0, 1.0])
    assert np.asarray(out.payload).shape == (10, 6)
    np.testing.assert_array_equal(np.asarray(out.payload), np.tile(wide[1:], (10, 1)))


@pytest.mark.asyncio
async def test_a_row_holding_nan_or_inf_comes_out_0() -> None:
    rows = np.array([[np.nan, 0.5, 0.5, 1.0], [np.inf, 1.0, 1.0, 1.0]], np.float32)
    out = await _allocate(MatrixPayload(rows), [1.0, 1.0])
    np.testing.assert_array_equal(np.asarray(out.payload), np.zeros((10, 4)))


@pytest.mark.asyncio
async def test_stamped_with_the_later_of_its_two_inputs_never_the_wall_clock() -> None:
    out = await _allocate(RgbColorPayload(np.array([RED], np.float32)), [1.0], stamps=(3.5, 7.25))
    assert out.timestamp == 7.25
    out = await _allocate(RgbColorPayload(np.array([RED], np.float32)), [1.0], stamps=(9.0, 2.0))
    assert out.timestamp == 9.0
    d = _Driver()
    await d.pull([RED], [1.0])  # both inputs stamped 0
    await d.node.pull(TickContext(tick=9, t=1.0, dt=0.025, wall_time=55.0))  # the same frames read again
    again = d.node.outputs.out._publish()
    assert again is not None and again.timestamp == 0.0


# --- Reload --------------------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_update_config_keeps_the_draw_and_a_new_count_or_seed_takes_a_restart() -> None:
    d = _Driver(seed=3)
    await d.pull([RED, BLUE], [0.5, 0.5])
    rows = d.node._row.copy()
    d.node.update_config(AllocateNode.Config(id="lights", count=530, seed=3, metadata={"room": "den"}))
    assert d.node._metadata == {"room": "den"}
    assert AllocateNode.restart_on_change == {
        "count",
        "seed",
    }  # a reload rebuilds it (tests/config/test_reload.py)
    await d.pull([RED, BLUE], [0.5, 0.5])
    assert np.array_equal(d.node._row, rows)
    assert d.node._metadata == {"room": "den"}


# --- Docs ----------------------------------------------------------------------------------------


def test_the_docstring_example_config_builds() -> None:
    plan = parse_config(
        """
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
    )
    lights = plan.nodes["lights"]
    assert isinstance(lights, AllocateNode) and (lights._count, lights._seed) == (530, 7)
