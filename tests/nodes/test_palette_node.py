"""Palette: the picture's main hues, their shares of the whole picture, their order, brightness, accent."""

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

RED = (1.0, 0.0, 0.0)  # OKLCH hue 29
GREEN = (0.0, 1.0, 0.0)  # hue 142
BLUE = (0.0, 0.0, 1.0)  # hue 264
YELLOW = (1.0, 1.0, 0.0)
CYAN = (0.0, 1.0, 1.0)
MAGENTA = (1.0, 0.0, 1.0)
BLACK = (0.0, 0.0, 0.0)
GREY = (0.5, 0.5, 0.5)


def _cells(*parts: tuple[tuple[float, float, float], int]) -> np.ndarray:
    """An N x 3 sRGB picture: each colour repeated its number of cells."""
    return np.concatenate([np.tile(np.asarray(c, dtype=np.float32), (n, 1)) for c, n in parts])


def _lab(srgb: np.ndarray) -> np.ndarray:
    return convert(np.asarray(srgb, dtype=np.float32).reshape(-1, 3), "srgb", "oklab")


def _chroma(srgb: np.ndarray) -> np.ndarray:
    """OKLCH chroma of each sRGB row."""
    lab = _lab(srgb)
    return np.hypot(lab[:, 1], lab[:, 2])


def _hue_deg(srgb: np.ndarray) -> np.ndarray:
    """OKLCH hue of each sRGB row, in degrees 0..360."""
    lab = _lab(srgb)
    return np.degrees(np.arctan2(lab[:, 2], lab[:, 1])) % 360.0


class _Driver:
    """Pulls one Palette node, stamping each new frame with the clock."""

    def __init__(self, **settings: object) -> None:
        self.node = PaletteNode(PaletteNode.Config(id="pal", **settings))
        self.t = 0.0
        self.pulls = 0

    async def pull(
        self, data: np.ndarray | None, *, colour: bool = True
    ) -> tuple[np.ndarray, np.ndarray, float, np.ndarray]:
        """One pull with a new frame of ``data`` (sRGB rows), or none; returns (colors, shares, brightness, accent)."""
        if self.pulls:
            self.t += DT
        if data is not None:
            payload = RgbColorPayload(data) if colour else MatrixPayload(data)
            self.node.inputs.input._write(Frame(topic="t", timestamp=self.t, payload=payload))
        await self.node.pull(TickContext(tick=self.pulls, t=self.t, dt=DT if self.pulls else 0.0, wall_time=self.t))
        self.pulls += 1
        out = self.node.outputs
        colors, shares, brightness, accent = (
            out.colors._publish(), out.shares._publish(), out.brightness._publish(), out.accent._publish()
        )
        assert colors is not None and shares is not None and brightness is not None and accent is not None
        assert isinstance(colors.payload, RgbColorPayload) and isinstance(accent.payload, RgbColorPayload)
        level = np.asarray(brightness.payload)
        assert level.shape == (1, 1)
        return np.asarray(colors.payload), np.asarray(shares.payload), float(level[0, 0]), np.asarray(accent.payload)

    async def hold(self, data: np.ndarray, seconds: float) -> tuple[np.ndarray, np.ndarray, float, np.ndarray]:
        """New frames of the same ``data`` for ``seconds``; returns the last pull's outputs."""
        for _ in range(round(seconds / DT)):
            result = await self.pull(data)
        return result


def _near(colors: np.ndarray, target: tuple[float, float, float], atol: float = 0.03) -> bool:
    return bool(np.allclose(colors, target, atol=atol))


# --- What the picture lights, and what stays off -------------------------------------------------


@pytest.mark.asyncio
async def test_a_mostly_black_picture_lights_only_its_coloured_part() -> None:
    colors, shares, _, _ = await _Driver(count=4).pull(_cells((BLACK, 90), (RED, 10)))
    assert colors.shape == (5, 3) and shares.shape == (5, 1)  # count slots, then the off row
    assert shares[:, 0] == pytest.approx([0.1, 0.0, 0.0, 0.0, 0.9])
    assert _near(colors[0], RED) and np.array_equal(colors[1:], np.zeros((4, 3)))  # unused and off rows: black


