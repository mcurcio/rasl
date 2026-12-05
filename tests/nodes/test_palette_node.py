"""Palette: the picture's main colours, their ranking, their stability, and the accent."""

from __future__ import annotations

import asyncio
import time
from pathlib import Path

import numpy as np
import pytest

from rasl.color import OklchColorPayload, RgbColorPayload, convert
from rasl.config.build import parse_config
from rasl.graph.node import TickContext
from rasl.nodes.color.palette import PaletteNode
from rasl.signal import Frame, MatrixPayload

DT = 0.025

RED = (1.0, 0.0, 0.0)
GREEN = (0.0, 1.0, 0.0)
BLUE = (0.0, 0.0, 1.0)
YELLOW = (1.0, 1.0, 0.0)
CYAN = (0.0, 1.0, 1.0)
MAGENTA = (1.0, 0.0, 1.0)


def _cells(*parts: tuple[tuple[float, float, float], int]) -> np.ndarray:
    """An N x 3 sRGB picture: each colour repeated its number of cells."""
    return np.concatenate([np.tile(np.asarray(c, dtype=np.float32), (n, 1)) for c, n in parts])


def _chroma(srgb: np.ndarray) -> np.ndarray:
    """OKLCH chroma of each sRGB row."""
    lab = convert(np.asarray(srgb, dtype=np.float32), "srgb", "oklab")
    return np.hypot(lab[:, 1], lab[:, 2])


class _Driver:
    """Pulls one Palette node, stamping each new frame with the clock."""

    def __init__(self, **settings: object) -> None:
        self.node = PaletteNode(PaletteNode.Config(id="pal", **settings))
        self.t = 0.0
        self.pulls = 0

    async def pull(self, data: np.ndarray | None, *, colour: bool = True) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
        """One pull with a new frame of ``data`` (sRGB rows), or none; returns (colors, shares, accent)."""
        if self.pulls:
            self.t += DT
        if data is not None:
            payload = RgbColorPayload(data) if colour else MatrixPayload(data)
            self.node.inputs.input._write(Frame(topic="t", timestamp=self.t, payload=payload))
        await self.node.pull(TickContext(tick=self.pulls, t=self.t, dt=DT if self.pulls else 0.0, wall_time=self.t))
        self.pulls += 1
        colors = self.node.outputs.colors._publish()
        shares = self.node.outputs.shares._publish()
        accent = self.node.outputs.accent._publish()
        assert colors is not None and shares is not None and accent is not None
        assert isinstance(colors.payload, RgbColorPayload) and isinstance(accent.payload, RgbColorPayload)
        return np.asarray(colors.payload), np.asarray(shares.payload), np.asarray(accent.payload)


def _hue_of(srgb: np.ndarray) -> np.ndarray:
    """Which of the six pure hues each row is nearest to, as its index in RAINBOW."""
    return np.argmin(((srgb[:, None, :] - RAINBOW[None, :, :]) ** 2).sum(axis=2), axis=1)


RAINBOW = np.asarray([RED, YELLOW, GREEN, CYAN, BLUE, MAGENTA], dtype=np.float32)


@pytest.mark.asyncio
async def test_rainbow_gives_vivid_slots_ranked_by_share() -> None:
    picture = _cells((CYAN, 10), (RED, 40), (BLUE, 20), (GREEN, 30), (MAGENTA, 15), (YELLOW, 25))
    d = _Driver(count=6, vividness=0.0)
    colors, shares, _ = await d.pull(picture)
    assert colors.shape == (6, 3) and shares.shape == (6, 1)
    assert list(_hue_of(colors)) == [0, 2, 1, 4, 5, 3]  # red, green, yellow, blue, magenta, cyan
    assert shares[:, 0] == pytest.approx(np.array([40, 30, 25, 20, 15, 10]) / 140)
    assert float(shares.sum()) == pytest.approx(1.0)
    assert (_chroma(colors) > 0.14).all()  # pure hues, not washed out


