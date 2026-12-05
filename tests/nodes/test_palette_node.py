"""Palette: the picture's main hues as slices of the hue wheel, their shares, their rows, brightness, accent."""

from __future__ import annotations

import asyncio
import time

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


def _cells(*parts: tuple[tuple[float, float, float] | np.ndarray, int]) -> np.ndarray:
    """An N x 3 sRGB picture: each colour repeated its number of cells (an array of rows is taken as it is)."""
    out = []
    for colour, n in parts:
        rows = np.asarray(colour, dtype=np.float32).reshape(-1, 3)
        out.append(np.tile(rows, (n, 1)) if rows.shape[0] == 1 else rows)
    return np.concatenate(out)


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


def _lch(lightness: float, chroma: float, hue: np.ndarray | float) -> np.ndarray:
    """sRGB rows (clipped) of OKLCH colours at one lightness and chroma, one per ``hue`` in degrees."""
    h = np.radians(np.atleast_1d(np.asarray(hue, dtype=np.float64)))
    lab = np.column_stack([np.full(h.shape, lightness), chroma * np.cos(h), chroma * np.sin(h)])
    return np.clip(convert(lab.astype(np.float32), "oklab", "srgb"), 0.0, 1.0)


def _saturation(srgb: np.ndarray) -> np.ndarray:
    """OKLCH chroma over OKLab lightness of each sRGB row."""
    lab = _lab(srgb)
    return np.hypot(lab[:, 1], lab[:, 2]) / lab[:, 0]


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
async def test_video_black_and_its_noise_are_off() -> None:
    limited_black = (16 / 255,) * 3  # black in limited-range video: OKLab L 0.173
    for uncounted in ("spread", "off"):
        _, shares, _, _ = await _Driver(count=4, uncounted=uncounted).pull(_cells((limited_black, 130), (RED, 14)))
        assert shares[:, 0] == pytest.approx(np.array([14, 0, 0, 0, 130]) / 144, abs=1e-6)
    rng = np.random.default_rng(0)
    noisy_black = np.clip(10 / 255 + rng.normal(0.0, 3 / 255, (130, 3)), 0.0, 1.0)  # noise of 3/255 round 10/255
    colors, shares, _, _ = await _Driver(count=4).pull(np.vstack([noisy_black, _cells((RED, 14))]))
    assert shares[:, 0] == pytest.approx(np.array([14, 0, 0, 0, 130]) / 144, abs=1e-6)  # no grey or green slot
    assert np.array_equal(colors[1:], np.zeros((4, 3)))


@pytest.mark.asyncio
async def test_a_deep_blue_is_as_lit_as_a_grey_of_the_same_level() -> None:
    # The dark limit is the largest sRGB channel, the same for every hue: deep blue (0, 0, 0.35)
    # has OKLab lightness 0.21, darker than grey 0.2, yet it is as lit as grey 0.35.
    for colour in ((0.0, 0.0, 0.35), (0.35, 0.35, 0.35), (0.35, 0.0, 0.0)):
        colors, shares, level, _ = await _Driver(count=2).pull(_cells((colour, 144)))
        assert shares[:, 0] == pytest.approx([1.0, 0.0, 0.0]), colour
        assert level == pytest.approx(0.35, abs=1e-6)
    _, shares, _, _ = await _Driver(count=2).pull(_cells(((0.0, 0.0, 0.1), 144)))  # under 0.11: dark
    assert shares[:, 0] == pytest.approx([0.0, 0.0, 1.0])


@pytest.mark.asyncio
async def test_a_snowy_picture_is_a_pale_slot_not_off() -> None:
    snow = (0.85, 0.9, 1.0)  # lit, near-white, slightly blue: chroma over lightness about 0.04
    assert _saturation(np.asarray([snow]))[0] < 0.07
    colors, shares, _, _ = await _Driver(count=4).pull(_cells((snow, 120), ((0.95, 0.95, 0.95), 24)))
    assert shares[:, 0] == pytest.approx([1.0, 0.0, 0.0, 0.0, 0.0])
    assert colors[0].max() == pytest.approx(1.0, abs=1e-4)
    assert colors[0].min() > 0.8  # white or pale
    assert colors[0, 2] > colors[0, 0]  # with the snow's blue tint


