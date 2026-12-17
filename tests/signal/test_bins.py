"""rasl.signal.bins: binnings, windows of bins, and the slots layout's one encoder and one decoder."""

from __future__ import annotations

import math

import numpy as np
import pytest

from rasl.signal.bins import (
    PART_EPS,
    SLOT_COLUMNS,
    Binning,
    Candidate,
    SlotCol,
    SlotKind,
    assign,
    encode_slots,
    pick,
    slot_kind,
    slot_rows,
    slot_sums,
)

BINNINGS = [Binning(bins, circular) for bins in (5, 8, 360) for circular in (True, False)]
"""Every binning the pure functions are tested over: few bins, an even count, the hue wheel; both ends."""

NAN = math.nan


def _id(binning: Binning) -> str:
    return f"{binning.bins}-{'circular' if binning.circular else 'linear'}"


# --- Binning ---------------------------------------------------------------------------------------


def test_a_binning_has_at_least_one_bin_and_from_rows_takes_the_extras_off() -> None:
    assert Binning.from_rows(362, 2, True) == Binning(360, True)
    assert Binning.from_rows(8, 0, False) == Binning(8, False)
    for rows, extras in ((2, 2), (1, 3), (5, -1)):
        with pytest.raises(ValueError):
            Binning.from_rows(rows, extras, True)
    with pytest.raises(ValueError):
        Binning(0, True)


@pytest.mark.parametrize("binning", BINNINGS, ids=_id)
def test_centre_and_width_round_trip_through_float32(binning: Binning) -> None:
    for b in range(binning.bins):
        assert binning.bin(float(np.float32(binning.centre(b)))) == b
    for span in range(1, binning.bins + 1):
        assert binning.span(float(np.float32(binning.width(span)))) == span
    for bad in (-1, binning.bins):
        with pytest.raises(ValueError):
            binning.centre(bad)
    for bad in (0, binning.bins + 1):
        with pytest.raises(ValueError):
            binning.width(bad)


def test_span_rounds_half_to_even_and_stops_at_every_bin() -> None:
    five = Binning(5, True)
    assert five.span(0.7) == 4  # 3.5 bins: half to even
    assert five.span(0.5) == 2  # 2.5 bins
    assert five.span(0.9) == 4 and five.span(1.0) == 5 and five.span(7.0) == 5
    for bad in (0.09, 0.0, -0.5, NAN, math.inf):  # under one bin (0.45 rounds to 0), or not finite
        with pytest.raises(ValueError):
            five.span(bad)


@pytest.mark.parametrize("bins", [5, 8, 360])
def test_digitize_wraps_when_circular_and_clips_when_linear(bins: int) -> None:
    positions = np.array([-0.001, 0.0, 0.5, 0.999999, 1.0, 2.25, -1.5])
    circular = Binning(bins, True).digitize(positions)
    assert circular[0] == bins - 1 and circular[4] == 0  # -0.001 is the last bin; 1.0 the first again
    assert circular.tolist() == (np.floor(positions * bins).astype(int) % bins).tolist()
    linear = Binning(bins, False).digitize(positions)
    assert linear[0] == 0 and linear[4] == bins - 1  # both clip to the end they passed
    assert linear.tolist() == np.clip(np.floor(positions * bins).astype(int), 0, bins - 1).tolist()
    assert circular.shape == positions.shape and circular.dtype == np.intp
    assert Binning(bins, True).digitize(np.zeros((2, 3))).shape == (2, 3)
    assert Binning(bins, True).bin(-0.001) == bins - 1


