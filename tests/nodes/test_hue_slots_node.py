"""HueSlots: which slices of the hue wheel (and whether the neutral cells) a hue table's main colours take.

The decisions are read through the nodes of the ``HueSlice`` graph type (colours and shares,
``Pair``, wired as ``rasl:palette`` wires them), as the shipped Palette reads them. The tables come from ``measure``; where a test needs pictures smoothed
over time, an exponential average of the tables (what Smooth makes of them) stands in for
smoothing. Colours are checked at full brightness, through a Lift node, as the shipped
graph shows them.
"""

from __future__ import annotations

import asyncio
import math
import time

import numpy as np
import pytest

from rasl.color import OklabColorPayload, RgbColorPayload, convert
from rasl.color.hue_table import DARK_ROW, HueTablePayload, measure
from rasl.graph.node import TickContext
from rasl.nodes.color.hue_color import HueColorNode
from rasl.nodes.color.hue_histogram import HueHistogramNode
from rasl.nodes.color.hue_slots import HueSlotsNode
from rasl.nodes.color.lift import LiftNode
from rasl.nodes.effects.pad_rows import PadRowsNode
from rasl.nodes.effects.select_columns import SelectColumnsNode
from rasl.nodes.effects.shares import SharesNode
from rasl.nodes.effects.slot_sum import SlotSumNode
from rasl.signal import Frame, MatrixPayload
from rasl.signal.bins import SlotKind
from tests.color.test_hue_table import _cells, _lch

DT = 0.025

RED = (1.0, 0.0, 0.0)  # OKLCH hue 29
GREEN = (0.0, 1.0, 0.0)  # hue 142
BLUE = (0.0, 0.0, 1.0)  # hue 264
YELLOW = (1.0, 1.0, 0.0)
CYAN = (0.0, 1.0, 1.0)
MAGENTA = (1.0, 0.0, 1.0)
BLACK = (0.0, 0.0, 0.0)
GREY = (0.5, 0.5, 0.5)

HUE, NEUTRAL, EMPTY = SlotKind.RANGE, SlotKind.EXTRA, SlotKind.EMPTY


def _lab(srgb: np.ndarray) -> np.ndarray:
    return convert(np.asarray(srgb, dtype=np.float32).reshape(-1, 3), "srgb", "oklab")


def _hue_deg(srgb: np.ndarray) -> np.ndarray:
    """OKLCH hue of each sRGB row, in degrees 0..360."""
    lab = _lab(srgb)
    return np.degrees(np.arctan2(lab[:, 2], lab[:, 1])) % 360.0


def _saturation(srgb: np.ndarray) -> np.ndarray:
    """OKLCH chroma over OKLab lightness of each sRGB row."""
    lab = _lab(srgb)
    return np.hypot(lab[:, 1], lab[:, 2]) / lab[:, 0]


def _near(colors: np.ndarray, target: tuple[float, float, float], atol: float = 0.03) -> bool:
    return bool(np.allclose(colors, target, atol=atol))


class Slice:
    """The nodes of the ``HueSlice`` graph type (``rasl:palette``), wired as it wires them, pulled in order.

    ``SlotSum`` (extras 2) and ``HueColor`` read the slots; ``PadRows`` appends the off row; ``SelectColumns``
    takes the n column of the sums and of the table, whose dark row ``Shares`` takes as its off part.
    """

    def __init__(self, uncounted: str = "spread") -> None:
        self.sums = SlotSumNode(SlotSumNode.Config(id="sums", extras=2))
        self.color = HueColorNode(HueColorNode.Config(id="color"))
        self.colors = PadRowsNode(PadRowsNode.Config(id="colors", rows=1))
        self.parts = SelectColumnsNode(SelectColumnsNode.Config(id="parts", columns=[0]))
        self.n = SelectColumnsNode(SelectColumnsNode.Config(id="n", columns=[0]))
        self.shares = SharesNode(SharesNode.Config(id="shares", rest=uncounted))

    def write_table(self, frame: Frame) -> None:
        """A new table on the ``table`` input."""
        self.sums.inputs.table._write(frame)
        self.n.inputs.input._write(frame)

    async def pull(self, tick: TickContext, slots: Frame) -> dict[str, Frame | None]:
        """One pull with ``slots`` on the ``slots`` input: each output (``colors``, ``shares``, ``uncounted``)."""
        self.sums.inputs.slots._write(slots)
        self.color.inputs.slots._write(slots)
        await self.sums.pull(tick)
        sums = self.sums.outputs.sums._publish()
        assert sums is not None
        self.color.inputs.sums._write(sums)
        self.parts.inputs.input._write(sums)
        await self.color.pull(tick)
        color = self.color.outputs.out._publish()
        assert color is not None
        self.colors.inputs.input._write(color)
        await self.colors.pull(tick)
        await self.parts.pull(tick)
        await self.n.pull(tick)
        parts, n = self.parts.outputs.out._publish(), self.n.outputs.out._publish()
        assert parts is not None and n is not None
        self.shares.inputs.parts._write(parts)
        dark = MatrixPayload(np.asarray(n.payload)[DARK_ROW : DARK_ROW + 1])  # n[361~362]
        self.shares.inputs.off._write(n.with_payload(dark))
        await self.shares.pull(tick)
        return {
            "colors": self.colors.outputs.out._publish(),
            "shares": self.shares.outputs.shares._publish(),
            "uncounted": self.shares.outputs.uncounted._publish(),
        }


