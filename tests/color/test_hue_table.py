"""The hue table: how a picture is summed by hue, its validity, merging, distance and readings."""

from __future__ import annotations

import numpy as np
import pytest

from rasl.color import convert
from rasl.color import hue_table as ht
from rasl.color.hue_table import (
    COLUMNS,
    DARK_PEAK,
    DARK_ROW,
    HUE_ROWS,
    NEUTRAL_ROW,
    ROWS,
    Col,
    HueTablePayload,
)
from rasl.signal import Frame, MatrixPayload, PayloadCoercionError

RED, BLUE, GREY, BLACK = (1.0, 0.0, 0.0), (0.0, 0.0, 1.0), (0.5, 0.5, 0.5), (0.0, 0.0, 0.0)


def _cells(*parts: tuple[tuple[float, float, float] | np.ndarray, int]) -> np.ndarray:
    """An N x 3 sRGB picture: each colour repeated its number of cells (an array of rows is taken as it is)."""
    out = []
    for colour, n in parts:
        rows = np.asarray(colour, dtype=np.float32).reshape(-1, 3)
        out.append(np.tile(rows, (n, 1)) if rows.shape[0] == 1 else rows)
    return np.concatenate(out)


def _lch(lightness: float, chroma: float, hue: np.ndarray | float) -> np.ndarray:
    """sRGB rows (clipped) of OKLCH colours at one lightness and chroma, one per ``hue`` in degrees."""
    h = np.radians(np.atleast_1d(np.asarray(hue, dtype=np.float64)))
    lab = np.column_stack([np.full(h.shape, lightness), chroma * np.cos(h), chroma * np.sin(h)])
    return np.clip(convert(lab.astype(np.float32), "oklab", "srgb"), 0.0, 1.0)


def _sunset(n: int, shift: float = 0.0) -> np.ndarray:
    """A still gradient of ``n`` cells, hue 20 to 90 degrees (plus ``shift``), as sRGB."""
    k = np.linspace(0.0, 1.0, n)
    h = np.radians(20.0 + 70.0 * k + shift)
    lab = np.column_stack([0.55 + 0.3 * k, (0.17 - 0.03 * k) * np.cos(h), (0.17 - 0.03 * k) * np.sin(h)])
    return np.clip(convert(lab.astype(np.float32), "oklab", "srgb"), 0.0, 1.0)


def _average(tables: list[HueTablePayload], weights: list[float] | None = None) -> HueTablePayload:
    """The weighted average of ``tables`` (equal weights by default): what smoothing makes of them."""
    w = np.full(len(tables), 1.0 / len(tables)) if weights is None else np.asarray(weights)
    return HueTablePayload(np.tensordot(w, np.stack([t.data.astype(np.float64) for t in tables]), 1).astype(np.float32))


def _valid() -> np.ndarray:
    return ht.measure(_cells((RED, 3), (BLACK, 1)), 0.07).data.copy()


# --- measure ---------------------------------------------------------------------------------------


def test_a_cell_is_dark_under_0_11_on_its_largest_channel_whatever_its_hue() -> None:
    under, at = DARK_PEAK - 0.002, DARK_PEAK
    cells = np.array([[under, 0, 0], [0, under, 0], [0, 0, under], [under] * 3, [at, 0, 0], [0, 0, at], [at] * 3])
    assert ht.is_dark(cells).tolist() == [True, True, True, True, False, False, False]
    assert ht.is_dark(np.zeros((0, 3), np.float32)).shape == (0,)
    table = ht.measure(cells.astype(np.float32), 0.07)
    assert table.data[DARK_ROW, Col.N] == pytest.approx(4 / 7)
    assert table.data[DARK_ROW, Col.PEAK] == pytest.approx(4 * under / 7)