@pytest.mark.asyncio
async def test_greys_share_one_neutral_slot_and_black_is_off() -> None:
    bluish_grey, very_dark_blue = (0.45, 0.5, 0.55), (0.0, 0.0, 0.09)
    picture = _cells((BLACK, 40), (GREY, 30), (bluish_grey, 10), (very_dark_blue, 10), (BLUE, 30), (RED, 24))
    colors, shares, _, _ = await _Driver(count=4, vividness=0.0).pull(picture)
    # first frame: rows by rank (the greys 40, blue 30, red 24), an unused row, the off row;
    # the very dark blue (largest channel under 0.11) is dark
    assert shares[:, 0] == pytest.approx(np.array([40, 30, 24, 0, 50]) / 144)
    assert colors[0].min() > 0.9  # the greys' mean colour at full brightness: near white
    assert _near(colors[1], BLUE) and _near(colors[2], RED)


@pytest.mark.asyncio
async def test_the_neutral_slot_is_white_or_a_pale_tint_and_never_doubles_a_hue() -> None:
    # Dim blue-grey shadows (OKLab L 0.3, chroma 0.035: as saturated as a dull blue once lit up)
    # beside snow. The shadows are a blue slot; the neutral slot holds only the snow.
    shadows = _lch(0.3, 0.035, 250.0)
    snow = _lch(0.95, 0.02, 250.0)
    colors, shares, _, _ = await _Driver(count=4).pull(_cells((shadows, 60), (snow, 84)))
    assert shares[:2, 0] == pytest.approx([84 / 144, 60 / 144], abs=1e-6)
    assert _saturation(colors[:1])[0] < 0.07  # the neutral slot (snow): pale
    assert _saturation(colors[1:2])[0] == pytest.approx(0.035 / 0.3, rel=0.02)  # the shadows' blue
    # Any neutral cells' mean colour stays under min_saturation once lit up
    tints = _lch(0.5, 0.034, np.arange(0.0, 90.0, 10.0))  # chroma over lightness 0.068, hues 0 to 80
    colors, shares, _, _ = await _Driver(count=1).pull(_cells((tints, 9)))
    assert shares[0, 0] == pytest.approx(1.0) and _saturation(colors[:1])[0] < 0.07


@pytest.mark.asyncio
async def test_min_saturation_sets_which_cells_are_neutral() -> None:
    bluish, pinkish = (0.45, 0.5, 0.55), (0.55, 0.5, 0.48)  # chroma over lightness 0.042 and 0.03
    picture = _cells((bluish, 72), (pinkish, 72))
    _, default, _, _ = await _Driver(count=2).pull(picture)
    assert default[:, 0] == pytest.approx([1.0, 0.0, 0.0])  # both neutral: one slot
    _, low, _, _ = await _Driver(count=2, min_saturation=0.02).pull(picture)
    assert low[:, 0] == pytest.approx([0.5, 0.5, 0.0])  # both coloured: two hues
    for bad in (0.0, 0.019, 0.51):  # under 0.02, grey noise would make coloured slots
        with pytest.raises(ValueError):
            PaletteNode.Config(id="pal", min_saturation=bad)
    rng = np.random.default_rng(5)
    for grey in (64 / 255, 0.5, 0.95):  # noise of one 8-bit step on a grey: neutral even at the minimum
        noisy = np.clip(grey + rng.normal(0.0, 1 / 255, (144, 3)), 0.0, 1.0).astype(np.float32)
        colors, shares, _, _ = await _Driver(count=2, min_saturation=0.02).pull(noisy)
        assert shares[:, 0] == pytest.approx([1.0, 0.0, 0.0]) and _saturation(colors[:1])[0] < 0.02


# --- Which hues make the cut, their slices and their colours --------------------------------------


@pytest.mark.asyncio
async def test_more_hues_than_slots_keeps_the_strongest_and_never_averages_them() -> None:
    picture = _cells((RED, 60), (BLUE, 50), (GREEN, 34))
    colors, shares, _, _ = await _Driver(count=2).pull(picture)
    assert _near(colors[0], RED) and _near(colors[1], BLUE)  # no orange from red and green
    # green is in no slice: not counted, so red and blue share its lights in proportion
    assert shares[:, 0] == pytest.approx([60 / 110, 50 / 110, 0.0])
    _, shares, _, _ = await _Driver(count=2, uncounted="off").pull(picture)
    assert shares[:, 0] == pytest.approx([60 / 144, 50 / 144, 34 / 144])  # or green's part is off