class Pair:
    """Feeds a HueSlots node and a HueSlice (its nodes, ``Slice``) the tables of pictures, smoothed by ``smoothing`` seconds.

    ``uncounted`` goes to HueSlice, every other setting to HueSlots. Colours are read through Lift.
    """

    def __init__(self, smoothing: float = 0.3, min_saturation: float = 0.07, uncounted: str = "spread", **settings: object) -> None:
        self.node = HueSlotsNode(HueSlotsNode.Config(id="slots", **settings))
        self.slice = Slice(uncounted)
        self.lift = LiftNode(LiftNode.Config(id="lift"))
        self.smoothing, self.min_saturation = smoothing, min_saturation
        self.state: np.ndarray | None = None
        self.last: dict[str, Frame | None] = {}
        self.t = 0.0
        self.pulls = 0

    def table(self, srgb: np.ndarray) -> HueTablePayload:
        """The smoothed table after the picture ``srgb``."""
        measured = measure(np.asarray(srgb, dtype=np.float32), self.min_saturation).data.astype(np.float64)
        if self.state is None or self.smoothing <= 0.0:
            self.state = measured
        else:
            self.state = self.state + (1.0 - math.exp(-DT / self.smoothing)) * (measured - self.state)
        return HueTablePayload(self.state.astype(np.float32))

    async def pull(self, data: np.ndarray | None) -> tuple[np.ndarray, np.ndarray]:
        """One pull with a new picture ``data`` (sRGB rows), or none; returns (colors at full brightness, shares)."""
        frame = None if data is None else Frame(topic="t", timestamp=self.t + (DT if self.pulls else 0.0), payload=self.table(data))
        return await self.pull_table(frame)

    async def pull_table(self, frame: Frame | None) -> tuple[np.ndarray, np.ndarray]:
        """One pull with a new table ``frame``, or none; returns (colors at full brightness, shares)."""
        if self.pulls:
            self.t += DT
        tick = TickContext(tick=self.pulls, t=self.t, dt=DT if self.pulls else 0.0, wall_time=self.t)
        if frame is not None:
            self.node.inputs.table._write(frame)
            self.slice.write_table(frame)
        await self.node.pull(tick)
        slots = self.node.outputs.slots._publish()
        assert slots is not None
        self.last = await self.slice.pull(tick, slots)
        self.pulls += 1
        self.last["slots"] = slots
        colors = self.last["colors"]
        assert colors is not None and isinstance(colors.payload, OklabColorPayload)
        self.lift.inputs.input._write(colors)
        await self.lift.pull(tick)
        lifted = self.lift.outputs.out._publish()
        assert lifted is not None and isinstance(lifted.payload, RgbColorPayload)
        return np.asarray(lifted.payload), self.out("shares")

    async def hold(self, data: np.ndarray, seconds: float) -> tuple[np.ndarray, np.ndarray]:
        """New pictures of the same ``data`` for ``seconds``; returns the last pull's outputs."""
        for _ in range(round(seconds / DT)):
            result = await self.pull(data)
        return result

    def out(self, port: str) -> np.ndarray:
        """The value written to ``port`` (HueSlice's, or HueSlots' ``slots``) on the last pull."""
        frame = self.last[port]
        assert frame is not None
        return np.asarray(frame.payload)

    def kinds(self) -> list[int]:
        """Each slot row's kind on the last pull."""
        return [int(k) for k in self.out("slots")[:, 0]]