@pytest.mark.asyncio
async def test_a_snowy_picture_is_a_pale_slot_not_off() -> None:
    snow = (0.85, 0.9, 1.0)  # lit, near-white, slightly blue: OKLCH chroma about 0.03
    assert _chroma(np.asarray([snow]))[0] < 0.04
    colors, shares, _, _ = await _Driver(count=4).pull(_cells((snow, 120), ((0.95, 0.95, 0.95), 24)))
    assert shares[:, 0] == pytest.approx([1.0, 0.0, 0.0, 0.0, 0.0])
    assert colors[0].max() == pytest.approx(1.0, abs=1e-4)
    assert colors[0].min() > 0.8  # white or pale
    assert colors[0, 2] > colors[0, 0]  # with the snow's blue tint


@pytest.mark.asyncio
async def test_greys_share_one_neutral_slot_after_the_hues_and_black_is_off() -> None:
    picture = _cells((BLACK, 40), (GREY, 30), ((0.45, 0.5, 0.55), 10), ((0.0, 0.0, 0.12), 10), (BLUE, 30), (RED, 24))
    colors, shares, _, _ = await _Driver(count=4, vividness=0.0).pull(picture)
    # hues around the wheel (red 29, blue 264), then the neutral slot, an unused row, the off row;
    # the very dark blue (OKLab L under 0.15) is dark
    assert shares[:, 0] == pytest.approx(np.array([24, 30, 40, 0, 50]) / 144)
    assert _near(colors[0], RED) and _near(colors[1], BLUE)
    assert colors[2].min() > 0.9  # the greys' mean colour at full brightness: near white


@pytest.mark.asyncio
async def test_min_chroma_sets_which_cells_are_neutral() -> None:
    bluish, pinkish = (0.45, 0.5, 0.55), (0.55, 0.5, 0.48)  # chroma about 0.025, opposite hues
    picture = _cells((bluish, 72), (pinkish, 72))
    _, default, _, _ = await _Driver(count=2).pull(picture)
    assert default[:, 0] == pytest.approx([1.0, 0.0, 0.0])  # both neutral: one slot
    _, low, _, _ = await _Driver(count=2, min_chroma=0.02).pull(picture)
    assert low[:, 0] == pytest.approx([0.5, 0.5, 0.0])  # both coloured: two hues
    for bad in (-0.01, 0.21):
        with pytest.raises(ValueError):
            PaletteNode.Config(id="pal", min_chroma=bad)


# --- Which hues make the cut, and their colours --------------------------------------------------


@pytest.mark.asyncio
async def test_more_hues_than_slots_keeps_the_strongest_and_never_averages_them() -> None:
    colors, shares, _, _ = await _Driver(count=2).pull(_cells((RED, 60), (BLUE, 50), (GREEN, 34)))
    assert _near(colors[0], RED) and _near(colors[1], BLUE)  # no orange from red and green
    # green missed the cut: its cells count to the nearer hue (red, 113 degrees off; blue is 122)
    assert shares[:, 0] == pytest.approx([94 / 144, 50 / 144, 0.0])


@pytest.mark.asyncio
async def test_one_coloured_cell_among_greys_takes_no_slot_and_nothing_flips() -> None:
    d = _Driver(count=4)
    rng = np.random.default_rng(3)
    seen = []
    for n in range(60):
        picture = _cells((GREY, 143), (RED if n % 2 else BLUE, 1))
        picture = np.clip(picture + rng.normal(0.0, 1 / 255, picture.shape).astype(np.float32), 0.0, 1.0)
        colors, shares, _, _ = await d.pull(picture)
        assert shares[:, 0] == pytest.approx([1.0, 0.0, 0.0, 0.0, 0.0], abs=1e-6)
        seen.append(colors[0])
    assert float(np.ptp(np.asarray(seen), axis=0).max()) < 0.01  # the one slot holds its colour