def _hue_deg(srgb: np.ndarray) -> np.ndarray:
    """OKLCH hue of each sRGB row, in degrees 0..360."""
    lab = convert(np.asarray(srgb, dtype=np.float32), "srgb", "oklab")
    return np.degrees(np.arctan2(lab[:, 2], lab[:, 1])) % 360.0


DARK_BLUE = (0.0, 0.0, 0.5)  # OKLCH hue 264, lightness 0.31
LIGHT_BLUE = (0.4, 0.4, 1.0)  # a tint of blue: hue about 275, lightness 0.65
AZURE = (0.0, 0.5, 1.0)  # hue 256
ORANGE = (1.0, 0.5, 0.0)  # hue 53, 24 degrees from red


@pytest.mark.asyncio
async def test_shades_of_one_hue_share_a_slot_and_red_gets_its_own() -> None:
    picture = _cells((DARK_BLUE, 50), (LIGHT_BLUE, 40), (AZURE, 20), (RED, 34))
    colors, shares, _ = await _Driver(count=4, vividness=0.0).pull(picture)
    assert shares[:, 0] == pytest.approx([110 / 144, 34 / 144, 0.0, 0.0])
    assert 250.0 < _hue_deg(colors[:1])[0] < 280.0  # one blue, whatever its lightness
    assert np.allclose(colors[1:], RED, atol=0.02)  # then red, repeated into the empty slots


@pytest.mark.asyncio
async def test_hues_20_degrees_apart_stay_apart() -> None:
    colors, shares, _ = await _Driver(count=4, vividness=0.0).pull(_cells((RED, 80), (ORANGE, 64)))
    assert shares[:, 0] == pytest.approx([80 / 144, 64 / 144, 0.0, 0.0])
    assert np.allclose(colors[0], RED, atol=0.02) and np.allclose(colors[1], ORANGE, atol=0.02)


@pytest.mark.asyncio
async def test_greys_black_and_dark_cells_take_no_slot() -> None:
    very_dark_blue = (0.0, 0.0, 0.12)  # chroma 0.08 but OKLab lightness under 0.15
    picture = _cells(
        ((0.0, 0.0, 0.0), 40), ((0.5, 0.5, 0.5), 30), ((0.45, 0.5, 0.55), 10), (very_dark_blue, 10),
        (BLUE, 30), (ORANGE, 24),
    )
    colors, shares, _ = await _Driver(count=4, vividness=0.0).pull(picture)
    assert shares[:, 0] == pytest.approx([30 / 54, 24 / 54, 0.0, 0.0])  # fractions of the coloured cells
    assert float(shares.sum()) == pytest.approx(1.0)
    assert np.allclose(colors[0], BLUE, atol=0.02)
    assert np.allclose(colors[1:], ORANGE, atol=0.02)


@pytest.mark.asyncio
async def test_min_chroma_sets_which_cells_count_as_grey() -> None:
    bluish_grey = (0.45, 0.5, 0.55)  # chroma 0.025
    picture = _cells((bluish_grey, 100), (RED, 44))
    _, default, _ = await _Driver(count=2, vividness=0.0).pull(picture)
    assert default[:, 0] == pytest.approx([1.0, 0.0])  # under 0.04: grey, left out
    colors, low, _ = await _Driver(count=2, vividness=0.0, min_chroma=0.02).pull(picture)
    assert low[:, 0] == pytest.approx([100 / 144, 44 / 144])
    assert _chroma(colors[:1])[0] == pytest.approx(0.025, abs=0.003)
    for bad in (-0.01, 0.21):
        with pytest.raises(ValueError):
            PaletteNode.Config(id="pal", min_chroma=bad)