# --- Which hues make the cut, and their slices ----------------------------------------------------


async def test_more_hues_than_slots_keeps_the_strongest_and_never_averages_them() -> None:
    picture = _cells((RED, 60), (BLUE, 50), (GREEN, 34))
    colors, shares = await Pair(count=2).pull(picture)
    assert _near(colors[0], RED) and _near(colors[1], BLUE)  # no orange from red and green
    assert shares[:, 0] == pytest.approx([60 / 110, 50 / 110, 0.0])
    _, shares = await Pair(count=2, uncounted="off").pull(picture)
    assert shares[:, 0] == pytest.approx([60 / 144, 50 / 144, 34 / 144])  # or green's part is off


async def test_a_hue_outside_every_slice_is_not_counted() -> None:
    other = _lch(0.7, 0.1, 29.0 + 30.0)  # 30 degrees from red: no 22-degree slice holds both
    picture = _cells((RED, 100), (other, 20), (BLACK, 24))
    colors, shares = await Pair(count=1).pull(picture)
    assert _near(colors[0], RED)  # red's colour comes from its own slice only
    assert shares[:, 0] == pytest.approx([120 / 144, 24 / 144])
    _, shares = await Pair(count=1, uncounted="off").pull(picture)
    assert shares[:, 0] == pytest.approx([100 / 144, 44 / 144])
    colors, shares = await Pair(count=1, slice_width=40 / 360, uncounted="off").pull(picture)
    assert shares[:, 0] == pytest.approx([120 / 144, 24 / 144])  # a wider slice takes it in
    assert 29.0 < _hue_deg(colors[:1])[0] < 59.0
    assert HueSlotsNode.Config(id="slots").slice_width == pytest.approx(22 / 360)  # in turns: about 0.061
    HueSlotsNode.Config(id="slots", slice_width=5 / 360)
    HueSlotsNode.Config(id="slots", slice_width=1 / 3)
    for bad in (4 / 360, 0.34, 22):  # under 5 degrees, over a third of the wheel, a width in degrees
        with pytest.raises(ValueError):
            HueSlotsNode.Config(id="slots", slice_width=bad)


async def test_two_hues_closer_than_a_slice_width_share_one_slice_and_both_count() -> None:
    for gap in (12.0, 15.0, 18.0, 21.0):
        picture = _cells(
            (_lch(0.8, 0.15, 100.0), 50), (_lch(0.8, 0.15, 100.0 + gap), 50), (_lch(0.6, 0.15, 250.0), 20), (BLACK, 24)
        )
        for uncounted in ("spread", "off"):
            colors, shares = await Pair(count=4, uncounted=uncounted).pull(picture)
            assert shares[:, 0] == pytest.approx(np.array([100, 20, 0, 0, 24]) / 144, abs=1e-6), (gap, uncounted)
            assert _hue_deg(colors[:1])[0] == pytest.approx(100.0 + gap / 2, abs=1.5)


async def test_a_slice_is_centred_on_its_hue_so_a_faint_neighbour_joins_it_later() -> None:
    d = Pair(count=2, smoothing=0.0, uncounted="off")
    await d.pull(_cells((_lch(0.8, 0.15, 100.0), 100), (BLACK, 44)))
    for neighbour in (108.0, 92.0):
        _, shares = await d.pull(_cells((_lch(0.8, 0.15, 100.0), 100), (_lch(0.8, 0.15, neighbour), 3), (BLACK, 41)))
        assert shares[:, 0] == pytest.approx([103 / 144, 0.0, 41 / 144], abs=1e-6), neighbour


async def test_one_coloured_cell_among_greys_takes_no_slot_and_nothing_flips() -> None:
    d = Pair(count=4)
    rng = np.random.default_rng(3)
    seen = []
    for n in range(60):
        picture = _cells((GREY, 143), (RED if n % 2 else BLUE, 1))
        picture = np.clip(picture + rng.normal(0.0, 1 / 255, picture.shape).astype(np.float32), 0.0, 1.0)
        colors, shares = await d.pull(picture)
        assert shares[:, 0] == pytest.approx([1.0, 0.0, 0.0, 0.0, 0.0], abs=1e-6)
        seen.append(colors[0])
    assert float(np.ptp(np.asarray(seen), axis=0).max()) < 0.01  # the one slot holds its colour


