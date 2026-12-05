"""HueSlice: a hue table counted over slots, as colours, shares and the uncounted part.

The slots come from ``HueSlots`` (``Pair``, as the shipped Palette wires them) or from a
literal matrix of the same layout (a fixed hue meter).
"""

from __future__ import annotations

import math

import numpy as np
import pytest

from rasl.color import RgbColorPayload
from rasl.color.hue_table import HueTablePayload, measure, slice_rows
from rasl.config.build import parse_config
from rasl.config.document import ConfigError
from rasl.graph.node import TickContext
from rasl.nodes.color import hue_slice
from rasl.nodes.color.hue_histogram import HueHistogramNode
from rasl.nodes.color.hue_slice import HueSliceNode
from rasl.signal import Frame, MatrixPayload
from tests.color.test_hue_table import _cells, _lch
from tests.nodes.test_hue_slots_node import (
    BLACK,
    BLUE,
    EMPTY,
    GREEN,
    GREY,
    HUE,
    NEUTRAL,
    RED,
    Pair,
    _hue_deg,
    _near,
    _saturation,
)

# --- What the picture lights, and what stays off -------------------------------------------------


async def test_a_mostly_black_picture_lights_only_its_coloured_part() -> None:
    colors, shares = await Pair(count=4).pull(_cells((BLACK, 90), (RED, 10)))
    assert colors.shape == (5, 3) and shares.shape == (5, 1)  # count slots, then the off row
    assert shares[:, 0] == pytest.approx([0.1, 0.0, 0.0, 0.0, 0.9])
    assert _near(colors[0], RED) and np.array_equal(colors[1:], np.zeros((4, 3)))  # unused and off rows: black


async def test_video_black_and_its_noise_are_off() -> None:
    limited_black = (16 / 255,) * 3  # black in limited-range video: OKLab L 0.173
    for uncounted in ("spread", "off"):
        _, shares = await Pair(count=4, uncounted=uncounted).pull(_cells((limited_black, 130), (RED, 14)))
        assert shares[:, 0] == pytest.approx(np.array([14, 0, 0, 0, 130]) / 144, abs=1e-6)
    rng = np.random.default_rng(0)
    noisy_black = np.clip(10 / 255 + rng.normal(0.0, 3 / 255, (130, 3)), 0.0, 1.0)  # noise of 3/255 round 10/255
    colors, shares = await Pair(count=4).pull(np.vstack([noisy_black, _cells((RED, 14))]))
    assert shares[:, 0] == pytest.approx(np.array([14, 0, 0, 0, 130]) / 144, abs=1e-6)  # no grey or green slot
    assert np.array_equal(colors[1:], np.zeros((4, 3)))


async def test_a_deep_blue_is_as_lit_as_a_grey_of_the_same_level() -> None:
    # The dark limit is the largest sRGB channel, the same for every hue
    for colour in ((0.0, 0.0, 0.35), (0.35, 0.35, 0.35), (0.35, 0.0, 0.0)):
        _, shares = await Pair(count=2).pull(_cells((colour, 144)))
        assert shares[:, 0] == pytest.approx([1.0, 0.0, 0.0]), colour
    _, shares = await Pair(count=2).pull(_cells(((0.0, 0.0, 0.1), 144)))  # under 0.11: dark
    assert shares[:, 0] == pytest.approx([0.0, 0.0, 1.0])


async def test_a_snowy_picture_is_a_pale_slot_not_off() -> None:
    snow = (0.85, 0.9, 1.0)  # lit, near-white, slightly blue: chroma over lightness about 0.04
    assert _saturation(np.asarray([snow]))[0] < 0.07
    colors, shares = await Pair(count=4).pull(_cells((snow, 120), ((0.95, 0.95, 0.95), 24)))
    assert shares[:, 0] == pytest.approx([1.0, 0.0, 0.0, 0.0, 0.0])
    assert colors[0].max() == pytest.approx(1.0, abs=1e-4)
    assert colors[0].min() > 0.8  # white or pale
    assert colors[0, 2] > colors[0, 0]  # with the snow's blue tint