def test_rows_are_the_old_slice_rows_in_turns() -> None:
    hue = Binning(360, True)
    assert hue.rows(100.5 / 360, 5 / 360).tolist() == [98, 99, 100, 101, 102]
    assert hue.rows(100.5 / 360, 4 / 360).tolist() == [98, 99, 100, 101]  # even: one more after the centre
    assert hue.rows(3.5 / 360, 22 / 360).tolist() == [*range(352, 360), *range(0, 14)]
    assert hue.rows(-0.5 / 360, 3 / 360).tolist() == [358, 359, 0]  # any finite centre, wrapped
    assert hue.rows(725.5 / 360, 1 / 360).tolist() == [5]
    assert hue.rows(10.5 / 360, 21.6 / 360).size == 22 and hue.rows(10.5 / 360, 0.6 / 360).tolist() == [10]
    assert sorted(hue.rows(10.5 / 360, 3.0).tolist()) == list(range(360))  # at most every bin
    for centre, width in ((NAN, 0.1), (math.inf, 0.1), (0.5, NAN), (0.5, 0.4 / 360)):
        with pytest.raises(ValueError):
            hue.rows(centre, width)


def test_a_linear_window_over_an_end_is_cut_there() -> None:
    eight = Binning(8, False)
    assert eight.rows(0.5 / 8, 3 / 8).tolist() == [0, 1]  # bin -1 is cut
    assert eight.rows(7.5 / 8, 4 / 8).tolist() == [5, 6, 7]  # bin 8 is cut
    assert eight.rows(3.5 / 8, 3 / 8).tolist() == [2, 3, 4]
    assert eight.rows(3.5 / 8, 1.0).tolist() == list(range(7))  # bins -1..6: -1 is cut
    assert eight.rows(4.5 / 8, 1.0).tolist() == list(range(8))  # the one centre whose 8 bins fit