@pytest.mark.asyncio
async def test_neutral_cells_with_no_neutral_slot_are_uncounted_like_any_other() -> None:
    picture = _cells((RED, 80), (GREY, 40), (BLACK, 24))  # count 1: red outscores the greys
    colors, shares, _, _ = await _Driver(count=1).pull(picture)
    assert _near(colors[0], RED)
    assert shares[:, 0] == pytest.approx([120 / 144, 24 / 144])  # spread: red lights the greys' part too
    _, shares, _, _ = await _Driver(count=1, uncounted="off").pull(picture)
    assert shares[:, 0] == pytest.approx([80 / 144, 64 / 144])  # off: the greys' part is off, like black
    _, shares, _, _ = await _Driver(count=2).pull(_cells((RED, 60), (BLUE, 30), (GREY, 30), (BLACK, 24)))
    # count 2: the greys miss the cut and are spread over red and blue in proportion (2:1)
    assert shares[:, 0] == pytest.approx([80 / 144, 40 / 144, 24 / 144])


@pytest.mark.asyncio
async def test_a_hue_outside_every_slice_is_not_counted() -> None:
    other = _lch(0.7, 0.1, 29.0 + 30.0)  # 30 degrees from red: no 22-degree slice holds both
    picture = _cells((RED, 100), (other, 20), (BLACK, 24))
    colors, shares, _, _ = await _Driver(count=1).pull(picture)
    assert _near(colors[0], RED)  # red's colour comes from its own slice only
    assert shares[:, 0] == pytest.approx([120 / 144, 24 / 144])
    _, shares, _, _ = await _Driver(count=1, uncounted="off").pull(picture)
    assert shares[:, 0] == pytest.approx([100 / 144, 44 / 144])
    colors, shares, _, _ = await _Driver(count=1, slice_width=40, uncounted="off").pull(picture)
    assert shares[:, 0] == pytest.approx([120 / 144, 24 / 144])  # a wider slice takes it in
    assert 29.0 < _hue_deg(colors[:1])[0] < 59.0
    for bad in (4, 121):
        with pytest.raises(ValueError):
            PaletteNode.Config(id="pal", slice_width=bad)


@pytest.mark.asyncio
async def test_two_hues_closer_than_a_slice_width_share_one_slice_and_both_count() -> None:
    for gap in (12.0, 15.0, 18.0, 21.0):  # each just outside a slice centred on the other
        picture = _cells(
            (_lch(0.8, 0.15, 100.0), 50), (_lch(0.8, 0.15, 100.0 + gap), 50), (_lch(0.6, 0.15, 250.0), 20), (BLACK, 24)
        )
        for uncounted in ("spread", "off"):
            colors, shares, _, _ = await _Driver(count=4, uncounted=uncounted).pull(picture)
            assert shares[:, 0] == pytest.approx(np.array([100, 20, 0, 0, 24]) / 144, abs=1e-6), (gap, uncounted)
            assert _hue_deg(colors[:1])[0] == pytest.approx(100.0 + gap / 2, abs=1.5)


@pytest.mark.asyncio
async def test_a_slice_is_centred_on_its_hue_so_a_faint_neighbour_joins_it_later() -> None:
    # A lone hue's slice is centred on it, not at one edge, so a faint hue 8 degrees away that
    # shows up later (too small for a slot of its own) falls inside and counts.
    d = _Driver(count=2, smoothing="0ms", uncounted="off")
    await d.pull(_cells((_lch(0.8, 0.15, 100.0), 100), (BLACK, 44)))
    for neighbour in (108.0, 92.0):
        _, shares, _, _ = await d.pull(_cells((_lch(0.8, 0.15, 100.0), 100), (_lch(0.8, 0.15, neighbour), 3), (BLACK, 41)))
        assert shares[:, 0] == pytest.approx([103 / 144, 0.0, 41 / 144], abs=1e-6), neighbour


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
    _, shares, _, _ = await _Driver(count=4, vividness=0.0).pull(picture)
    assert shares[:, 0] == pytest.approx([100 / 140, 40 / 140, 0.0, 0.0, 0.0])  # red is not counted
    _, shares, _, _ = await _Driver(count=4, vividness=0.0, min_coverage=0.02).pull(picture)
    assert shares[:, 0] == pytest.approx([100 / 144, 40 / 144, 4 / 144, 0.0, 0.0])