@pytest.mark.asyncio
async def test_a_hue_needs_min_coverage_of_the_whole_picture() -> None:
    picture = _cells((GREY, 100), (BLUE, 40), (RED, 4))  # red: 2.8% of the picture
    _, shares, _, _ = await _Driver(count=4).pull(picture)
    assert shares[:, 0] == pytest.approx([44 / 144, 100 / 144, 0.0, 0.0, 0.0])  # red's cells count to blue
    _, shares, _, _ = await _Driver(count=4, min_coverage=0.02).pull(picture)
    assert shares[:, 0] == pytest.approx([4 / 144, 40 / 144, 100 / 144, 0.0, 0.0])


@pytest.mark.asyncio
async def test_a_lit_picture_with_no_hue_over_the_limit_still_shows_its_best_hue() -> None:
    _, shares, _, _ = await _Driver(count=2).pull(_cells((BLACK, 140), (RED, 4)))
    assert shares[:, 0] == pytest.approx([4 / 144, 0.0, 140 / 144])


@pytest.mark.asyncio
async def test_colours_come_out_at_full_brightness_with_their_hue() -> None:
    dark_red, dark_blue = (0.35, 0.0, 0.0), (0.0, 0.0, 0.4)
    colors, shares, _, _ = await _Driver(count=2).pull(_cells((dark_red, 72), (dark_blue, 72)))
    assert shares[:, 0] == pytest.approx([0.5, 0.5, 0.0])
    np.testing.assert_allclose(colors[:2], [RED, BLUE], atol=1e-3)
    pastel = (0.6, 0.45, 0.4)  # a dim, soft orange-pink
    colors, _, _, _ = await _Driver(count=1).pull(_cells((pastel, 144)))
    assert colors[0].max() == pytest.approx(1.0, abs=1e-4)
    assert _hue_deg(colors[:1])[0] == pytest.approx(_hue_deg(np.asarray([pastel]))[0], abs=0.5)
    lab_in, lab_out = _lab(np.asarray([pastel]))[0], _lab(colors[:1])[0]  # same chroma to lightness ratio
    assert np.hypot(*lab_out[1:]) / lab_out[0] == pytest.approx(np.hypot(*lab_in[1:]) / lab_in[0], rel=1e-3)


@pytest.mark.asyncio
async def test_shades_of_one_hue_share_a_slot_and_red_gets_its_own() -> None:
    dark_blue, light_blue, azure = (0.0, 0.0, 0.5), (0.4, 0.4, 1.0), (0.0, 0.5, 1.0)
    colors, shares, _, _ = await _Driver(count=4, vividness=0.0).pull(
        _cells((dark_blue, 50), (light_blue, 40), (azure, 20), (RED, 34))
    )
    assert shares[:, 0] == pytest.approx([34 / 144, 110 / 144, 0.0, 0.0, 0.0])
    assert _near(colors[0], RED) and 250.0 < _hue_deg(colors[1:2])[0] < 280.0


@pytest.mark.asyncio
async def test_hues_20_degrees_apart_stay_apart() -> None:
    orange = (1.0, 0.5, 0.0)  # hue 53, 24 degrees from red
    colors, shares, _, _ = await _Driver(count=4).pull(_cells((RED, 80), (orange, 64)))
    assert shares[:, 0] == pytest.approx([80 / 144, 64 / 144, 0.0, 0.0, 0.0])
    assert _near(colors[0], RED) and _near(colors[1], orange)


@pytest.mark.asyncio
async def test_vividness_lets_a_colourful_hue_beat_a_larger_dull_one_for_the_slot() -> None:
    dull_blue = (0.4, 0.45, 0.6)  # chroma about 0.06
    picture = _cells((dull_blue, 80), (RED, 64))
    by_cover, shares, _, _ = await _Driver(count=1, vividness=0.0).pull(picture)
    vivid, _, _, _ = await _Driver(count=1, vividness=1.0).pull(picture)
    assert 260.0 < _hue_deg(by_cover[:1])[0] < 280.0  # the dull blue (hue 270) covers more
    assert _near(vivid[0], RED)  # red's chroma outranks it
    assert shares[:, 0] == pytest.approx([1.0, 0.0])  # the one slot lights every lit cell