@pytest.mark.parametrize("binning", BINNINGS, ids=_id)
def test_window_sums_are_the_sums_over_rows_and_linear_ones_that_do_not_fit_are_minus_inf(
    binning: Binning,
) -> None:
    values = np.random.default_rng(binning.bins).random(binning.bins)
    for span in range(1, binning.bins + 1, max(binning.bins // 12, 1)):
        sums = binning.window_sums(values, span)
        offsets = np.arange(-(span // 2), span - span // 2)
        for c in range(binning.bins):
            window = c + offsets
            if binning.circular:
                assert sums[c] == pytest.approx(values[window % binning.bins].sum()), (span, c)
            elif window[0] < 0 or window[-1] >= binning.bins:
                assert sums[c] == -np.inf, (span, c)
            else:
                rows = binning.rows(binning.centre(c), binning.width(span))
                assert sums[c] == pytest.approx(values[rows].sum()), (span, c)
    with pytest.raises(ValueError):
        binning.window_sums(values[:-1], 1)
    for bad in (0, binning.bins + 1):
        with pytest.raises(ValueError):
            binning.window_sums(values, bad)


def test_gap_is_the_short_way_round_or_the_plain_difference() -> None:
    hue, line = Binning(360, True), Binning(360, False)
    assert hue.gap(350, 10).tolist() == 20 and line.gap(350, 10).tolist() == 340
    assert hue.gap(np.array([0, 90, 180, 270]), 0).tolist() == [0, 90, 180, 90]
    assert line.gap(np.array([0, 90, 180, 270]), 0).tolist() == [0, 90, 180, 270]
    assert Binning(5, True).gap(4, 0).tolist() == 1 and Binning(5, True).gap(3, 0).tolist() == 2


# --- The slots layout ------------------------------------------------------------------------------


def test_slot_kind_reads_the_kind_column_alone() -> None:
    assert slot_kind(np.array([1, NAN, NAN])) is SlotKind.RANGE
    assert slot_kind(np.array([2.2, NAN, NAN])) is SlotKind.EXTRA
    assert slot_kind(np.array([1.6, 0.5, 0.1])) is SlotKind.EXTRA  # rounded
    for kind in (0, 3, 7, -1, NAN, math.inf):
        assert slot_kind(np.array([kind, 0.5, 0.1])) is SlotKind.EMPTY


def test_slot_rows_names_a_window_an_extra_row_or_nothing() -> None:
    hue = Binning(360, True)
    assert slot_rows(np.array([1, 100.5 / 360, 5 / 360]), hue, 2).tolist() == [98, 99, 100, 101, 102]
    assert slot_rows(np.array([2, 0, NAN]), hue, 2).tolist() == [360]
    assert slot_rows(np.array([2, 1, NAN]), hue, 2).tolist() == [361]
    assert slot_rows(np.array([2, 0.8, NAN]), hue, 2).tolist() == [361]  # the index rounds
    assert slot_rows(np.array([0, NAN, NAN]), hue, 2).size == 0


@pytest.mark.parametrize(
    "slot",
    [
        [1, 29, 40],  # an old degree literal: its centre is past 1
        [1, 0.5, 0],  # no width
        [1, 0.5, 1.2],  # wider than the whole range
        [1, NAN, 0.1],
        [1, 0.5, NAN],
        [1, 1.0, 0.1],  # a centre is under 1
        [1, -0.01, 0.1],
        [1, 0.5, 0.001],  # under one bin
        [2, 2, NAN],  # past the two extra rows
        [2, -1, NAN],
        [2, NAN, NAN],
        [7, 0.5, 0.1],
        [NAN, 0.5, 0.1],
        [1, math.inf, 0.1],
    ],
)
def test_a_malformed_slot_names_no_rows_and_never_raises(slot: list[float]) -> None:
    assert slot_rows(np.asarray(slot, dtype=np.float64), Binning(360, True), 2).size == 0


@pytest.mark.parametrize(
    ("binning", "extras"), [(Binning(360, True), 2), (Binning(8, False), 1)], ids=["hue", "linear-8"]
)
def test_what_encode_slots_writes_slot_rows_reads_back_as_the_window_that_was_scored(
    binning: Binning, extras: int
) -> None:
    rng = np.random.default_rng(binning.bins)
    for span in range(1, binning.bins + 1, max(binning.bins // 9, 1)):
        held: list[int | None] = [None, *range(binning.bins, binning.bins + extras)]
        held += [int(b) for b in rng.integers(0, binning.bins, 6)]
        slots = encode_slots(held, binning, span)
        assert slots.shape == (len(held), SLOT_COLUMNS) and slots.dtype == np.float32
        offsets = np.arange(-(span // 2), span - span // 2)
        for j, row in enumerate(held):
            got = slot_rows(slots[j], binning, extras).tolist()
            if row is None:
                assert got == [] and slot_kind(slots[j]) is SlotKind.EMPTY
            elif row >= binning.bins:
                assert got == [row] and slots[j, SlotCol.CENTRE] == row - binning.bins
                assert np.isnan(slots[j, SlotCol.WIDTH])
            else:
                window = row + offsets  # the window window_sums scored for centre row
                expected = (
                    window % binning.bins
                    if binning.circular
                    else window[(window >= 0) & (window < binning.bins)]
                )
                assert got == expected.tolist(), (span, row)


def test_encode_slots_writes_the_layout_and_refuses_a_bad_span_or_row() -> None:
    hue = Binning(360, True)
    slots = encode_slots([29, 360, None], hue, 22)
    np.testing.assert_array_equal(slots[0], np.float32([1, 29.5 / 360, 22 / 360]))
    assert slots[1, 0] == 2 and slots[1, 1] == 0 and np.isnan(slots[1, 2])
    assert slots[2, 0] == 0 and np.isnan(slots[2, 1:]).all()
    for span in (0, 361):
        with pytest.raises(ValueError):
            encode_slots([1], hue, span)
    with pytest.raises(ValueError):
        encode_slots([-1], hue, 5)
    assert encode_slots([], hue, 5).shape == (0, 3)


def test_slot_sums_are_the_brute_force_sums_zeros_for_an_empty_slot_and_overlaps_count_twice() -> None:
    hue = Binning(360, True)
    table = np.random.default_rng(4).random((362, 7))
    slots = np.array(
        [[1, 100.5 / 360, 40 / 360], [1, 110.5 / 360, 40 / 360], [2, 1, NAN], [0, NAN, NAN], [1, 29, 40]]
    )
    sums = slot_sums(table, slots, hue)
    assert sums.shape == (5, 7)
    np.testing.assert_allclose(sums[0], table[np.arange(80, 120)].sum(axis=0))
    np.testing.assert_allclose(sums[1], table[np.arange(90, 130)].sum(axis=0))  # bins 90..119 in both
    np.testing.assert_allclose(sums[2], table[361])
    assert np.array_equal(sums[3:], np.zeros((2, 7)))  # empty, and an old degree literal
    eight = Binning(8, False)
    small = np.arange(27.0).reshape(9, 3)  # 8 bins and an extra row
    np.testing.assert_allclose(
        slot_sums(small, np.array([[1, 0.5 / 8, 3 / 8], [2, 0, NAN]]), eight),
        [small[:2].sum(axis=0), small[8]],
    )
    assert slot_sums(table, np.zeros((0, 3)), hue).shape == (0, 7)
    with pytest.raises(ValueError):
        slot_sums(table[:359], slots, hue)
    with pytest.raises(ValueError):
        slot_sums(table, slots[:, :2], hue)


# --- The slot decision: pick and assign --------------------------------------------------------------

HUE = Binning(360, True)
"""The hue wheel's bins."""


def _rows(bins: int, extras: int = 0, **values: float) -> np.ndarray:
    """``bins + extras`` values, 0 but for ``b<i>=v`` (bin i) and ``e<i>=v`` (extra row i)."""
    out = np.zeros(bins + extras)
    for name, value in values.items():
        out[int(name[1:]) + (bins if name[0] == "e" else 0)] = value
    return out


def _pick(
    cover: np.ndarray, binning: Binning, score: np.ndarray | None = None, **settings: object
) -> list[Candidate]:
    """``pick`` with today's defaults (count 1, span 22 or the binning's, min_coverage 0.03, stickiness 1.2)."""
    count = int(settings.pop("count", 1))  # type: ignore[call-overload]
    options: dict[str, object] = {"span": min(22, binning.bins), "min_coverage": 0.03, "stickiness": 1.2}
    options.update(settings)
    shown = options.pop("shown", [None] * count)
    return pick(cover, cover if score is None else score, binning, count=count, shown=shown, **options)  # type: ignore[arg-type]


def test_a_window_is_centred_on_its_score_among_windows_of_equal_score() -> None:
    # Every window of 22 bins holding bin 100 scores the same; the triangle tie-break centres it there
    one = _rows(360, 2, b100=1.0)
    assert _pick(one, HUE) == [Candidate(100, None)]
    assert _pick(_rows(360, 2, b3=1.0), HUE) == [Candidate(3, None)]  # also across the 0 line
    assert _pick(_rows(8, 0, b4=1.0), Binning(8, False), span=3) == [Candidate(4, None)]


def test_windows_are_ranked_by_score_spaced_a_span_apart_and_cover_gates_them() -> None:
    cover = _rows(360, 2, b100=0.5, b110=0.2, b200=0.3)
    got = _pick(cover, HUE, count=3)
    assert [c.row for c in got] == [
        100,
        200,
    ]  # 100 and 110 share one window (centred on the stronger); none nearer
    score = _rows(360, 2, b100=0.5, b110=0.2, b200=2.0)
    assert [c.row for c in _pick(cover, HUE, score, count=3)] == [200, 100]  # ranked by score, gated by cover
    assert [c.row for c in _pick(cover, HUE, count=3, min_coverage=0.4)] == [100]  # 200's 0.3 is under 0.4


def test_negative_cover_and_score_count_as_zero() -> None:
    cover = _rows(360, 2, b100=0.5, b200=-5.0)
    assert _pick(cover, HUE, count=2) == [Candidate(100, None)]
    assert _pick(cover, HUE, _rows(360, 2, b100=0.5, b200=-5.0), count=2) == [Candidate(100, None)]


def test_nothing_lit_picks_nothing_and_a_lit_part_under_the_limit_is_taken_anyway() -> None:
    assert _pick(np.zeros(362), HUE, count=4) == []
    assert _pick(_rows(360, 2, b100=5e-7), HUE, count=4) == []  # 5e-7 lit: at or under PART_EPS
    assert PART_EPS == 1e-6
    assert _pick(_rows(360, 2, b100=0.01, b200=0.02), HUE, count=4) == [
        Candidate(200, None)
    ]  # the best one anyway
    assert _pick(_rows(360, 2, e0=0.01), HUE, count=4) == [Candidate(360, None)]  # an extra row alone, too
    assert _pick(_rows(360, 2, e1=0.01), HUE, count=4) == [Candidate(361, None)]


def test_a_part_measured_elsewhere_gates_in_place_of_the_cover_sum() -> None:
    # 5e-7 of cover with a part of 0.5: the part decides, and the window is taken
    assert _pick(_rows(360, 2, b100=5e-7), HUE, count=4, part=0.5) == [Candidate(100, None)]
    # a part at or under PART_EPS empties every slot whatever the cover holds
    assert _pick(_rows(360, 2, b100=0.5), HUE, count=4, part=PART_EPS) == []
    # a lit part over the limit with no window over 1e-9 still picks nothing
    assert _pick(np.zeros(362), HUE, count=4, part=0.5) == []


def test_an_extra_row_competes_alone_with_its_own_score() -> None:
    cover = _rows(360, 2, b100=0.4, e0=0.5)
    assert _pick(cover, HUE, count=2) == [Candidate(360, None), Candidate(100, None)]
    assert _pick(cover, HUE, _rows(360, 2, b100=0.4, e0=0.1), count=2) == [
        Candidate(100, None),
        Candidate(360, None),
    ]
    assert _pick(_rows(360, 2, b100=0.4, e0=0.02), HUE, count=2) == [
        Candidate(100, None)
    ]  # under min_coverage


def test_a_shown_extra_row_keeps_its_stickiness_margin() -> None:
    eight = Binning(8, True)
    cover = _rows(8, 1, b2=0.5, e0=0.45)
    assert _pick(cover, eight, span=1) == [Candidate(2, None)]  # unshown, the bin wins
    assert _pick(cover, eight, span=1, shown=[8]) == [Candidate(8, 0)]  # shown: 0.45 x 1.2 beats 0.5
    faint = _rows(8, 1, b2=0.5, e0=0.026)  # under min_coverage 0.03, over it with the margin
    assert _pick(faint, eight, span=1, count=2) == [Candidate(2, None)]
    assert _pick(faint, eight, span=1, count=2, shown=[None, 8]) == [Candidate(2, None), Candidate(8, 1)]


def test_a_shown_window_stays_until_a_near_one_beats_it_by_stickiness_or_goes() -> None:
    cover = _rows(360, 2, b100=0.5, b125=0.55)  # no 22-bin window holds both
    assert _pick(cover, HUE, shown=[100]) == [Candidate(100, 0)]  # 0.55 < 1.2 x 0.5: it stays
    stronger = _rows(360, 2, b100=0.4, b125=0.55)
    # 0.55 > 1.2 x 0.4: it moves, keeping its row, to the best window within 22 bins (as centred on 125 as it can)
    assert _pick(stronger, HUE, shown=[100]) == [Candidate(122, 0)]
    gone = _rows(360, 2, b100=0.0, b300=0.55)
    assert _pick(gone, HUE, shown=[100]) == [Candidate(300, None)]  # nothing near: gone, and a new one comes


def test_a_shown_window_whose_place_a_stronger_slot_took_moves_keeping_its_row() -> None:
    sixteen = Binning(16, True)
    cover = _rows(16, 0, b11=0.3, b14=0.4)  # a span of 3: window c holds bins c - 1..c + 1
    # Rows 0 (at 10) and 1 (at 12) both hold 0.3; row 0 goes first and moves to 13 (0.4 > 1.2 x 0.3), which
    # blocks 11..15. Row 1's own place is blocked, so it moves to the best place left near it (10: bins 9..11),
    # keeping its row, though no window beats it by stickiness
    got = _pick(cover, sixteen, span=3, count=2, shown=[10, 12])
    assert got == [Candidate(13, 0), Candidate(10, 1)]


def test_a_linear_tie_break_counts_nothing_past_the_ends() -> None:
    # A span of 2: window c holds bins c - 1..c. Windows 6 and 7 both hold bin 6's 1; the triangle around 7 reaches
    # past the last bin, where a linear binning has nothing (wrapping would add bin 0's 2 and take 7)
    values = np.array([2, 0, 0, 0, 0, 0, 1, 0], dtype=np.float64)
    got = _pick(values, Binning(8, False), span=2, count=2, min_coverage=0.0)
    assert got == [Candidate(1, None), Candidate(6, None)]


@pytest.mark.parametrize("extras", [0, 1])
def test_a_linear_binning_takes_only_windows_that_fit_and_nothing_wraps(extras: int) -> None:
    eight = Binning(8, False)
    assert _pick(_rows(8, extras, b0=1.0), eight, span=3) == [
        Candidate(1, None)
    ]  # centre 0's window does not fit
    assert _pick(_rows(8, extras, b7=1.0), eight, span=3) == [Candidate(6, None)]
    ends = _rows(8, extras, b0=0.4, b7=0.4)  # circular, one window would hold both
    assert sorted(c.row for c in _pick(ends, eight, span=3, count=2)) == [1, 6]  # 5 bins apart, |a - b|
    if extras:
        both = _rows(8, 1, b3=0.3, e0=0.5)
        assert _pick(both, eight, span=3, count=2) == [Candidate(8, None), Candidate(3, None)]


def test_pick_refuses_rows_that_do_not_fit() -> None:
    with pytest.raises(ValueError):
        pick(
            np.zeros(362),
            np.zeros(361),
            HUE,
            count=1,
            span=22,
            min_coverage=0.03,
            stickiness=1.2,
            shown=[None],
        )
    with pytest.raises(ValueError):
        pick(
            np.zeros(359),
            np.zeros(359),
            HUE,
            count=1,
            span=22,
            min_coverage=0.03,
            stickiness=1.2,
            shown=[None],
        )
    with pytest.raises(ValueError):
        pick(
            np.zeros(362),
            np.zeros(362),
            HUE,
            count=2,
            span=22,
            min_coverage=0.03,
            stickiness=1.2,
            shown=[None],
        )


def test_a_kept_slot_stays_in_its_row_and_a_new_window_takes_the_nearest_row_a_window_freed() -> None:
    assert assign([Candidate(120, 0)], [100], HUE) == [120]
    # 100 and 200 go; 195 takes 200's row, the nearest window freed
    assert assign([Candidate(360, 1), Candidate(195, None)], [100, 360, 200], HUE) == [None, 360, 195]
    assert assign([Candidate(100, None)], [90, 110], HUE) == [100, None]  # a tie: the lower row
    assert assign([Candidate(5, None)], [350, 100], HUE) == [5, None]  # nearest the short way round
    assert assign([Candidate(5, None)], [350, 100], Binning(360, False)) == [None, 5]  # or by |a - b|


def test_a_new_extra_row_takes_the_row_that_held_it_else_another_extra_rows() -> None:
    assert assign([Candidate(100, 1), Candidate(360, None)], [361, 100, 360], HUE) == [None, 100, 360]
    assert assign([Candidate(100, 0), Candidate(360, None)], [100, None, 361], HUE) == [100, None, 360]


def test_a_new_slot_never_prefers_a_row_the_other_kind_freed_and_else_takes_the_lowest_free() -> None:
    assert assign([Candidate(50, None)], [None, 360, 200], HUE) == [
        None,
        None,
        50,
    ]  # 200's row, not the extra's
    assert assign([Candidate(200, 2), Candidate(50, None)], [None, 360, 200], HUE) == [50, None, 200]
    assert assign([Candidate(360, None)], [None, 100, None], HUE) == [360, None, None]
    assert assign([], [100, 360], HUE) == [None, None]


def test_assign_refuses_more_slots_than_rows_or_two_in_one_row() -> None:
    with pytest.raises(ValueError):
        assign([Candidate(1, None), Candidate(100, None)], [None], HUE)
    with pytest.raises(ValueError):
        assign([Candidate(1, 0), Candidate(100, 0)], [1, None], HUE)