async def test_a_hue_needs_min_coverage_of_the_whole_picture() -> None:
    picture = _cells((GREY, 100), (BLUE, 40), (RED, 4))  # red: 2.8% of the picture
    _, shares = await Pair(count=4, vividness=0.0).pull(picture)
    assert shares[:, 0] == pytest.approx([100 / 140, 40 / 140, 0.0, 0.0, 0.0])  # red is not counted
    _, shares = await Pair(count=4, vividness=0.0, min_coverage=0.02).pull(picture)
    assert shares[:, 0] == pytest.approx([100 / 144, 40 / 144, 4 / 144, 0.0, 0.0])


async def test_a_lit_picture_with_no_hue_over_the_limit_still_shows_its_best_hue() -> None:
    for uncounted in ("spread", "off"):
        _, shares = await Pair(count=2, uncounted=uncounted).pull(_cells((BLACK, 140), (RED, 4)))
        assert shares[:, 0] == pytest.approx([4 / 144, 0.0, 140 / 144])


async def test_a_sky_of_blue_and_its_pale_tint_is_one_slot() -> None:
    pale = (0.75, 0.75, 1.0)  # OKLCH hue 284, 20 degrees from pure blue's 264
    colors, shares = await Pair(count=4).pull(_cells((BLUE, 72), (pale, 72)))
    assert shares[:, 0] == pytest.approx([1.0, 0.0, 0.0, 0.0, 0.0])
    assert 255.0 < _hue_deg(colors[:1])[0] < 285.0


async def test_red_and_orange_24_degrees_apart_are_two_slots() -> None:
    orange = (1.0, 0.5, 0.0)  # hue 53, 24 degrees from red
    colors, shares = await Pair(count=4).pull(_cells((RED, 80), (orange, 64)))
    assert shares[:, 0] == pytest.approx([80 / 144, 64 / 144, 0.0, 0.0, 0.0])
    assert _near(colors[0], RED) and _near(colors[1], orange)


async def test_vividness_lets_a_colourful_hue_beat_a_larger_dull_one_for_the_slot() -> None:
    dull_blue = (0.4, 0.45, 0.6)  # chroma about 0.06
    picture = _cells((dull_blue, 80), (RED, 64))
    by_cover, shares = await Pair(count=1, vividness=0.0).pull(picture)
    vivid, _ = await Pair(count=1, vividness=1.0).pull(picture)
    assert 260.0 < _hue_deg(by_cover[:1])[0] < 280.0  # the dull blue (hue 270) covers more
    assert _near(vivid[0], RED)  # red's chroma outranks it
    assert shares[:, 0] == pytest.approx([1.0, 0.0])  # the one slot lights every lit cell


async def test_rainbow_gives_one_vivid_slot_per_hue_in_rank_order() -> None:
    picture = _cells((CYAN, 10), (RED, 40), (BLUE, 20), (GREEN, 30), (MAGENTA, 15), (YELLOW, 25))
    colors, shares = await Pair(count=6, vividness=0.0).pull(picture)
    np.testing.assert_allclose(colors[:6], [RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN], atol=0.02)
    assert shares[:, 0] == pytest.approx(np.array([40, 30, 25, 20, 15, 10, 0]) / 140)


async def test_count_goes_up_to_64_and_unused_rows_get_share_0() -> None:
    angles = np.radians(np.arange(16) * 22.5)
    lab = np.column_stack([np.full(16, 0.7), 0.08 * np.cos(angles), 0.08 * np.sin(angles)])  # inside sRGB
    picture = np.repeat(convert(lab.astype(np.float32), "oklab", "srgb"), 9, axis=0)
    colors, shares = await Pair(count=64, vividness=0.0).pull(picture)
    assert colors.shape == (65, 3) and shares.shape == (65, 1)
    assert shares[:, 0] == pytest.approx([1 / 16] * 16 + [0.0] * 49)  # 16 hues 22.5 degrees apart: one slot each
    np.testing.assert_allclose(sorted(_hue_deg(colors[:16])), np.arange(16) * 22.5, atol=1.0)
    assert np.array_equal(colors[16:], np.zeros((49, 3)))
    for bad in (0, 65):
        with pytest.raises(ValueError):
            HueSlotsNode.Config(id="slots", count=bad)