@pytest.mark.asyncio
async def test_a_grey_picture_gives_its_mean_colour_with_share_1_then_colour_resumes() -> None:
    greys = _cells(((0.2, 0.2, 0.2), 50), ((0.6, 0.6, 0.6), 50), ((0.02, 0.02, 0.05), 44))
    d = _Driver(count=3, vividness=0.0)
    first, _, _ = await d.pull(_cells((BLUE, 100), (RED, 44)))
    colors, shares, accent = await d.pull(greys)
    assert colors.shape == (3, 3) and shares.shape == (3, 1) and accent.shape == (1, 3)
    assert shares[:, 0] == pytest.approx([1.0, 0.0, 0.0])
    mean = convert(convert(greys, "srgb", "oklab").mean(axis=0, keepdims=True), "oklab", "srgb")
    np.testing.assert_allclose(colors, np.repeat(mean, 3, axis=0), atol=1e-5)
    again, shares, _ = await d.pull(_cells((BLUE, 100), (RED, 44)))
    np.testing.assert_allclose(again, first, atol=1e-5)  # the slots were kept through the grey frame
    assert shares[:, 0] == pytest.approx([100 / 144, 44 / 144, 0.0])


@pytest.mark.asyncio
async def test_vividness_raises_a_colourful_slot_above_a_larger_dull_one() -> None:
    dull_blue = (0.4, 0.45, 0.6)  # chroma about 0.06
    picture = _cells((dull_blue, 80), (RED, 64))
    by_share, _, _ = await _Driver(count=2, vividness=0.0).pull(picture)
    vivid, _, _ = await _Driver(count=2, vividness=1.0).pull(picture)
    assert np.allclose(by_share[0], dull_blue, atol=0.02)  # the dull blue covers more
    assert np.allclose(vivid[0], RED, atol=0.02)  # red's chroma outranks it


@pytest.mark.asyncio
async def test_mostly_blue_picture_ranks_blue_first_and_keeps_the_small_red() -> None:
    picture = _cells((BLUE, 130), (RED, 14))
    colors, shares, _ = await _Driver(count=4).pull(picture)
    assert np.allclose(colors[0], BLUE, atol=0.02)
    assert np.allclose(colors[1], RED, atol=0.02)
    assert shares[:, 0] == pytest.approx([130 / 144, 14 / 144, 0.0, 0.0])
    assert np.allclose(colors[2:], colors[1])  # fewer colours than count: the last real one repeats


@pytest.mark.asyncio
async def test_similar_reds_do_not_grey_out() -> None:
    reds = np.asarray(  # from orange-red to pink-red
        [(1.0, 0.45, 0.0), (1.0, 0.0, 0.0), (1.0, 0.0, 0.5), (0.9, 0.2, 0.0), (0.9, 0.0, 0.3)],
        dtype=np.float32,
    )
    picture = np.tile(reds, (24, 1))
    colors, shares, _ = await _Driver(count=1).pull(picture)
    member = float(_chroma(reds).mean())
    lab = convert(picture, "srgb", "oklab")
    plain = float(np.hypot(*lab[:, 1:].mean(axis=0)))  # what a plain OKLab mean would give
    got = float(_chroma(colors)[0])
    assert shares[0, 0] == pytest.approx(1.0)
    assert got == pytest.approx(member, abs=0.01)
    assert got > plain + 0.005


@pytest.mark.asyncio
async def test_a_tiny_change_does_not_reorder_near_equal_slots() -> None:
    d = _Driver(count=2, vividness=0.0)
    first, _, _ = await d.pull(_cells((BLUE, 74), (RED, 70)))
    assert np.allclose(first[0], BLUE, atol=0.02)
    nudged, shares, _ = await d.pull(_cells((BLUE, 70), (RED, 74)))  # red now 6% ahead
    assert np.allclose(nudged, first, atol=0.02)
    assert shares[:, 0] == pytest.approx([70 / 144, 74 / 144])
    swapped, _, _ = await d.pull(_cells((BLUE, 60), (RED, 84)))  # red 40% ahead
    assert np.allclose(swapped[0], RED, atol=0.02)