def test_a_lit_cell_is_neutral_under_min_saturation_times_its_lightness() -> None:
    tint = _lch(0.7, 0.7 * 0.069, 200.0)  # chroma / L 0.069
    vivid = _lch(0.7, 0.7 * 0.071, 200.0)  # 0.071
    table = ht.measure(_cells((tint, 1), (vivid, 1), (GREY, 1)), 0.07)
    assert table.data[NEUTRAL_ROW, Col.N] == pytest.approx(2 / 3)  # the tint and the grey (chroma 0)
    assert table.data[:HUE_ROWS, Col.N].sum() == pytest.approx(1 / 3)
    table = ht.measure(_cells((tint, 1), (vivid, 1), (GREY, 1)), 0.05)
    assert table.data[NEUTRAL_ROW, Col.N] == pytest.approx(1 / 3)  # only the grey: chroma 0 is always neutral
    assert table.data[:HUE_ROWS, Col.N].sum() == pytest.approx(2 / 3)


def test_each_coloured_cell_sits_in_the_row_of_its_hue_and_every_value_is_a_sum_over_all_cells() -> None:
    cells = _cells((RED, 2), (BLUE, 1), (GREY, 1), (BLACK, 1), (_lch(0.7, 0.12, 359.6), 1))
    table = ht.measure(cells, 0.07)
    assert table.data.shape == (ROWS, COLUMNS) and table.data.dtype == np.float32
    lab = convert(cells, "srgb", "oklab").astype(np.float64)
    chroma = np.hypot(lab[:, 1], lab[:, 2])
    hue_rows = np.floor(np.degrees(np.arctan2(lab[:, 2], lab[:, 1]))).astype(int) % 360
    assert hue_rows[[0, 2, 5]].tolist() == [29, 264, 359]
    for row, members in ((29, [0, 1]), (264, [2]), (359, [5]), (NEUTRAL_ROW, [3]), (DARK_ROW, [4])):
        want = np.array([
            len(members),
            cells[members].max(axis=1).sum(),
            lab[members, 0].sum(),
            lab[members, 1].sum(),
            lab[members, 2].sum(),
            chroma[members].sum(),
            sum(chroma[i] ** 2 / lab[i, 0] if lab[i, 0] > 0 else 0.0 for i in members),
        ]) / 6
        np.testing.assert_allclose(table.data[row], want, atol=1e-6)
    assert float(table.data[:, Col.N].sum()) == pytest.approx(1.0, abs=1e-6)
    assert table.data[DARK_ROW, Col.SATW] == 0.0  # L = 0: no saturation
    assert np.count_nonzero(table.data[:, Col.N]) == 5


def test_measure_refuses_a_picture_that_is_not_n_by_3_or_empty() -> None:
    for bad in (np.zeros((0, 3)), np.zeros((4, 4)), np.zeros(3)):
        with pytest.raises(ValueError, match="N x 3"):
            ht.measure(bad.astype(np.float32), 0.07)


# --- validity --------------------------------------------------------------------------------------


@pytest.mark.parametrize(
    ("broken", "match"),
    [
        (lambda d: d[:-1], "362 x 7"),
        (lambda d: d[:, :-1], "362 x 7"),
        (lambda d: d.ravel(), "362 x 7"),
        (lambda d: _set(d, (5, Col.L), np.nan), "finite"),
        (lambda d: _set(d, (5, Col.A), np.inf), "finite"),
        (lambda d: _set(_set(d, (5, Col.N), -0.25), (6, Col.N), 0.25), "negative"),
        (lambda d: _set(d, (DARK_ROW, Col.N), d[DARK_ROW, Col.N] + 2e-4), "sums to 1"),
    ],
)
def test_the_constructor_refuses_an_invalid_table(broken, match: str) -> None:  # type: ignore[no-untyped-def]
    data = broken(_valid())
    with pytest.raises(ValueError, match=match) as caught:
        HueTablePayload(data)
    assert not isinstance(caught.value, PayloadCoercionError)
    with pytest.raises(PayloadCoercionError, match=match):
        HueTablePayload._from_data(np.asarray(data, np.float32))


def _set(data: np.ndarray, at: tuple[int, int], value: float) -> np.ndarray:
    data = data.copy()
    data[at] = value
    return data