async def test_count_64_on_a_picture_of_three_cells() -> None:
    d = Pair(count=64, vividness=0.0, smoothing=0.0)
    colors, shares = await d.pull(_cells((RED, 1), (BLUE, 1), (GREY, 1)))
    assert shares[:3, 0] == pytest.approx([1 / 3] * 3) and float(shares[3:].sum()) == 0.0
    assert _near(colors[0], RED) and _near(colors[1], BLUE) and colors[2].min() > 0.99
    colors, shares = await d.pull(_cells((GREEN, 2)))
    assert shares[:, 0] == pytest.approx([1.0] + [0.0] * 64)
    assert _near(colors[0], GREEN)  # takes red's row, the nearest hue of the rows freed


# --- Stability over time -------------------------------------------------------------------------


async def test_slot_rows_stay_put_when_ranks_change() -> None:
    d = Pair(count=3)
    first, _ = await d.hold(_cells((BLUE, 100), (RED, 44)), 1.0)
    assert _near(first[0], BLUE) and _near(first[1], RED)
    later, shares = await d.hold(_cells((BLUE, 44), (RED, 100)), 3.0)  # red now leads
    np.testing.assert_allclose(later, first, atol=1e-3)
    assert shares[:, 0] == pytest.approx([44 / 144, 100 / 144, 0.0, 0.0], abs=0.01)


async def test_a_new_slot_takes_the_row_of_the_one_that_went() -> None:
    d = Pair(count=3, smoothing=0.0)
    colors, _ = await d.pull(_cells((RED, 60), (GREEN, 50), (BLUE, 34)))
    assert _near(colors[0], RED) and _near(colors[1], GREEN) and _near(colors[2], BLUE)
    colors, _ = await d.pull(_cells((RED, 60), (CYAN, 50), (BLUE, 34)))  # green goes, cyan comes
    assert _near(colors[0], RED) and _near(colors[1], CYAN) and _near(colors[2], BLUE)
    colors, _ = await d.pull(_cells((RED, 60), (BLUE, 34)))  # cyan goes: row 1 is free
    assert np.array_equal(colors[1], np.zeros(3))
    colors, _ = await d.pull(_cells((RED, 60), (MAGENTA, 34)))  # blue goes, magenta comes
    assert _near(colors[2], MAGENTA) and np.array_equal(colors[1], np.zeros(3))  # blue's row, not row 1


async def test_a_new_hue_slot_takes_only_a_row_a_hue_slot_freed_else_the_lowest_free() -> None:
    d = Pair(count=3, smoothing=0.0, vividness=0.0)
    await d.pull(_cells((RED, 60), (GREY, 50), (BLUE, 34)))
    assert d.kinds() == [HUE, NEUTRAL, HUE]
    await d.pull(_cells((GREY, 50), (BLUE, 34)))  # red goes: row 0 is free
    assert d.kinds() == [EMPTY, NEUTRAL, HUE]
    colors, _ = await d.pull(_cells((GREEN, 50), (BLUE, 34)))  # the greys go as green comes
    # Green does not take the row the neutral slot freed: it takes the lowest free row
    assert d.kinds() == [HUE, EMPTY, HUE]
    assert _near(colors[0], GREEN) and _near(colors[2], BLUE)


async def test_a_hue_slot_keeps_its_row_across_the_0_degree_line() -> None:
    def pink_and_green(hue: float) -> np.ndarray:
        return _cells((_lch(0.7, 0.12, hue), 72), (_lch(0.7, 0.12, 150.0), 72))

    d = Pair(count=2, smoothing=0.0)
    rows = []
    for hue in (6.0, 3.0, 0.0, 357.0, 354.0, 351.0):
        colors, _ = await d.pull(pink_and_green(hue))
        rows.append(_hue_deg(colors[:2]))
    green = 0 if rows[0][0] == pytest.approx(150.0, abs=3) else 1
    assert all(r[green] == pytest.approx(150.0, abs=3) for r in rows)  # green stays in its row
    assert rows[-1][1 - green] == pytest.approx(351.0, abs=3)  # pink followed the hue past 0, in its row