@pytest.mark.asyncio
async def test_rainbow_gives_one_vivid_slot_per_hue_in_wheel_order() -> None:
    picture = _cells((CYAN, 10), (RED, 40), (BLUE, 20), (GREEN, 30), (MAGENTA, 15), (YELLOW, 25))
    colors, shares, _, _ = await _Driver(count=6, vividness=0.0).pull(picture)
    np.testing.assert_allclose(colors[:6], [RED, YELLOW, GREEN, CYAN, BLUE, MAGENTA], atol=0.02)
    assert shares[:, 0] == pytest.approx(np.array([40, 25, 30, 10, 20, 15, 0]) / 140)


# --- Stability over time -------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_slot_order_stays_put_when_ranks_change() -> None:
    d = _Driver(count=3)
    first, _, _, _ = await d.hold(_cells((BLUE, 100), (RED, 44)), 1.0)
    assert _near(first[0], RED) and _near(first[1], BLUE)
    later, shares, _, _ = await d.hold(_cells((BLUE, 44), (RED, 100)), 3.0)  # red now leads
    np.testing.assert_allclose(later, first, atol=1e-3)
    assert shares[:, 0] == pytest.approx([100 / 144, 44 / 144, 0.0, 0.0], abs=0.01)


@pytest.mark.asyncio
async def test_a_hue_slot_keeps_its_row_across_the_0_degree_line() -> None:
    def pink_and_green(hue: float) -> np.ndarray:
        lch = np.asarray([[0.7, 0.12, np.radians(hue)], [0.7, 0.12, np.radians(150.0)]])
        lab = np.column_stack([lch[:, 0], lch[:, 1] * np.cos(lch[:, 2]), lch[:, 1] * np.sin(lch[:, 2])])
        return np.repeat(np.clip(convert(lab.astype(np.float32), "oklab", "srgb"), 0, 1), 72, axis=0)

    d = _Driver(count=2, smoothing="0ms")
    rows = []
    for hue in (6.0, 3.0, 0.0, 357.0, 354.0, 351.0):
        colors, _, _, _ = await d.pull(pink_and_green(hue))
        rows.append(_hue_deg(colors[:2]))
    assert all(r[1] == pytest.approx(150.0, abs=3) for r in rows)  # green stays in row 1
    assert rows[-1][0] == pytest.approx(351.0, abs=3)  # pink followed the hue past 0, still in row 0


@pytest.mark.asyncio
async def test_a_cell_hovering_at_min_chroma_does_not_make_shares_jitter() -> None:
    # Four pinkish cells flick between chroma 0.039 (neutral) and 0.041 (red's window) each frame:
    # 2.8% of the picture moves between two slots every frame. Smoothed, a share moves under 0.005.
    def pinkish(chroma: float) -> np.ndarray:
        lab = np.asarray([[0.7, chroma * np.cos(np.radians(29)), chroma * np.sin(np.radians(29))]], np.float32)
        return convert(lab, "oklab", "srgb")

    d = _Driver(count=4)
    base = _cells((RED, 40), (BLUE, 40), (GREY, 60))
    last = None
    steps = []
    for n in range(80):
        hover = np.repeat(pinkish(0.041 if n % 2 else 0.039), 4, axis=0)
        _, shares, _, _ = await d.pull(np.vstack([base, hover]))
        if last is not None and n > 40:
            steps.append(float(np.abs(shares - last).max()))
        last = shares
    assert max(steps) < 0.005


@pytest.mark.asyncio
async def test_a_hue_at_the_coverage_limit_or_a_near_tie_does_not_come_and_go() -> None:
    d = _Driver(count=4)
    rows = []
    for red_cells in (5, 4, 5, 4, 5, 4):  # red: 3.5%, then 2.8% of the picture, a second each
        colors, shares, _, _ = await d.hold(_cells((GREY, 100), (BLUE, 44 - red_cells), (RED, red_cells)), 1.0)
        rows.append((_near(colors[0], RED), float(shares[0, 0])))
    assert all(is_red and share > 0.02 for is_red, share in rows)  # once shown, red stays down to 2.5%
    d = _Driver(count=1)
    for blue_cells in (74, 70, 74, 70):  # blue and red within 6% of each other, the lead changing
        colors, _, _, _ = await d.hold(_cells((BLUE, blue_cells), (RED, 144 - blue_cells)), 1.0)
        assert 250.0 < _hue_deg(colors[:1])[0] < 280.0  # blue, shown first, keeps the one slot