def test_a_sum_within_float32_rounding_is_valid() -> None:
    data = _valid()
    data[DARK_ROW, Col.N] += 5e-5
    assert isinstance(HueTablePayload(data), HueTablePayload)
    assert isinstance(HueTablePayload._from_data(data), HueTablePayload)


def test_a_plain_matrix_coerces_through_a_hue_table_port_only_when_it_is_a_valid_table() -> None:
    from rasl.graph import CoercionError, GraphBuilder
    from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig
    from rasl.graph.ports import OutputPortSpec, PortGroup
    from rasl.nodes.color.hue_stats import HueStatsNode

    class _Plain(BaseNode):
        """A source of a plain 362 x 7 matrix."""

        class Config(TransformNodeConfig):
            """No settings."""

        outputs = PortGroup.outputs(out=OutputPortSpec(MatrixPayload, components=COLUMNS, count=ROWS))

        async def pull(self, tick: TickContext) -> None:
            """Nothing: the test feeds the port."""

    builder = GraphBuilder()
    builder.add_node(_Plain(_Plain.Config(id="plain")))
    builder.add_node(HueStatsNode(HueStatsNode.Config(id="stats")))
    builder.connect("plain", "out", "stats", "input")  # the owner's implicit-coercion rule: it builds
    program = builder.build().input_programs[("stats", "input")]

    def frames(data: np.ndarray):  # type: ignore[no-untyped-def]
        frame = Frame(topic="t", timestamp=0.0, payload=MatrixPayload(data))
        return lambda *_: frame

    delivered = program.populate(0, frames(_valid()))
    assert isinstance(delivered.payload, HueTablePayload)
    broken = _valid()
    broken[0, Col.N] = 0.5
    with pytest.raises(CoercionError, match=r"plain\.out into stats\.input: .*sums to 1"):
        program.populate(0, frames(broken))


# --- merging ---------------------------------------------------------------------------------------


def test_the_average_of_two_pictures_tables_is_the_table_of_both_pictures() -> None:
    rng = np.random.default_rng(4)
    p = np.vstack([_sunset(100), _cells((BLACK, 20), (GREY, 24))])
    q = rng.random((144, 3)).astype(np.float32)
    mp, mq, both = ht.measure(p, 0.07), ht.measure(q, 0.07), ht.measure(np.vstack([p, q]), 0.07)
    merged = _average([mp, mq])
    np.testing.assert_allclose(merged.data, both.data, atol=2e-7)
    for reading in (ht.lit, ht.dark, ht.neutral, ht.brightness, ht.dark_depth, ht.saturation):
        assert reading(merged) == pytest.approx(reading(both), abs=1e-6), reading.__name__
    np.testing.assert_allclose(ht.hues(merged), ht.hues(both), atol=1e-6)
    assert ht.distance(merged, both) == pytest.approx(0.0, abs=1e-5)


# --- distance --------------------------------------------------------------------------------------


def _distance_by_the_rule(x: HueTablePayload, y: HueTablePayload) -> float:
    """The distance written out from its definition."""
    def kinds(t: HueTablePayload) -> np.ndarray:
        n = t.data[:, Col.N].astype(np.float64)
        return np.array([n[:HUE_ROWS].sum(), n[NEUTRAL_ROW], n[DARK_ROW]])

    kx, ky = kinds(x), kinds(y)
    d = 0.5 * float(np.abs(kx - ky).sum())
    if kx[0] > 1e-6 and ky[0] > 1e-6:
        gaps = np.cumsum(x.data[:HUE_ROWS, Col.N] / kx[0] - y.data[:HUE_ROWS, Col.N] / ky[0])
        d += min(kx[0], ky[0]) * float(np.abs(gaps - np.median(gaps)).sum()) / 180.0
    return d + min(ht.lit(x), ht.lit(y)) * abs(ht.brightness(x) - ht.brightness(y))