@pytest.mark.asyncio
async def test_a_lit_picture_with_no_hue_over_the_limit_still_shows_its_best_hue() -> None:
    for uncounted in ("spread", "off"):
        _, shares, _, _ = await _Driver(count=2, uncounted=uncounted).pull(_cells((BLACK, 140), (RED, 4)))
        assert shares[:, 0] == pytest.approx([4 / 144, 0.0, 140 / 144])


@pytest.mark.asyncio
async def test_colours_come_out_at_full_brightness_with_their_hue() -> None:
    dark_red, dark_blue = (0.35, 0.0, 0.0), (0.0, 0.0, 0.4)
    colors, shares, _, _ = await _Driver(count=2).pull(_cells((dark_red, 72), (dark_blue, 72)))
    assert shares[:, 0] == pytest.approx([0.5, 0.5, 0.0])
    np.testing.assert_allclose(sorted(colors[:2].tolist()), sorted([RED, BLUE]), atol=1e-3)
    pastel = (0.6, 0.45, 0.4)  # a dim, soft orange-pink
    colors, _, _, _ = await _Driver(count=1).pull(_cells((pastel, 144)))
    assert colors[0].max() == pytest.approx(1.0, abs=1e-4)
    assert _hue_deg(colors[:1])[0] == pytest.approx(_hue_deg(np.asarray([pastel]))[0], abs=0.5)
    assert _saturation(colors[:1])[0] == pytest.approx(_saturation(np.asarray([pastel]))[0], rel=1e-3)


@pytest.mark.asyncio
async def test_a_sky_of_blue_and_its_pale_tint_is_one_slot() -> None:
    pale = (0.75, 0.75, 1.0)  # OKLCH hue 284, 20 degrees from pure blue's 264
    assert _hue_deg(np.asarray([pale]))[0] - _hue_deg(np.asarray([BLUE]))[0] == pytest.approx(20.2, abs=0.2)
    colors, shares, _, _ = await _Driver(count=4).pull(_cells((BLUE, 72), (pale, 72)))
    assert shares[:, 0] == pytest.approx([1.0, 0.0, 0.0, 0.0, 0.0])
    assert 255.0 < _hue_deg(colors[:1])[0] < 285.0


@pytest.mark.asyncio
async def test_red_and_orange_24_degrees_apart_are_two_slots() -> None:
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
async def test_rainbow_gives_one_vivid_slot_per_hue_in_rank_order() -> None:
    picture = _cells((CYAN, 10), (RED, 40), (BLUE, 20), (GREEN, 30), (MAGENTA, 15), (YELLOW, 25))
    colors, shares, _, _ = await _Driver(count=6, vividness=0.0).pull(picture)
    np.testing.assert_allclose(colors[:6], [RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN], atol=0.02)
    assert shares[:, 0] == pytest.approx(np.array([40, 30, 25, 20, 15, 10, 0]) / 140)


# --- Stability over time -------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_slot_rows_stay_put_when_ranks_change() -> None:
    d = _Driver(count=3)
    first, _, _, _ = await d.hold(_cells((BLUE, 100), (RED, 44)), 1.0)
    assert _near(first[0], BLUE) and _near(first[1], RED)
    later, shares, _, _ = await d.hold(_cells((BLUE, 44), (RED, 100)), 3.0)  # red now leads
    np.testing.assert_allclose(later, first, atol=1e-3)
    assert shares[:, 0] == pytest.approx([44 / 144, 100 / 144, 0.0, 0.0], abs=0.01)