@pytest.mark.asyncio
async def test_a_one_frame_flash_barely_shows() -> None:
    d = _Driver(count=2)
    await d.hold(_cells((BLUE, 144)), 1.0)
    colors, shares, _, _ = await d.pull(_cells((RED, 144)))  # one frame of red over the whole picture
    assert _near(colors[0], BLUE) and shares[0, 0] > 0.9  # blue keeps its row and nine tenths of the lights
    assert shares[1, 0] < 0.1  # red: under a tenth, for that frame
    colors, shares, _, _ = await d.hold(_cells((BLUE, 144)), 1.0)
    assert _near(colors[0], BLUE) and shares[0, 0] == pytest.approx(1.0, abs=0.01)


@pytest.mark.asyncio
async def test_a_scene_cut_shows_the_new_hues_within_the_smoothing_time() -> None:
    a = _cells((GREEN, 144))
    new = _cells((RED, 72), (BLUE, 72))
    for through_black in (True, False):
        d = _Driver(count=2, smoothing="300ms")
        await d.hold(a, 2.0)
        periods = 1.0
        if through_black:
            await d.hold(_cells((BLACK, 144)), 0.2)  # a short black gap
        else:
            periods = 2.0  # straight from green: green must fade, the new hues must grow
        colors, shares, _, _ = await d.hold(new, 0.3 * periods)
        hues = sorted(_hue_deg(colors[:2]).round())
        assert hues == pytest.approx([29.0, 264.0], abs=2), through_black  # red and blue, no green left
        settled = colors
        for _ in range(40):  # and the rows do not swap afterwards
            colors, shares, _, _ = await d.pull(new)
            np.testing.assert_allclose(colors, settled, atol=0.02)
        assert shares[:, 0] == pytest.approx([0.5, 0.5, 0.0], abs=0.01)


@pytest.mark.asyncio
async def test_smoothing_follows_time_not_the_frame_rate() -> None:
    picture_a, picture_b = _cells((BLUE, 144)), _cells((BLUE, 72), (BLACK, 72))
    results = []
    for frame_every in (1, 3):  # a new frame on every pull, or on every third
        d = _Driver(count=1, smoothing="300ms")
        await d.pull(picture_a)
        for n in range(12):  # 0.3 s
            _, shares, _, _ = await d.pull(picture_b if n % frame_every == frame_every - 1 else None)
        results.append(float(shares[-1, 0]))
    assert results[0] == pytest.approx(0.5 * (1 - np.exp(-1.0)), abs=1e-3)  # 63% of the way after one period
    assert results[1] == pytest.approx(results[0], abs=1e-3)


# --- Brightness ----------------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_brightness_is_the_mean_lightness_of_all_cells() -> None:
    d = _Driver(count=2, smoothing="300ms")
    _, _, level, _ = await d.pull(_cells((GREY, 144)))
    assert level == pytest.approx(float(_lab(np.asarray([GREY]))[0, 0]), abs=1e-4)  # mid grey: about 0.6
    _, _, level, _ = await d.pull(_cells((GREY, 72), (BLACK, 72)))  # half black, one tick later
    assert level < 0.6 and level > 0.5
    _, _, level, _ = await d.hold(_cells((GREY, 72), (BLACK, 72)), 3.0)
    assert level == pytest.approx(float(_lab(np.asarray([GREY]))[0, 0]) / 2, abs=1e-3)
    colors, _, _, _ = await d.pull(_cells((GREY, 72), (BLACK, 72)))
    assert colors[0].min() > 0.99  # the colour itself stays at full brightness