def test_distance_is_its_rule_zero_for_a_table_and_itself_and_symmetric() -> None:
    rng = np.random.default_rng(7)
    pictures = [
        _sunset(144),
        _cells((RED, 60), (BLUE, 50), (GREY, 20), (BLACK, 14)),
        _cells((BLACK, 144)),
        _cells((GREY, 144)),
        rng.random((144, 3)).astype(np.float32),
    ]
    tables = [ht.measure(p, 0.07) for p in pictures]
    for x in tables:
        assert ht.distance(x, x) == 0.0
        for y in tables:
            assert ht.distance(x, y) == pytest.approx(ht.distance(y, x), abs=1e-12)
            assert ht.distance(x, y) == pytest.approx(_distance_by_the_rule(x, y), abs=1e-6)
            assert ht.distance(x, y) >= 0.0
    # Black against red: the kinds change whole (half of 1 + 1); with nothing lit in black, brightness adds nothing
    assert ht.distance(tables[2], ht.measure(_cells((RED, 144)), 0.07)) == pytest.approx(1.0)


def _off_the_row_edges(hues: np.ndarray) -> np.ndarray:
    """``hues`` as ``_lch`` cells read back their hue: each must sit in its own 1-degree row, not on an edge."""
    cells = _lch(0.75, 0.12, hues)
    lab = convert(cells.astype(np.float32), "srgb", "oklab").astype(np.float64)
    read = np.degrees(np.arctan2(lab[:, 2], lab[:, 1]))
    # float32 round trips move a hue by about 1e-4 degrees, which way depends on the platform's maths
    assert np.all(np.abs(read - np.round(read)) > 0.01), "a cell sits on a row edge: its row is a coin toss"
    return cells


def test_a_hue_rotated_by_10_degrees_reads_10_over_180_of_the_coloured_part() -> None:
    # Half-degree hues: each cell is in the middle of its row on every platform
    hues = np.arange(100.5, 130.5, 1.0)
    for coloured in (1.0, 0.5):
        black = round(30 * (1 - coloured) / coloured)
        x = ht.measure(_cells((_off_the_row_edges(hues), 1), (BLACK, black)), 0.07)
        y = ht.measure(_cells((_off_the_row_edges(hues + 10.0), 1), (BLACK, black)), 0.07)
        hue_part = ht.distance(x, y) - min(ht.lit(x), ht.lit(y)) * abs(ht.brightness(x) - ht.brightness(y))
        assert hue_part == pytest.approx(10 / 180 * coloured, rel=0.02), coloured
        assert ht.distance(x, y) == pytest.approx(10 / 180 * coloured, rel=0.25)


def test_a_cell_jittering_across_a_row_boundary_costs_one_degree_not_a_whole_row() -> None:
    x = ht.measure(_lch(0.75, 0.12, [99.9, 150.0]), 0.07)
    y = ht.measure(_lch(0.75, 0.12, [100.1, 150.0]), 0.07)
    hue_part = ht.distance(x, y) - min(ht.lit(x), ht.lit(y)) * abs(ht.brightness(x) - ht.brightness(y))
    assert hue_part == pytest.approx(1 / 180 * 0.5, rel=0.01)  # one row of half the coloured cells


def test_a_few_cells_crossing_the_dark_limit_cost_their_share_not_a_whole_brightness() -> None:
    # 1000 cells: one lit cell against none, and one bright cell against a dim one
    one_lit = ht.measure(_cells(((0.5, 0.5, 0.5), 1), (BLACK, 999)), 0.07)
    none_lit = ht.measure(_cells((BLACK, 1000)), 0.07)
    assert ht.distance(one_lit, none_lit) == pytest.approx(0.5 * 2 / 1000, rel=1e-4)  # the kinds move by one cell
    bright = ht.measure(_cells(((0.9, 0.9, 0.9), 1), (BLACK, 999)), 0.07)
    dim = ht.measure(_cells(((0.12, 0.12, 0.12), 1), (BLACK, 999)), 0.07)
    assert ht.distance(bright, dim) == pytest.approx((0.9 - 0.12) / 1000, rel=1e-3)
    # A whole picture dimming keeps its full weight
    assert ht.distance(ht.measure(_cells((GREY, 10)), 0.07), ht.measure(_cells(((0.25, 0.25, 0.25), 10)), 0.07)) == (
        pytest.approx(0.25, abs=1e-3)
    )