async def test_a_hue_family_that_drifts_glides_in_its_row_with_no_snap() -> None:
    d = Pair(count=4)
    last = None
    for n in range(240):
        a = round(40 - 30 * n / 240)
        picture = _cells((_lch(0.8, 0.15, 100.0), a), (_lch(0.8, 0.15, 115.0), 50 - a), (_lch(0.6, 0.15, 250.0), 50))
        colors, shares = await d.pull(np.vstack([picture, _cells((BLACK, 44))]))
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


async def test_a_hue_that_moves_is_followed_in_its_row() -> None:
    d = Pair(count=2, smoothing=0.0)
    rows = []
    for hue in range(100, 160, 3):  # 3 degrees a table, 60 in all; blue stays
        colors, _ = await d.pull(_cells((_lch(0.8, 0.15, float(hue)), 72), (_lch(0.6, 0.15, 250.0), 72)))
        rows.append(_hue_deg(colors[:2]))
    moving = 0 if rows[0][0] == pytest.approx(100.0, abs=1.5) else 1
    assert all(r[1 - moving] == pytest.approx(250.0, abs=1.0) for r in rows)
    assert [round(float(r[moving])) for r in rows] == list(range(100, 160, 3))


async def test_a_static_noisy_gradient_holds_its_slots_still() -> None:
    # A sunset: hue 20 to 90 degrees across the picture, with noise of 2/255 on every picture.
    # Once settled, no share moves more than 0.005 and no slot's hue more than 1 degree a table.
    rng = np.random.default_rng(2)
    k = np.linspace(0.0, 1.0, 144)
    lab = np.column_stack([0.55 + 0.3 * k, (0.17 - 0.03 * k) * np.cos(np.radians(20 + 70 * k)),
                           (0.17 - 0.03 * k) * np.sin(np.radians(20 + 70 * k))])
    sunset = np.clip(convert(lab.astype(np.float32), "oklab", "srgb"), 0.0, 1.0)
    d = Pair(count=4)
    last = None
    for n in range(240):
        noisy = np.clip(sunset + rng.normal(0.0, 2 / 255, sunset.shape), 0.0, 1.0).astype(np.float32)
        colors, shares = await d.pull(noisy)
        if last is not None and n > 40:
            lit = shares[:-1, 0] > 0
            assert np.array_equal(lit, last[1][:-1, 0] > 0)
            assert float(np.abs(shares - last[1]).max()) < 0.005
            step = np.abs((_hue_deg(colors[:-1][lit]) - _hue_deg(last[0][:-1][lit]) + 180.0) % 360.0 - 180.0)
            assert float(step.max()) < 1.0
        last = (colors, shares)


async def test_a_hue_at_the_coverage_limit_or_a_near_tie_does_not_come_and_go() -> None:
    d = Pair(count=4)
    rows = []
    for red_cells in (5, 4, 5, 4, 5, 4):  # red: 3.5%, then 2.8% of the picture, a second each
        colors, shares = await d.hold(_cells((GREY, 100), (BLUE, 44 - red_cells), (RED, red_cells)), 1.0)
        red = [i for i in range(4) if _near(colors[i], RED)]
        rows.append(float(shares[red[0], 0]) if red else 0.0)
    assert all(share > 0.02 for share in rows)  # once shown, red stays down to 2.5%
    d = Pair(count=1)
    for blue_cells in (74, 70, 74, 70):  # blue and red within 6% of each other, the lead changing
        colors, _ = await d.hold(_cells((BLUE, blue_cells), (RED, 144 - blue_cells)), 1.0)
        assert 250.0 < _hue_deg(colors[:1])[0] < 280.0  # blue, shown first, keeps the one slot


async def test_a_neutral_slot_once_shown_keeps_its_margin_like_a_hue_slot() -> None:
    d = Pair(count=1, vividness=0.0)
    for grey_cells in (74, 70, 74, 70):  # grey and blue within 6% of each other, the lead changing
        colors, _ = await d.hold(_cells((GREY, grey_cells), (BLUE, 144 - grey_cells)), 1.0)
        assert d.kinds()[0] == NEUTRAL  # grey, shown first, keeps the one slot
        assert _saturation(colors[:1])[0] < 0.07
    d = Pair(count=4, vividness=0.0)
    rows = []
    for grey_cells in (5, 4, 5, 4, 5, 4):  # grey: 3.5%, then 2.8% of the picture, a second each
        await d.hold(_cells((BLUE, 100), (RED, 44 - grey_cells), (GREY, grey_cells)), 1.0)
        neutral = np.flatnonzero(np.asarray(d.kinds()) == NEUTRAL)
        rows.append(float(d.out("shares")[neutral[0], 0]) if neutral.size else 0.0)
    assert all(share > 0.02 for share in rows)  # once shown, the neutral slot stays down to 2.5%