# --- Accent --------------------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_accent_is_the_most_saturated_cell_that_is_not_dark() -> None:
    dark_blue = (0.0, 0.0, 0.12)  # very saturated, OKLab L under 0.15
    soft_red = (0.8, 0.3, 0.3)
    picture = _cells((GREY, 100), (dark_blue, 30), (soft_red, 13), (MAGENTA, 1))
    *_, accent = await _Driver().pull(picture)
    assert accent.shape == (1, 3)
    assert np.allclose(accent[0], MAGENTA)
    *_, no_magenta = await _Driver().pull(picture[:-1])
    assert np.allclose(no_magenta[0], soft_red)
    *_, all_dark = await _Driver().pull(_cells(((0.02, 0.02, 0.02), 10), (dark_blue, 1)))
    assert np.allclose(all_dark[0], dark_blue)


@pytest.mark.asyncio
async def test_a_dark_cell_loses_the_accent_to_a_duller_bright_one() -> None:
    dark_blue = (0.0, 0.0, 0.1)  # OKLab L about 0.1, chroma about 0.07
    pinkish_grey = (0.55, 0.5, 0.5)  # chroma about 0.02, but bright
    picture = _cells((GREY, 100), (pinkish_grey, 40), (dark_blue, 4))
    assert _chroma(np.asarray([dark_blue]))[0] > 2 * _chroma(np.asarray([pinkish_grey]))[0]
    *_, accent = await _Driver().pull(picture)
    assert np.allclose(accent[0], pinkish_grey)


# --- Input, re-reads, config ---------------------------------------------------------------------


@pytest.mark.asyncio
async def test_out_of_range_and_nan_values_are_clipped() -> None:
    clean = _cells((GREEN, 100), (BLUE, 40), (BLACK, 4))
    dirty = clean.copy()
    dirty[:100, 1] = 1.7  # brighter than full green
    dirty[100:140, 0] = -0.3
    dirty[140:] = np.nan
    want = await _Driver(count=3).pull(clean, colour=False)
    got = await _Driver(count=3).pull(dirty, colour=False)
    for a, b in zip(want, got):
        np.testing.assert_allclose(a, b, atol=1e-6)


@pytest.mark.asyncio
async def test_re_reads_write_the_held_result_and_nothing_before_a_frame() -> None:
    d = _Driver()
    await d.node.pull(TickContext(tick=0, t=0.0, dt=0.0, wall_time=0.0))
    assert d.node.outputs.colors._publish() is None
    assert d.node.outputs.brightness._publish() is None
    first = await d.pull(_cells((BLUE, 100), (RED, 44)))
    for _ in range(5):
        again = await d.pull(None)  # the input still holds the same frame
        for a, b in zip(first, again):
            assert np.array_equal(a, b)


@pytest.mark.asyncio
async def test_update_config_keeps_the_state_and_refuses_a_new_count_whole() -> None:
    d = _Driver(count=2, vividness=0.0)
    picture = _cells((BLUE, 74), (RED, 70))
    before, *_ = await d.pull(picture)
    d.node.update_config(PaletteNode.Config(id="pal", count=2, vividness=0.0, smoothing="1s"))
    after, *_ = await d.pull(None)
    assert np.array_equal(before, after)
    after, *_ = await d.pull(_cells((BLUE, 70), (RED, 74)))
    assert np.allclose(after, before, atol=0.02)  # same slots, same rows
    assert d.node._tau == 1.0
    with pytest.raises(ValueError, match="count"):
        d.node.update_config(PaletteNode.Config(id="pal", count=3, vividness=2.0))
    assert d.node._vividness == 0.0  # refused whole: no other setting applied either
    colors, shares, *_ = await d.pull(picture)
    assert colors.shape == (3, 3) and shares.shape == (3, 1)