@pytest.mark.asyncio
async def test_a_new_slot_takes_the_row_of_the_one_that_went() -> None:
    d = _Driver(count=3, smoothing="0ms")
    colors, _, _, _ = await d.pull(_cells((RED, 60), (GREEN, 50), (BLUE, 34)))
    assert _near(colors[0], RED) and _near(colors[1], GREEN) and _near(colors[2], BLUE)
    colors, _, _, _ = await d.pull(_cells((RED, 60), (CYAN, 50), (BLUE, 34)))  # green goes, cyan comes
    assert _near(colors[0], RED) and _near(colors[1], CYAN) and _near(colors[2], BLUE)
    colors, _, _, _ = await d.pull(_cells((RED, 60), (BLUE, 34)))  # cyan goes: row 1 is free
    assert np.array_equal(colors[1], np.zeros(3))
    colors, _, _, _ = await d.pull(_cells((RED, 60), (MAGENTA, 34)))  # blue goes, magenta comes
    assert _near(colors[2], MAGENTA) and np.array_equal(colors[1], np.zeros(3))  # blue's row, not row 1


@pytest.mark.asyncio
async def test_a_hue_slot_keeps_its_row_across_the_0_degree_line() -> None:
    def pink_and_green(hue: float) -> np.ndarray:
        return _cells((_lch(0.7, 0.12, hue), 72), (_lch(0.7, 0.12, 150.0), 72))

    d = _Driver(count=2, smoothing="0ms")
    rows = []
    for hue in (6.0, 3.0, 0.0, 357.0, 354.0, 351.0):
        colors, _, _, _ = await d.pull(pink_and_green(hue))
        rows.append(_hue_deg(colors[:2]))
    green = 0 if rows[0][0] == pytest.approx(150.0, abs=3) else 1
    assert all(r[green] == pytest.approx(150.0, abs=3) for r in rows)  # green stays in its row
    assert rows[-1][1 - green] == pytest.approx(351.0, abs=3)  # pink followed the hue past 0, in its row


@pytest.mark.asyncio
async def test_a_hue_family_that_drifts_glides_in_its_row_with_no_snap() -> None:
    # One yellow family: a sub-hue at 100 degrees fades as one at 115 grows over 6 s; blue at 250
    # stays. The yellow slot keeps its row and its colour glides: no frame moves its hue more than
    # half a degree or any share more than 0.005, so no group of lights snaps to a new colour.
    d = _Driver(count=4)
    last = None
    for n in range(240):
        a = round(40 - 30 * n / 240)
        picture = _cells((_lch(0.8, 0.15, 100.0), a), (_lch(0.8, 0.15, 115.0), 50 - a), (_lch(0.6, 0.15, 250.0), 50))
        colors, shares, _, _ = await d.pull(np.vstack([picture, _cells((BLACK, 44))]))
        hues = _hue_deg(colors[:2])
        if last is None:
            yellow = int(np.argmin(np.abs(hues - 104.0)))
        else:
            assert hues[1 - yellow] == pytest.approx(250.0, abs=1.0)  # blue never moves rows
            assert abs(hues[yellow] - last[0][yellow]) < 0.5
            assert float(np.abs(shares - last[1]).max()) < 0.005
        last = (hues, shares)
    assert 108.0 < hues[yellow] < 115.0  # now mostly the 115-degree sub-hue
    assert float(shares[2:4].sum()) == 0.0


@pytest.mark.asyncio
async def test_a_hue_that_moves_is_followed_in_its_row() -> None:
    d = _Driver(count=2, smoothing="0ms")
    rows = []
    for hue in range(100, 160, 3):  # 3 degrees a frame, 60 in all; blue stays
        colors, _, _, _ = await d.pull(_cells((_lch(0.8, 0.15, float(hue)), 72), (_lch(0.6, 0.15, 250.0), 72)))
        rows.append(_hue_deg(colors[:2]))
    moving = 0 if rows[0][0] == pytest.approx(100.0, abs=1.5) else 1
    assert all(r[1 - moving] == pytest.approx(250.0, abs=1.0) for r in rows)
    assert [round(float(r[moving])) for r in rows] == list(range(100, 160, 3))