@pytest.mark.asyncio
async def test_the_palette_follows_a_moving_picture_slot_by_slot() -> None:
    d = _Driver(count=2, vividness=0.0)
    await d.pull(_cells((BLUE, 100), (RED, 44)))
    shifted, _, _ = await d.pull(_cells(((0.1, 0.1, 1.0), 100), ((1.0, 0.1, 0.0), 44)))
    assert np.allclose(shifted[0], (0.1, 0.1, 1.0), atol=0.02)
    assert np.allclose(shifted[1], (1.0, 0.1, 0.0), atol=0.02)


@pytest.mark.asyncio
async def test_new_colours_fill_empty_slots_on_a_later_frame() -> None:
    d = _Driver(count=3, vividness=0.0)
    _, shares, _ = await d.pull(_cells((BLUE, 144)))
    assert shares[:, 0] == pytest.approx([1.0, 0.0, 0.0])
    colors, shares, _ = await d.pull(_cells((BLUE, 72), (GREEN, 40), (RED, 32)))
    assert list(_hue_of(colors)) == [4, 2, 0]
    assert shares[:, 0] == pytest.approx([72 / 144, 40 / 144, 32 / 144])


@pytest.mark.asyncio
async def test_accent_is_the_most_saturated_cell_that_is_not_dark() -> None:
    dark_blue = (0.0, 0.0, 0.12)  # very saturated, OKLab L under 0.15
    soft_red = (0.8, 0.3, 0.3)
    picture = _cells(((0.5, 0.5, 0.5), 100), (dark_blue, 30), (soft_red, 13), (MAGENTA, 1))
    _, _, accent = await _Driver().pull(picture)
    assert accent.shape == (1, 3)
    assert np.allclose(accent[0], MAGENTA)
    _, _, no_magenta = await _Driver().pull(picture[:-1])
    assert np.allclose(no_magenta[0], soft_red)
    _, _, all_dark = await _Driver().pull(_cells(((0.02, 0.02, 0.02), 10), (dark_blue, 1)))
    assert np.allclose(all_dark[0], dark_blue)


@pytest.mark.asyncio
async def test_a_dark_cell_loses_the_accent_to_a_duller_bright_one() -> None:
    dark_blue = (0.0, 0.0, 0.1)  # OKLab L about 0.1, chroma about 0.07
    pinkish_grey = (0.55, 0.5, 0.5)  # chroma about 0.02, but bright
    picture = _cells(((0.5, 0.5, 0.5), 100), (pinkish_grey, 40), (dark_blue, 4))
    assert _chroma(np.asarray([dark_blue]))[0] > 2 * _chroma(np.asarray([pinkish_grey]))[0]
    _, _, accent = await _Driver().pull(picture)
    assert np.allclose(accent[0], pinkish_grey)


def _random_picture() -> np.ndarray:
    return np.random.default_rng(7).random((144, 3), dtype=np.float32)


@pytest.mark.asyncio
async def test_more_iterations_settle_the_slots_and_warm_start_carries_them_over() -> None:
    picture = _random_picture()
    settled, settled_shares, _ = await _Driver(count=4, iterations=20).pull(picture)
    one_step, _, _ = await _Driver(count=4, iterations=1).pull(picture)
    assert float(np.abs(one_step - settled).max()) > 0.05  # one step is not there yet
    d = _Driver(count=4, iterations=1)
    for _ in range(30):  # the same picture as new frames: each starts from the last slots
        colors, shares, _ = await d.pull(picture)
    def rows(c: np.ndarray, s: np.ndarray) -> np.ndarray:
        """Each slot's colour and share, in a fixed order (the rank order can differ)."""
        both = np.hstack([c, s])
        return both[np.lexsort(both.T[::-1])]

    np.testing.assert_allclose(rows(colors, shares), rows(settled, settled_shares), atol=1e-4)