@pytest.mark.asyncio
async def test_count_goes_up_to_64_and_unused_rows_get_share_0() -> None:
    angles = np.radians(np.arange(16) * 22.5)
    lab = np.column_stack([np.full(16, 0.7), 0.08 * np.cos(angles), 0.08 * np.sin(angles)])  # inside sRGB
    picture = np.repeat(convert(lab.astype(np.float32), "oklab", "srgb"), 9, axis=0)
    colors, shares, _, _ = await _Driver(count=64, vividness=0.0).pull(picture)
    assert colors.shape == (65, 3) and shares.shape == (65, 1)
    assert shares[:, 0] == pytest.approx([1 / 16] * 16 + [0.0] * 49)  # 16 hues 22.5 degrees apart: one slot each
    np.testing.assert_allclose(_hue_deg(colors[:16]), np.arange(16) * 22.5, atol=1.0)  # in wheel order
    assert np.array_equal(colors[16:], np.zeros((49, 3)))
    for bad in (0, 65):
        with pytest.raises(ValueError):
            PaletteNode.Config(id="pal", count=bad)


@pytest.mark.asyncio
async def test_count_64_on_a_picture_of_three_cells() -> None:
    d = _Driver(count=64, vividness=0.0, smoothing="0ms")
    colors, shares, _, _ = await d.pull(_cells((RED, 1), (BLUE, 1), (GREY, 1)))
    assert shares[:3, 0] == pytest.approx([1 / 3] * 3) and float(shares[3:].sum()) == 0.0
    assert _near(colors[0], RED) and _near(colors[1], BLUE) and colors[2].min() > 0.99
    colors, shares, _, _ = await d.pull(_cells((GREEN, 2)))
    assert shares[:, 0] == pytest.approx([1.0] + [0.0] * 64)
    assert _near(colors[0], GREEN)


@pytest.mark.asyncio
async def test_a_plain_srgb_matrix_works_and_another_shape_is_refused() -> None:
    colors, shares, _, _ = await _Driver(count=2).pull(_cells((GREEN, 100), (BLUE, 44)), colour=False)
    assert _near(colors[0], GREEN)
    assert shares[:, 0] == pytest.approx([100 / 144, 44 / 144, 0.0])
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
    assert _near(np.asarray(colors.payload)[0], RED)


def test_a_pull_of_144_cells_takes_well_under_a_millisecond() -> None:
    rng = np.random.default_rng(1)
    frames = [rng.random((144, 3), dtype=np.float32) for _ in range(50)]

    async def run(count: int) -> float:
        node = PaletteNode(PaletteNode.Config(id="pal", count=count))
        start = time.perf_counter()
        for n, data in enumerate(frames * 4):
            node.inputs.input._write(Frame(topic="t", timestamp=float(n), payload=RgbColorPayload(data)))
            await node.pull(TickContext(tick=n, t=n * DT, dt=DT, wall_time=n * DT))
        return (time.perf_counter() - start) / (len(frames) * 4)

    asyncio.run(run(4))  # warm up
    assert asyncio.run(run(4)) < 0.0007
    assert asyncio.run(run(64)) < 0.0015


def test_the_docstring_example_config_builds() -> None:
    plan = parse_config(
        """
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
    )
    screen = plan.nodes["screen"]
    assert isinstance(screen, PaletteNode)
    assert (screen._count, screen._vividness, screen._min_chroma, screen._min_coverage, screen._tau) == (
        4, 1.5, 0.04, 0.03, 0.3,
    )
    assert sorted((e.source_port, e.target) for e in plan.adjacency["screen"]) == [
        ("accent", "sparkle"),
        ("brightness", "level"),
        ("colors", "main_colors"),
    ]


def test_the_docs_example_builds_with_shuffled_bands_dimmed_by_brightness() -> None:
    docs = (Path(__file__).parents[2] / "docs" / "nodes.md").read_text()
    section = docs.split("### Example: a screen-reactive string", 1)[1]
    example = section.split("```nginx", 1)[1].split("```", 1)[0]
    consumer = "    node TwinkleEffect tw { connect sparkle input; }\n}"
    plan = parse_config(example.rstrip().removesuffix("}") + consumer)
    assert ("color", "tw") in [(e.source_port, e.target) for e in plan.adjacency["sparkle"]]
    edges = {(src, e.source_port, e.target) for src, out in plan.adjacency.items() for e in out}
    assert ("screen", "brightness", "lit_level") in edges
    assert ("stripes", "out", "shuffle") in edges and ("shuffle", "out", "lit_level") in edges