@pytest.mark.asyncio
async def test_a_static_noisy_gradient_holds_its_slots_still() -> None:
    # A sunset: hue 20 to 90 degrees across the picture, with noise of 2/255 on every frame.
    # Once settled, no share moves more than 0.005 and no slot's hue more than 1 degree a frame.
    rng = np.random.default_rng(2)
    k = np.linspace(0.0, 1.0, 144)
    lab = np.column_stack([0.55 + 0.3 * k, (0.17 - 0.03 * k) * np.cos(np.radians(20 + 70 * k)),
                           (0.17 - 0.03 * k) * np.sin(np.radians(20 + 70 * k))])
    sunset = np.clip(convert(lab.astype(np.float32), "oklab", "srgb"), 0.0, 1.0)
    d = _Driver(count=4)
    last = None
    for n in range(240):
        noisy = np.clip(sunset + rng.normal(0.0, 2 / 255, sunset.shape), 0.0, 1.0).astype(np.float32)
        colors, shares, _, _ = await d.pull(noisy)
        if last is not None and n > 40:
            lit = shares[:-1, 0] > 0
            assert np.array_equal(lit, last[1][:-1, 0] > 0)
            assert float(np.abs(shares - last[1]).max()) < 0.005
            step = np.abs((_hue_deg(colors[:-1][lit]) - _hue_deg(last[0][:-1][lit]) + 180.0) % 360.0 - 180.0)
            assert float(step.max()) < 1.0
        last = (colors, shares)


@pytest.mark.asyncio
async def test_a_cell_hovering_at_min_saturation_does_not_make_shares_jitter() -> None:
    # Four pinkish cells flick between chroma over lightness 0.069 (neutral) and 0.071 (inside red's
    # slice) each frame: 2.8% of the picture moves between two slots. Smoothed, a share moves under 0.005.
    d = _Driver(count=4)
    base = _cells((RED, 40), (BLUE, 40), (GREY, 60))
    last = None
    steps = []
    for n in range(80):
        hover = _cells((_lch(0.7, 0.7 * (0.071 if n % 2 else 0.069), 29.0), 4))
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
        red = [i for i in range(4) if _near(colors[i], RED)]
        rows.append(float(shares[red[0], 0]) if red else 0.0)
    assert all(share > 0.02 for share in rows)  # once shown, red stays down to 2.5%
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
async def test_brightness_undoes_the_lift_to_full_brightness_over_the_lit_cells() -> None:
    for colour in (RED, GREEN, BLUE, YELLOW, (1.0, 1.0, 1.0)):  # a full-brightness screen: full-brightness lights
        colors, _, level, _ = await _Driver(count=2).pull(_cells((colour, 144)))
        assert level == pytest.approx(1.0, abs=1e-6)
        np.testing.assert_allclose(colors[0] * level, colour, atol=1e-3)
    d = _Driver(count=2, smoothing="300ms")
    _, _, level, _ = await d.pull(_cells((GREY, 144)))
    assert level == pytest.approx(0.5, abs=1e-6)  # the lights at the screen's level
    _, _, level, _ = await d.hold(_cells((GREY, 72), (BLACK, 72)), 3.0)
    assert level == pytest.approx(0.5, abs=1e-3)  # half black: half the lights off, not dimmer
    colors, shares, _, _ = await d.pull(_cells((GREY, 72), (BLACK, 72)))
    assert colors[0].min() > 0.99 and shares[-1, 0] == pytest.approx(0.5, abs=1e-3)
    _, _, level, _ = await d.hold(_cells((GREY, 72), ((1.0, 1.0, 1.0), 72)), 3.0)
    assert level == pytest.approx(0.75, abs=1e-3)
    _, _, level, _ = await _Driver(count=2).pull(_cells(((0.0, 0.0, 0.4), 72), ((0.0, 0.0, 0.8), 72)))
    assert level == pytest.approx(0.6, abs=1e-6)
    _, _, level, _ = await _Driver(count=2).pull(_cells((BLACK, 144)))
    assert level == 0.0  # no lit cell


# --- Measurements ---------------------------------------------------------------------------------

_MEASURES = ("dark", "dark_depth", "neutral", "uncounted", "saturation", "hues")


def _measures(node: PaletteNode) -> dict[str, np.ndarray]:
    """The measurement outputs last written, by port name."""
    out = {}
    for name in _MEASURES:
        frame = getattr(node.outputs, name)._publish()
        assert frame is not None and isinstance(frame.payload, MatrixPayload)
        out[name] = np.asarray(frame.payload)
    return out