# --- The slots, the decision's timing and reloads --------------------------------------------------


async def test_decisions_move_once_per_new_table_and_slots_are_written_on_every_pull() -> None:
    d = Pair(count=2, smoothing=0.0)
    await d.node.pull(TickContext(tick=0, t=0.0, dt=0.0, wall_time=0.0))
    assert d.node.outputs.slots._publish() is None  # nothing before a table
    table = d.table(_cells((BLUE, 100), (RED, 44)))
    d.node.inputs.table._write(Frame(topic="t", timestamp=1.5, payload=table))
    await d.node.pull(TickContext(tick=1, t=1.0, dt=DT, wall_time=1.0))
    frame = d.node.outputs.slots._publish()
    assert frame is not None and frame.timestamp == 1.5
    first = np.asarray(frame.payload).copy()
    assert first.shape == (2, 3)
    calls = []
    d.node._select = lambda *a: calls.append(a) or []  # type: ignore[method-assign]
    seen = [np.asarray(frame.payload)]
    for n in range(10):  # the same table, pulled again
        await d.node.pull(TickContext(tick=2 + n, t=2.0 + n, dt=DT, wall_time=2.0 + n))
        frame = d.node.outputs.slots._publish()
        assert frame is not None and frame.timestamp == 1.5  # stamped with the table's timestamp
        assert np.array_equal(np.asarray(frame.payload), first, equal_nan=True)
        assert not any(np.shares_memory(np.asarray(frame.payload), s) for s in seen)  # each write over its own array
        seen.append(np.asarray(frame.payload))
    assert calls == []  # nothing recomputed


async def test_slots_rows_say_each_slots_kind_centre_and_width_in_turns() -> None:
    other = (0.0, 1.0, 0.0)
    d = Pair(count=4, smoothing=0.0, vividness=0.0, slice_width=30 / 360)
    await d.pull(_cells((RED, 100), (other, 30), (GREY, 14)))
    slots = d.out("slots")
    assert slots.shape == (4, 3) and slots.dtype == np.float32
    assert d.kinds() == [HUE, HUE, NEUTRAL, EMPTY]  # no off row
    assert slots[0, 1] * 360 == pytest.approx(_hue_deg(np.asarray([RED]))[0], abs=1.0)
    assert slots[1, 1] * 360 == pytest.approx(_hue_deg(np.asarray([other]))[0], abs=1.0)
    centres = np.floor(slots[:2, 1].astype(np.float64) * 360).astype(int)  # each slot's centre bin
    assert slots[:2, 1].tolist() == [float(np.float32((c + 0.5) / 360)) for c in centres]  # the bin's centre
    assert slots[:2, 2].tolist() == [float(np.float32(30 / 360))] * 2  # span / 360
    assert slots[2, 1] == 0.0 and np.isnan(slots[2, 2])  # the neutral slot: [2, 0, NaN], the first extra row
    assert np.isnan(slots[3, 1:]).all()
    await d.pull(_cells((BLACK, 144)))  # nothing lit: every row empty
    assert d.kinds() == [EMPTY] * 4 and np.isnan(d.out("slots")[:, 1:]).all()


def _tie(rng: np.random.Generator, red: float, n: int = 200) -> np.ndarray:
    """``n`` cells, ``red`` of them red and the rest blue, with noise of 0.02 on every channel."""
    k = int(round(red * n))
    base = np.array([RED] * k + [BLUE] * (n - k), dtype=np.float32)
    return np.clip(base + rng.normal(0.0, 0.02, base.shape), 0.0, 1.0).astype(np.float32)