@pytest.mark.asyncio
async def test_a_re_read_does_not_run_more_steps() -> None:
    d = _Driver(count=4, iterations=1)
    first = await d.pull(_random_picture())
    for _ in range(5):
        again = await d.pull(None)  # the same frame: no new steps toward the settled slots
        for a, b in zip(first, again):
            assert np.array_equal(a, b)


@pytest.mark.asyncio
async def test_out_of_range_and_nan_values_are_clipped() -> None:
    clean = _cells((GREEN, 100), (BLUE, 40), ((0.0, 0.0, 0.0), 4))
    dirty = clean.copy()
    dirty[:100, 1] = 1.7  # brighter than full green
    dirty[100:140, 0] = -0.3
    dirty[140:] = np.nan
    want = await _Driver(count=3).pull(clean, colour=False)
    got = await _Driver(count=3).pull(dirty, colour=False)
    for a, b in zip(want, got):
        np.testing.assert_allclose(a, b, atol=1e-6)


@pytest.mark.asyncio
async def test_a_slot_of_opposite_hues_is_grey() -> None:
    lab = np.asarray([[0.7, 0.08, 0.04]] * 40 + [[0.7, -0.08, -0.04]] * 40, dtype=np.float32)  # chroma 0.09
    for seed in range(3):
        noise = np.random.default_rng(seed).normal(0.0, 0.002, lab.shape).astype(np.float32)
        picture = np.clip(convert(lab + noise, "oklab", "srgb"), 0.0, 1.0)
        colors, _, _ = await _Driver(count=1).pull(picture)
        assert _chroma(colors)[0] < 0.01  # grey, not a vivid colour from what is left of the sum


@pytest.mark.asyncio
async def test_re_reads_write_the_held_result_and_nothing_before_a_frame() -> None:
    d = _Driver()
    await d.node.pull(TickContext(tick=0, t=0.0, dt=0.0, wall_time=0.0))
    assert d.node.outputs.colors._publish() is None
    first = await d.pull(_cells((BLUE, 100), (RED, 44)))
    again = await d.pull(None)  # the input still holds the same frame
    for a, b in zip(first, again):
        assert np.array_equal(a, b)


@pytest.mark.asyncio
async def test_update_config_keeps_the_palette_and_refuses_a_new_count_whole() -> None:
    d = _Driver(count=2, vividness=0.0)
    picture = _cells((BLUE, 74), (RED, 70))
    before, _, _ = await d.pull(picture)
    d.node.update_config(PaletteNode.Config(id="pal", count=2, vividness=0.0, iterations=1))
    after, _, _ = await d.pull(None)
    assert np.array_equal(before, after)
    after, _, _ = await d.pull(_cells((BLUE, 70), (RED, 74)))
    assert np.allclose(after, before, atol=0.02)  # still warm-started, same order
    with pytest.raises(ValueError, match="count"):
        d.node.update_config(PaletteNode.Config(id="pal", count=3, vividness=2.0))
    assert d.node._vividness == 0.0  # refused whole: no other setting applied either
    colors, shares, _ = await d.pull(picture)
    assert colors.shape == (2, 3) and shares.shape == (2, 1)


@pytest.mark.asyncio
async def test_count_goes_up_to_64_and_spare_slots_get_share_0() -> None:
    angles = np.radians(np.arange(16) * 22.5)
    lab = np.column_stack([np.full(16, 0.7), 0.08 * np.cos(angles), 0.08 * np.sin(angles)])  # inside sRGB
    picture = np.repeat(convert(lab.astype(np.float32), "oklab", "srgb"), 9, axis=0)
    colors, shares, _ = await _Driver(count=64, vividness=0.0).pull(picture)
    assert colors.shape == (64, 3) and shares.shape == (64, 1)
    assert shares[:, 0] == pytest.approx([1 / 16] * 16 + [0.0] * 48)  # 16 hues 22.5 degrees apart: one slot each
    assert np.array_equal(colors[16:], np.repeat(colors[15:16], 48, axis=0))
    for bad in (0, 65):
        with pytest.raises(ValueError):
            PaletteNode.Config(id="pal", count=bad)