@pytest.mark.asyncio
async def test_dark_and_dark_depth_say_how_much_of_the_picture_is_dark_and_how_deep() -> None:
    d = _Driver(count=2)
    _, shares, _, _ = await d.pull(_cells(((16 / 255,) * 3, 130), (RED, 14)))  # limited-range video black
    m = _measures(d.node)
    assert m["dark"].shape == (1, 1) and m["dark_depth"].shape == (1, 1)
    assert float(m["dark"][0, 0]) == pytest.approx(130 / 144, abs=1e-6) == float(shares[-1, 0])
    assert float(m["dark_depth"][0, 0]) == pytest.approx(16 / 255, abs=1e-6)
    d = _Driver(count=2)
    await d.pull(_cells((BLACK, 72), ((0.1, 0.0, 0.0), 72)))  # true black and a very dark red
    m = _measures(d.node)
    assert float(m["dark"][0, 0]) == 1.0 and float(m["dark_depth"][0, 0]) == pytest.approx(0.05, abs=1e-6)
    d = _Driver(count=2)
    await d.pull(_cells((RED, 144)))
    m = _measures(d.node)
    assert float(m["dark"][0, 0]) == 0.0 and float(m["dark_depth"][0, 0]) == 0.0  # no dark cell


@pytest.mark.asyncio
async def test_neutral_is_the_lit_neutral_part_of_the_picture() -> None:
    d = _Driver(count=2)
    await d.pull(_cells(((0.85, 0.9, 1.0), 120), ((0.95, 0.95, 0.95), 24)))  # snow
    m = _measures(d.node)
    assert float(m["neutral"][0, 0]) == pytest.approx(1.0, abs=1e-6)
    assert float(m["dark"][0, 0]) == 0.0 and float(m["saturation"][0, 0]) == 0.0
    assert np.array_equal(m["hues"], np.zeros((360, 1)))
    await d.hold(_cells((GREY, 36), (RED, 72), (BLACK, 36)), 3.0)
    assert float(_measures(d.node)["neutral"][0, 0]) == pytest.approx(0.25, abs=1e-3)  # smoothed toward 36 / 144


@pytest.mark.asyncio
async def test_uncounted_is_the_lit_part_with_no_slot_and_squares_with_the_shares() -> None:
    other = _lch(0.7, 0.1, 29.0 + 30.0)  # 30 degrees from red: outside red's slice
    picture = _cells((RED, 100), (other, 20), (BLACK, 24))
    for mode in ("spread", "off"):
        d = _Driver(count=1, uncounted=mode)
        _, shares, _, _ = await d.pull(picture)
        m = _measures(d.node)
        dark, uncounted = float(m["dark"][0, 0]), float(m["uncounted"][0, 0])
        assert uncounted == pytest.approx(20 / 144, abs=1e-6) and dark == pytest.approx(24 / 144, abs=1e-6)
        off = dark + uncounted if mode == "off" else dark  # the off row: dark, plus uncounted with off
        assert float(shares[-1, 0]) == pytest.approx(off, abs=1e-6), mode
        assert float(shares[:-1].sum()) == pytest.approx(1.0 - off, abs=1e-6)
    d = _Driver(count=1)
    await d.pull(_cells((RED, 80), (GREY, 40), (BLACK, 24)))  # the greys miss the cut: uncounted too
    assert float(_measures(d.node)["uncounted"][0, 0]) == pytest.approx(40 / 144, abs=1e-6)
    d = _Driver(count=2)
    await d.pull(_cells((RED, 100), (BLUE, 44)))
    assert float(_measures(d.node)["uncounted"][0, 0]) == 0.0


@pytest.mark.asyncio
async def test_saturation_is_the_coloured_cells_chroma_weighted_mean_saturation() -> None:
    pastel = (0.6, 0.45, 0.4)
    d = _Driver(count=2)
    await d.pull(_cells((pastel, 100), (GREY, 20), (BLACK, 24)))  # greys and black do not count
    assert float(_measures(d.node)["saturation"][0, 0]) == pytest.approx(_saturation(np.asarray([pastel]))[0], rel=1e-4)
    d = _Driver(count=2)
    await d.pull(_cells((RED, 72), (BLUE, 72)))
    sat, c = _saturation(np.asarray([RED, BLUE])), _chroma(np.asarray([RED, BLUE]))
    assert float(_measures(d.node)["saturation"][0, 0]) == pytest.approx(float((sat * c).sum() / c.sum()), rel=1e-4)