async def test_greys_share_one_neutral_slot_and_black_is_off() -> None:
    bluish_grey, very_dark_blue = (0.45, 0.5, 0.55), (0.0, 0.0, 0.09)
    picture = _cells((BLACK, 40), (GREY, 30), (bluish_grey, 10), (very_dark_blue, 10), (BLUE, 30), (RED, 24))
    colors, shares = await Pair(count=4, vividness=0.0).pull(picture)
    # first table: rows by rank (the greys 40, blue 30, red 24), an unused row, the off row
    assert shares[:, 0] == pytest.approx(np.array([40, 30, 24, 0, 50]) / 144)
    assert colors[0].min() > 0.9  # the greys' mean colour at full brightness: near white
    assert _near(colors[1], BLUE) and _near(colors[2], RED)


async def test_the_neutral_slot_is_white_or_a_pale_tint_and_never_doubles_a_hue() -> None:
    shadows = _lch(0.3, 0.035, 250.0)
    snow = _lch(0.95, 0.02, 250.0)
    colors, shares = await Pair(count=4).pull(_cells((shadows, 60), (snow, 84)))
    assert shares[:2, 0] == pytest.approx([84 / 144, 60 / 144], abs=1e-6)
    assert _saturation(colors[:1])[0] < 0.07  # the neutral slot (snow): pale
    assert _saturation(colors[1:2])[0] == pytest.approx(0.035 / 0.3, rel=0.02)  # the shadows' blue
    tints = _lch(0.5, 0.034, np.arange(0.0, 90.0, 10.0))  # chroma over lightness 0.068, hues 0 to 80
    colors, shares = await Pair(count=1).pull(_cells((tints, 9)))
    assert shares[0, 0] == pytest.approx(1.0) and _saturation(colors[:1])[0] < 0.07