def _noisy_frames(n: int, frames: int, seed: int = 2) -> list[HueTablePayload]:
    rng = np.random.default_rng(seed)
    still = _sunset(n)
    return [
        ht.measure(np.clip(still + rng.normal(0.0, 2 / 255, still.shape), 0.0, 1.0).astype(np.float32), 0.07)
        for _ in range(frames)
    ]


def test_on_a_noisy_still_picture_distance_sees_only_capture_noise_and_does_not_grow_with_cells() -> None:
    # Noise of 2/255 on a still gradient. Against what is shown (the average of the frames:
    # what smoothing makes of them) a frame reads about 0.0032, the design's measurement; two
    # raw frames, each with its own noise, read sqrt(2) times that.
    noise = {}
    for n in (144, 576):
        tables = _noisy_frames(n, 120)
        shown = _average(tables)
        noise[n] = float(np.median([ht.distance(t, shown) for t in tables]))
        pairs = float(np.median([ht.distance(a, b) for a, b in zip(tables, tables[1:])]))
        assert pairs == pytest.approx(np.sqrt(2) * noise[n], rel=0.15), n
    assert noise[144] == pytest.approx(0.0032, rel=0.15)
    assert noise[576] <= noise[144]  # more cells: less noise per cell, never more
    assert noise[576] == pytest.approx(noise[144] / 2, rel=0.2)  # it falls as 1 / sqrt(cells)
    pan = ht.distance(ht.measure(_sunset(144), 0.07), ht.measure(_sunset(144, 2.0), 0.07))
    assert pan > 3 * noise[144]  # a pan of two degrees reads well above the noise


# --- readings --------------------------------------------------------------------------------------


def test_the_readings_of_a_picture() -> None:
    pastel, deep = (0.6, 0.45, 0.4), (0.0, 0.0, 0.08)
    table = ht.measure(_cells((pastel, 40), (RED, 20), (GREY, 36), (deep, 30), (BLACK, 18)), 0.07)
    assert ht.dark(table) == pytest.approx(48 / 144) and ht.lit(table) == pytest.approx(96 / 144)
    assert ht.neutral(table) == pytest.approx(36 / 144)
    assert ht.brightness(table) == pytest.approx((40 * 0.6 + 20 * 1.0 + 36 * 0.5) / 96, abs=1e-6)
    assert ht.dark_depth(table) == pytest.approx(30 * 0.08 / 48, abs=1e-6)
    lab = convert(np.asarray([pastel, RED], np.float32), "srgb", "oklab").astype(np.float64)
    c = np.hypot(lab[:, 1], lab[:, 2]) * np.array([40, 20])
    sat = np.hypot(lab[:, 1], lab[:, 2]) / lab[:, 0]
    assert ht.saturation(table) == pytest.approx(float((sat * c).sum() / c.sum()), rel=1e-5)
    hues = ht.hues(table)
    assert hues.shape == (360,) and hues.dtype == np.float64
    assert np.flatnonzero(hues).tolist() == sorted(np.floor(np.degrees(np.arctan2(lab[:, 2], lab[:, 1]))).astype(int))
    assert float(hues.sum()) == pytest.approx(60 / 144, abs=1e-6)
    assert ht.dark(table) + ht.neutral(table) + float(hues.sum()) == pytest.approx(1.0, abs=1e-6)


def test_each_reading_is_0_when_its_part_is_none() -> None:
    black, grey, red = (ht.measure(_cells((c, 144)), 0.07) for c in (BLACK, GREY, RED))
    assert (ht.lit(black), ht.brightness(black), ht.neutral(black), ht.saturation(black)) == (0.0, 0.0, 0.0, 0.0)
    assert not ht.hues(black).any() and ht.dark(black) == 1.0
    assert ht.dark_depth(red) == 0.0 and ht.dark(red) == 0.0 and ht.neutral(red) == 0.0
    assert ht.saturation(grey) == 0.0 and not ht.hues(grey).any() and ht.neutral(grey) == 1.0
    # A coloured part under PART_EPS (a smoothed-away hue) reads as none, and the parts still add up
    faded = _average([red, grey], [1e-7, 1.0 - 1e-7])
    assert ht.saturation(faded) == 0.0 and not ht.hues(faded).any()
    assert ht.dark(faded) + ht.neutral(faded) + float(ht.hues(faded).sum()) == pytest.approx(1.0, abs=1e-6)