@pytest.mark.asyncio
async def test_count_64_on_a_picture_of_three_cells() -> None:
    d = _Driver(count=64, vividness=0.0)
    colors, shares, _ = await d.pull(_cells((RED, 1), (BLUE, 1), ((0.5, 0.5, 0.5), 1)))
    assert colors.shape == (64, 3)
    assert shares[:, 0] == pytest.approx([0.5, 0.5] + [0.0] * 62)  # the grey cell takes no part
    assert {int(h) for h in _hue_of(colors[:2])} == {0, 4} and np.allclose(colors[2:], colors[1])
    colors, shares, _ = await d.pull(_cells((GREEN, 2)))  # the next frame: fewer cells than live slots
    assert shares[:, 0] == pytest.approx([1.0] + [0.0] * 63)
    assert np.allclose(colors, GREEN, atol=0.02)


@pytest.mark.asyncio
async def test_a_plain_srgb_matrix_works_and_another_shape_is_refused() -> None:
    colors, shares, _ = await _Driver(count=2).pull(_cells((GREEN, 100), (BLUE, 44)), colour=False)
    assert np.allclose(colors[0], GREEN, atol=0.02)
    assert shares[:, 0] == pytest.approx([100 / 144, 44 / 144])
    with pytest.raises(ValueError, match="N x 3"):
        await _Driver().pull(np.zeros((10, 4), dtype=np.float32), colour=False)


@pytest.mark.asyncio
async def test_other_color_models_are_read_as_their_srgb() -> None:
    oklch = convert(_cells((RED, 100), (BLUE, 44)), "srgb", "oklch")
    d = _Driver(count=2)
    d.node.inputs.input._write(Frame(topic="t", timestamp=0.0, payload=OklchColorPayload(oklch)))
    await d.node.pull(TickContext(tick=0, t=0.0, dt=0.0, wall_time=0.0))
    colors = d.node.outputs.colors._publish()
    assert colors is not None
    assert np.allclose(np.asarray(colors.payload)[0], RED, atol=0.02)


def test_a_pull_of_144_cells_takes_well_under_a_millisecond() -> None:
    rng = np.random.default_rng(1)
    frames = [rng.random((144, 3), dtype=np.float32) for _ in range(50)]
    node = PaletteNode(PaletteNode.Config(id="pal", count=4, iterations=4))

    async def run() -> float:
        start = time.perf_counter()
        for n, data in enumerate(frames * 4):
            node.inputs.input._write(Frame(topic="t", timestamp=float(n), payload=RgbColorPayload(data)))
            await node.pull(TickContext(tick=n, t=n * DT, dt=DT, wall_time=n * DT))
        return (time.perf_counter() - start) / (len(frames) * 4)

    asyncio.run(run())  # warm up
    assert asyncio.run(run()) < 0.0007


def test_the_docstring_example_config_builds() -> None:
    plan = parse_config(
        """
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
    )
    screen = plan.nodes["screen"]
    assert isinstance(screen, PaletteNode)
    assert (screen._count, screen._vividness, screen._iterations, screen._min_chroma) == (4, 1.5, 4, 0.04)
    assert sorted((e.source_port, e.target) for e in plan.adjacency["screen"]) == [
        ("accent", "sparkle"),
        ("colors", "main_colors"),
    ]


def test_the_docs_example_builds_and_its_sparkle_feeds_a_twinkle() -> None:
    docs = (Path(__file__).parents[2] / "docs" / "nodes.md").read_text()
    section = docs.split("### Example: a screen-reactive string", 1)[1]
    example = section.split("```nginx", 1)[1].split("```", 1)[0]
    consumer = "    node TwinkleEffect tw { connect sparkle input; }\n}"
    plan = parse_config(example.rstrip().removesuffix("}") + consumer)
    assert ("color", "tw") in [(e.source_port, e.target) for e in plan.adjacency["sparkle"]]