async def test_min_saturation_of_hue_histogram_sets_which_cells_are_neutral() -> None:
    bluish, pinkish = (0.45, 0.5, 0.55), (0.55, 0.5, 0.48)  # chroma over lightness 0.042 and 0.03
    picture = _cells((bluish, 72), (pinkish, 72))

    async def shares_for(min_saturation: float, data: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
        histogram = HueHistogramNode(HueHistogramNode.Config(id="hist", min_saturation=min_saturation))
        histogram.inputs.input._write(Frame(topic="t", timestamp=0.0, payload=RgbColorPayload(data)))
        await histogram.pull(TickContext(tick=0, t=0.0, dt=0.0, wall_time=0.0))
        d = Pair(count=2)
        table = histogram.outputs.out._publish()
        assert table is not None
        _, shares = await d.pull_table(table)
        return shares, d.out("colors")

    default, _ = await shares_for(0.07, picture)
    assert default[:, 0] == pytest.approx([1.0, 0.0, 0.0])  # both neutral: one slot
    low, _ = await shares_for(0.02, picture)
    assert low[:, 0] == pytest.approx([0.5, 0.5, 0.0])  # both coloured: two hues
    for bad in (0.0, 0.019, 0.51):
        with pytest.raises(ValueError):
            HueHistogramNode.Config(id="hist", min_saturation=bad)
    rng = np.random.default_rng(5)
    for grey in (64 / 255, 0.5, 0.95):  # noise of one 8-bit step on a grey: neutral even at the minimum
        noisy = np.clip(grey + rng.normal(0.0, 1 / 255, (144, 3)), 0.0, 1.0).astype(np.float32)
        shares, lab = await shares_for(0.02, noisy)
        assert shares[:, 0] == pytest.approx([1.0, 0.0, 0.0])
        assert float(np.hypot(lab[0, 1], lab[0, 2]) / lab[0, 0]) < 0.02


async def test_neutral_cells_with_no_neutral_slot_are_uncounted_like_any_other() -> None:
    picture = _cells((RED, 80), (GREY, 40), (BLACK, 24))  # count 1: red outscores the greys
    colors, shares = await Pair(count=1).pull(picture)
    assert _near(colors[0], RED)
    assert shares[:, 0] == pytest.approx([120 / 144, 24 / 144])  # spread: red lights the greys' part too
    _, shares = await Pair(count=1, uncounted="off").pull(picture)
    assert shares[:, 0] == pytest.approx([80 / 144, 64 / 144])  # off: the greys' part is off, like black
    _, shares = await Pair(count=2).pull(_cells((RED, 60), (BLUE, 30), (GREY, 30), (BLACK, 24)))
    assert shares[:, 0] == pytest.approx([80 / 144, 40 / 144, 24 / 144])


# --- The outputs ---------------------------------------------------------------------------------


async def test_colors_are_each_slots_mean_colour_at_its_own_lightness_in_oklab() -> None:
    pastel = (0.6, 0.45, 0.4)
    picture = _cells((pastel, 60), (_lch(0.6, 0.15, 250.0), 30), (GREY, 30), (BLACK, 24))
    d = Pair(count=4, smoothing=0.0, vividness=0.0)
    await d.pull(picture)
    table = measure(picture, 0.07).data.astype(np.float64)
    lab = d.out("colors")
    assert lab.shape == (5, 3)
    assert d.kinds() == [HUE, HUE, NEUTRAL, EMPTY]
    slots = d.out("slots")
    for row in (0, 1):
        inside = table[(int(slots[row, 1]) + np.arange(-11, 11)) % 360].sum(axis=0)
        lm = inside[2] / inside[0]
        s = inside[6] / inside[5]
        h = math.atan2(inside[4], inside[3])
        np.testing.assert_allclose(lab[row], [lm, lm * s * math.cos(h), lm * s * math.sin(h)], atol=1e-6)
    np.testing.assert_allclose(lab[2], table[360, 2:5] / table[360, 0], atol=1e-6)  # the greys' mean
    assert np.array_equal(lab[3:], np.zeros((2, 3)))  # the empty and the off rows
    assert _hue_deg(np.asarray([pastel]))[0] == pytest.approx(math.degrees(math.atan2(lab[0, 2], lab[0, 1])) % 360, abs=0.5)


async def test_uncounted_is_the_lit_part_in_no_slot() -> None:
    other = _lch(0.7, 0.1, 29.0 + 30.0)  # 30 degrees from red: outside red's slice
    for mode in ("spread", "off"):
        d = Pair(count=3, uncounted=mode)
        _, shares = await d.pull(_cells((RED, 100), (other, 4), (GREY, 16), (BLACK, 24)))
        uncounted = d.out("uncounted")
        assert shares.shape == (4, 1) and uncounted.shape == (1, 1)
        assert d.kinds() == [HUE, NEUTRAL, EMPTY]
        assert d.out("slots")[0, 1] == pytest.approx(_hue_deg(np.asarray([RED]))[0], abs=1.0)
        assert float(uncounted[0, 0]) == pytest.approx(4 / 144, abs=1e-6)  # the other hue: in no slice
        off = 24 / 144 + (4 / 144 if mode == "off" else 0.0)
        assert float(shares[-1, 0]) == pytest.approx(off, abs=1e-6), mode
        assert float(shares.sum()) == pytest.approx(1.0, abs=1e-6) and float(shares.min()) >= 0.0
    d = Pair(count=2, smoothing=0.0)
    await d.pull(_cells((RED, 100), (BLUE, 44)))
    assert float(d.out("uncounted")[0, 0]) == pytest.approx(0.0, abs=1e-6)
    await d.pull(_cells((BLACK, 144)))  # all dark: only the off row, and nothing uncounted
    assert d.kinds() == [EMPTY, EMPTY] and d.out("shares")[:, 0] == pytest.approx([0, 0, 1])
    assert float(d.out("uncounted")[0, 0]) == 0.0


# --- Literal slots: a fixed hue meter ------------------------------------------------------------


async def _count(table: HueTablePayload, slots: list[list[float]], uncounted: str = "spread") -> dict[str, np.ndarray]:
    """``table`` counted over literal ``slots`` by a new HueSlice node: each output's value."""
    node = HueSliceNode(HueSliceNode.Config(id="meter", uncounted=uncounted))
    node.inputs.table._write(Frame(topic="t", timestamp=1.0, payload=table))
    node.inputs.slots._write(Frame(topic="m", timestamp=0.0, payload=MatrixPayload(np.asarray(slots, np.float32))))
    await node.pull(TickContext(tick=0, t=0.0, dt=0.0, wall_time=0.0))
    out = {port: getattr(node.outputs, port)._publish() for port in ("colors", "shares", "uncounted")}
    assert all(frame is not None and frame.timestamp == 1.0 for frame in out.values())
    return {port: np.asarray(frame.payload) for port, frame in out.items()}  # type: ignore[union-attr]


async def test_literal_slots_are_a_fixed_hue_meter_with_no_selector() -> None:
    table = measure(_cells((RED, 48), (GREEN, 48), (BLUE, 48)), 0.07)
    out = await _count(table, [[1, 29, 40], [1, 142, 40], [1, 264, 40]])
    assert out["shares"][:, 0] == pytest.approx([1 / 3, 1 / 3, 1 / 3, 0.0], abs=1e-6)
    assert out["colors"].shape == (4, 3) and np.array_equal(out["colors"][3], np.zeros(3))
    for row, colour in enumerate((RED, GREEN, BLUE)):
        assert _hue_deg(np.asarray([colour]))[0] == pytest.approx(
            math.degrees(math.atan2(out["colors"][row, 2], out["colors"][row, 1])) % 360, abs=0.5
        )


@pytest.mark.parametrize("literal", ["[[1], [29], [40]]", "[[1, 29, 40, 5]]"])
def test_slots_of_another_width_are_refused_when_the_config_loads(literal: str) -> None:
    """The port takes rows of 3: a flat 3 x 1 matrix is not regrouped into one slot (that is Reshape's job)."""
    with pytest.raises(ConfigError, match=r"h\.slots takes rows of 3"):
        parse_config(f"graph {{ node literal s matrix {literal}; node HueSlice h {{ connect s slots; }} }}")
    parse_config("graph { node literal s matrix [[1, 29, 40]]; node HueSlice h { connect s slots; } }")


async def test_slots_of_another_width_known_only_at_run_time_raise() -> None:
    node = HueSliceNode(HueSliceNode.Config(id="meter"))
    node.inputs.table._write(Frame(topic="t", timestamp=1.0, payload=measure(_cells((RED, 144)), 0.07)))
    node.inputs.slots._write(Frame(topic="m", timestamp=1.0, payload=MatrixPayload(np.asarray([[1], [29], [40]], np.float32))))
    with pytest.raises(ValueError, match=r"slots are k x 3, got \(3, 1\)"):
        await node.pull(TickContext(tick=0, t=0.0, dt=0.0, wall_time=0.0))


async def test_a_row_that_is_not_a_valid_hue_or_neutral_slot_is_empty() -> None:
    table = measure(_cells((RED, 48), (GREEN, 48), (GREY, 48)), 0.07)
    nan = float("nan")
    # A slice 60 wide round 0 degrees would hold red (hue 29): a NaN centre is no centre, not 0
    for bad in ([1, nan, 22], [1, nan, 60], [7, 10, 22], [7, 29, 22], [1, 29, nan], [1, 29, 0.4], [0, 29, 22], [nan, 29, 22], [1, np.inf, 22]):
        out = await _count(table, [bad, [1, 142, 22]], uncounted="off")
        assert out["shares"][:, 0] == pytest.approx([0.0, 1 / 3, 2 / 3], abs=1e-6), bad
        assert np.array_equal(out["colors"][0], np.zeros(3)), bad
        assert float(out["uncounted"][0, 0]) == pytest.approx(2 / 3, abs=1e-6), bad
    out = await _count(table, [[2, nan, nan], [1.2, 29.0, 22.4]], uncounted="off")  # kinds and widths are rounded
    assert out["shares"][:, 0] == pytest.approx([1 / 3, 1 / 3, 1 / 3], abs=1e-6)


async def test_a_hue_slot_counts_exactly_its_slice_rows_and_overlapping_slots_count_a_cell_in_each() -> None:
    table = measure(_cells((_lch(0.75, 0.12, np.arange(0.5, 360.0, 1.0)), 1)), 0.07)  # one cell per hue row
    for centre, width in ((10.0, 22.0), (359.7, 5.0), (-30.0, 7.0), (100.0, 1.0)):
        out = await _count(table, [[1, centre, width]], uncounted="off")
        assert float(out["shares"][0, 0]) == pytest.approx(slice_rows(centre, width).size / 360, abs=1e-6)
    out = await _count(table, [[1, 100, 40], [1, 110, 40]], uncounted="off")
    assert out["shares"][:2, 0] == pytest.approx([40 / 360, 40 / 360], abs=1e-6)  # the 30 shared rows count in both
    assert float(out["uncounted"][0, 0]) == pytest.approx(1 - 80 / 360, abs=1e-6)  # lit minus all that is counted
    out = await _count(table, [[1, 100, 40], [1, 110, 40]])
    assert out["shares"][:2, 0] == pytest.approx([0.5, 0.5], abs=1e-6)  # spread: shared in proportion
    out = await _count(table, [[1, 200, 22]], uncounted="off")  # a slot that counts cells, its colour lit
    assert out["colors"][0, 0] > 0.5
    nan = float("nan")
    out = await _count(measure(_cells((RED, 10)), 0.07), [[1, 200, 22], [2, nan, nan]])
    assert np.array_equal(out["colors"][:2], np.zeros((2, 3)))  # a slot that counts no cell is black
    assert out["shares"][:, 0] == pytest.approx([0.0, 0.0, 1.0])


async def test_written_every_pull_once_both_inputs_have_a_frame_stamped_with_the_newer_recomputed_only_when_one_changes(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls = []
    real = hue_slice.slice_rows
    monkeypatch.setattr(hue_slice, "slice_rows", lambda c, w: calls.append((c, w)) or real(c, w))
    node = HueSliceNode(HueSliceNode.Config(id="meter"))

    async def pull(n: int) -> dict[str, Frame | None]:
        await node.pull(TickContext(tick=n, t=float(n), dt=0.025, wall_time=float(n)))
        return {port: getattr(node.outputs, port)._publish() for port in ("colors", "shares", "uncounted")}

    table = measure(_cells((RED, 100), (BLUE, 44)), 0.07)
    node.inputs.table._write(Frame(topic="t", timestamp=2.0, payload=table))
    assert all(frame is None for frame in (await pull(0)).values())  # no slots yet
    slots = MatrixPayload(np.asarray([[1, 29, 22], [1, 264, 22]], np.float32))
    node.inputs.slots._write(Frame(topic="m", timestamp=5.0, payload=slots))
    first = await pull(1)
    assert all(frame is not None and frame.timestamp == 5.0 for frame in first.values())  # the slots' frame is newer
    assert len(calls) == 2
    for n in range(2, 6):
        again = await pull(n)
        assert all(frame is not None and frame.timestamp == 5.0 for frame in again.values())
        assert np.array_equal(np.asarray(again["shares"].payload), np.asarray(first["shares"].payload))  # type: ignore[union-attr]
    assert len(calls) == 2  # nothing recomputed
    node.inputs.table._write(Frame(topic="t", timestamp=7.0, payload=measure(_cells((RED, 144)), 0.07)))
    later = await pull(6)
    assert len(calls) == 4 and later["shares"] is not None and later["shares"].timestamp == 7.0
    assert np.asarray(later["shares"].payload)[:, 0] == pytest.approx([1.0, 0.0, 0.0])
    swapped = MatrixPayload(np.asarray([[1, 264, 22], [1, 29, 22]], np.float32))
    node.inputs.slots._write(Frame(topic="m", timestamp=7.5, payload=swapped))  # new slots, the same table
    moved = await pull(7)
    assert len(calls) == 6 and moved["shares"] is not None and moved["shares"].timestamp == 7.5
    assert np.asarray(moved["shares"].payload)[:, 0] == pytest.approx([0.0, 1.0, 0.0])
    node.inputs.table._write(Frame(topic="t", timestamp=8.0, payload=measure(_cells((RED, 100), (GREY, 44)), 0.07)))
    spread = await pull(8)
    assert np.asarray(spread["shares"].payload)[:, 0] == pytest.approx([0.0, 1.0, 0.0])  # type: ignore[union-attr]
    node.update_config(HueSliceNode.Config(id="meter", uncounted="off"))  # a reload takes a new uncounted at once
    off = await pull(9)  # no new frame on either input
    assert off["shares"] is not None and off["shares"].timestamp == 8.0
    assert np.asarray(off["shares"].payload)[:, 0] == pytest.approx([0.0, 100 / 144, 44 / 144])