async def test_stickiness_1_flips_the_slot_on_a_near_tie_and_the_default_holds_it() -> None:
    # Red and blue wandering round a tie for one slot (the panel's measure: 12 flips at 1.0, none at 1.2)
    async def flips(stickiness: float) -> int:
        rng = np.random.default_rng(1)
        d = Pair(count=1, stickiness=stickiness)
        centres = []
        for i in range(600):
            await d.pull(_tie(rng, 0.5 + 0.06 * math.sin(i / 20.0) + rng.normal(0.0, 0.02)))
            centres.append(float(d.out("slots")[0, 1]))
        return sum(a != b for a, b in zip(centres, centres[1:]))

    assert await flips(1.0) >= 10
    assert await flips(1.2) == 0
    for bad in (0.99, 3.01):
        with pytest.raises(ValueError):
            HueSlotsNode.Config(id="slots", stickiness=bad)


async def test_a_reload_takes_new_settings_at_once_keeps_the_slots_and_refuses_a_new_count_whole() -> None:
    d = Pair(count=2, vividness=0.0, smoothing=0.0)
    picture = _cells((BLUE, 74), (RED, 50), (GREEN, 20))
    before, shares = await d.pull(picture)
    assert shares[:, 0] == pytest.approx([74 / 124, 50 / 124, 0.0])
    rows = list(d.node._rows)
    d.node.update_config(HueSlotsNode.Config(id="slots", count=2, vividness=0.0, stickiness=2.0, metadata={"a": "1"}))
    assert d.node._rows == rows and d.node._stickiness == 2.0  # same slots, the new stickiness
    after, shares = await d.pull(_cells((BLUE, 70), (RED, 54), (GREEN, 20)))
    assert np.allclose(after, before, atol=0.02)  # same slots, same rows
    d.node.update_config(HueSlotsNode.Config(id="slots", count=2, vividness=0.0, slice_width=1 / 3, metadata={"a": "1"}))
    _, shares = await d.pull(picture)
    assert float(shares[-1, 0]) == 0.0 and float(d.out("uncounted")[0, 0]) == 0.0  # a 120-degree slice takes green in
    assert d.out("slots")[:, 2].tolist() == [float(np.float32(120 / 360))] * 2
    d.node.update_config(HueSlotsNode.Config(id="slots", count=2, vividness=0.0, min_coverage=0.5, metadata={"a": "1"}))
    _, shares = await d.pull(_cells((BLUE, 100), (RED, 44)))
    assert shares[:, 0] == pytest.approx([1.0, 0.0, 0.0])  # red (31%) under the new coverage limit
    stamp = d.node._metadata
    with pytest.raises(ValueError, match="restart"):
        d.node.update_config(HueSlotsNode.Config(id="slots", count=3, vividness=2.0, metadata={"b": "2"}))
    assert d.node._vividness == 0.0 and d.node._min_coverage == 0.5  # refused whole
    assert d.node._metadata == stamp  # metadata unchanged too
    colors, shares = await d.pull(picture)
    assert colors.shape == (3, 3) and shares.shape == (3, 1)


def test_a_new_table_of_144_cells_takes_well_under_a_millisecond_through_histogram_slots_and_slice() -> None:
    rng = np.random.default_rng(1)
    pictures = [rng.random((144, 3), dtype=np.float32) for _ in range(50)]

    async def run(count: int) -> tuple[float, float]:
        histogram = HueHistogramNode(HueHistogramNode.Config(id="hist"))
        slots = HueSlotsNode(HueSlotsNode.Config(id="slots", count=count))
        slice_ = Slice()
        spent = [0.0, 0.0]
        for n, data in enumerate(pictures * 4):
            tick = TickContext(tick=n, t=n * DT, dt=DT, wall_time=n * DT)
            histogram.inputs.input._write(Frame(topic="t", timestamp=float(n), payload=RgbColorPayload(data)))
            start = time.perf_counter()
            await histogram.pull(tick)
            middle = time.perf_counter()
            table = histogram.outputs.out._publish()
            assert table is not None
            slots.inputs.table._write(table)
            slice_.write_table(table)
            middle2 = time.perf_counter()
            await slots.pull(tick)
            frame = slots.outputs.slots._publish()
            assert frame is not None
            await slice_.pull(tick, frame)
            spent[0] += middle - start
            spent[1] += time.perf_counter() - middle2
        return spent[0] / (len(pictures) * 4), spent[1] / (len(pictures) * 4)

    asyncio.run(run(4))  # warm up
    histogram, decide = asyncio.run(run(4))
    assert histogram < 0.0005 and decide < 0.0007
    assert asyncio.run(run(64))[1] < 0.0015