@pytest.mark.asyncio
async def test_hues_is_the_chroma_weighted_hue_histogram_summing_to_the_coloured_part() -> None:
    d = _Driver(count=2)
    await d.pull(_cells((RED, 36), (BLUE, 36), (GREY, 36), (BLACK, 36)))
    m = _measures(d.node)
    hues = m["hues"][:, 0]
    assert m["hues"].shape == (360, 1)
    assert float(hues.sum()) == pytest.approx(0.5, abs=1e-6)  # the coloured half of the picture
    assert np.flatnonzero(hues).tolist() == [29, 264]  # row i: hues i to i + 1 degrees
    c = _chroma(np.asarray([RED, BLUE]))
    assert hues[[29, 264]] == pytest.approx(0.5 * c / c.sum(), abs=1e-6)  # weighted by chroma
    total = float(m["dark"][0, 0]) + float(m["neutral"][0, 0]) + float(hues.sum())
    assert total == pytest.approx(1.0, abs=1e-6)


# --- Accent --------------------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_accent_is_the_most_saturated_cell_that_is_not_dark() -> None:
    dark_blue = (0.0, 0.0, 0.09)  # very saturated, largest channel under 0.11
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
    dark_blue = (0.0, 0.0, 0.1)  # largest channel under 0.11, chroma about 0.07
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
    names = ("colors", "shares", "brightness", "accent", *_MEASURES)
    assert all(getattr(d.node.outputs, name)._publish() is None for name in names)
    first = await d.pull(_cells((BLUE, 100), (RED, 44)))
    first_measures = _measures(d.node)
    for _ in range(5):
        again = await d.pull(None)  # the input still holds the same frame
        for a, b in zip(first, again):
            assert np.array_equal(a, b)
        for name, value in _measures(d.node).items():
            assert np.array_equal(value, first_measures[name])
    for picture in (_cells((BLACK, 144)), np.full((144, 3), np.nan, np.float32), _cells((GREY, 144))):
        await d.pull(picture)
        for name, value in _measures(d.node).items():  # fixed sizes, never NaN, in 0..1
            assert value.shape == ((360, 1) if name == "hues" else (1, 1)) and np.isfinite(value).all()
            assert float(value.min()) >= 0.0 and float(value.max()) <= 1.0


@pytest.mark.asyncio
async def test_update_config_keeps_the_state_takes_new_settings_live_and_refuses_a_new_count_whole() -> None:
    d = _Driver(count=2, vividness=0.0)
    picture = _cells((BLUE, 74), (RED, 50), (GREEN, 20))
    before, shares, *_ = await d.pull(picture)
    assert shares[:, 0] == pytest.approx([74 / 124, 50 / 124, 0.0])
    d.node.update_config(PaletteNode.Config(id="pal", count=2, vividness=0.0, smoothing="1s", uncounted="off"))
    after, shares, *_ = await d.pull(None)
    assert np.array_equal(before, after)
    after, shares, *_ = await d.pull(_cells((BLUE, 70), (RED, 54), (GREEN, 20)))
    assert np.allclose(after, before, atol=0.02)  # same slots, same rows
    assert float(shares[-1, 0]) == pytest.approx(20 / 144, abs=1e-3)  # green's part now off
    assert d.node._tau == 1.0
    d.node.update_config(PaletteNode.Config(id="pal", count=2, vividness=0.0, slice_width=120))
    _, shares, *_ = await d.pull(picture)
    assert float(shares[-1, 0]) == 0.0  # a 120-degree slice round red takes green in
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
    np.testing.assert_allclose(sorted(_hue_deg(colors[:16])), np.arange(16) * 22.5, atol=1.0)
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
    assert _near(colors[0], GREEN)  # takes red's row, the nearest hue of the rows freed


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
    )
    screen = plan.nodes["screen"]
    assert isinstance(screen, PaletteNode)
    assert (
        screen._count, screen._vividness, screen._min_saturation, screen._min_coverage, screen._width,
        screen._spread, screen._tau,
    ) == (4, 1.5, 0.07, 0.03, 22, True, 0.3)
    assert sorted((e.source_port, e.target) for e in plan.adjacency["screen"]) == [
        ("accent", "sparkle"),
        ("brightness", "level"),
        ("colors", "main_colors"),
    ]