def test_coloured_is_the_hue_rows_part_and_the_three_parts_add_up() -> None:
    rng = np.random.default_rng(11)
    pictures = [
        _cells((RED, 20), (GREY, 36), ((0.0, 0.0, 0.08), 30), (BLACK, 18)),
        _cells((BLACK, 144)),
        _cells((GREY, 144)),
        rng.random((144, 3)).astype(np.float32),
    ]
    for picture in pictures:
        table = ht.measure(picture, 0.07)
        assert ht.coloured(table) == pytest.approx(float(table.data[:HUE_ROWS, Col.N].sum()), abs=1e-7)
        assert ht.dark(table) + ht.neutral(table) + ht.coloured(table) == pytest.approx(1.0, abs=1e-4)
    assert ht.coloured(ht.measure(_cells((RED, 20), (GREY, 36), (BLACK, 88)), 0.07)) == pytest.approx(20 / 144)


# --- is_coloured -----------------------------------------------------------------------------------


def test_is_coloured_is_the_rule_measure_sorts_by() -> None:
    tint = _lch(0.7, 0.7 * 0.069, 200.0)  # chroma / L 0.069: neutral at 0.07
    vivid = _lch(0.7, 0.7 * 0.071, 200.0)  # 0.071: coloured at 0.07
    cells = _cells((tint, 1), (vivid, 1), (GREY, 1), ((0.0, 0.0, 0.1), 1), (RED, 1))  # the deep blue is dark
    assert ht.is_coloured(cells, 0.07).tolist() == [False, True, False, False, True]
    assert ht.is_coloured(cells, 0.05).tolist() == [True, True, False, False, True]  # grey (chroma 0) never
    empty = ht.is_coloured(np.zeros((0, 3), np.float32), 0.07)
    assert empty.shape == (0,) and empty.dtype == np.bool_
    rng = np.random.default_rng(12)
    for _ in range(50):
        picture = rng.random((40, 3)).astype(np.float32) * rng.random()
        for min_saturation in (0.02, 0.07, 0.3):
            table = ht.measure(picture, min_saturation)
            assert ht.coloured(table) == pytest.approx(ht.is_coloured(picture, min_saturation).mean(), abs=1e-6)


# --- slice_rows ------------------------------------------------------------------------------------


def test_slice_rows_centres_w_rows_on_the_centre_row_one_more_after_it_when_even() -> None:
    assert ht.slice_rows(100.0, 5.0).tolist() == [98, 99, 100, 101, 102]
    assert ht.slice_rows(100.9, 4.0).tolist() == [98, 99, 100, 101]  # floor of the centre; even: one more after
    assert ht.slice_rows(3.0, 22.0).tolist() == [352, 353, 354, 355, 356, 357, 358, 359, *range(0, 14)]
    assert ht.slice_rows(-1.0, 3.0).tolist() == [358, 359, 0]  # any finite centre, read mod 360
    assert ht.slice_rows(725.0, 1.0).tolist() == [5]
    assert ht.slice_rows(10.0, 21.6).size == 22 and ht.slice_rows(10.0, 0.6).tolist() == [10]
    whole = ht.slice_rows(10.0, 1000.0)
    assert sorted(whole.tolist()) == list(range(360)) and whole.dtype == np.intp


@pytest.mark.parametrize(("centre", "width"), [(np.nan, 22.0), (np.inf, 22.0), (10.0, np.nan), (10.0, -np.inf), (10.0, 0.4), (10.0, -3.0)])
def test_slice_rows_refuses_a_centre_or_width_that_is_not_finite_or_a_width_under_one_row(centre: float, width: float) -> None:
    with pytest.raises(ValueError):
        ht.slice_rows(centre, width)
