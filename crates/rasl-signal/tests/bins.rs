//! Ports of `tests/signal/test_bins.py`, by name.
#![allow(clippy::needless_range_loop)]

use ndarray::{array, s, Array2};
use rasl_signal::bins::*;
use rasl_signal::rng::Generator;

const NAN: f64 = f64::NAN;
const INF: f64 = f64::INFINITY;

fn binnings() -> Vec<Binning> {
    let mut out = Vec::new();
    for bins in [5, 8, 360] {
        for circular in [true, false] {
            out.push(Binning::new(bins, circular).unwrap());
        }
    }
    out
}

fn hue() -> Binning {
    Binning::new(360, true).unwrap()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-12 * b.abs().max(1.0)
}

// --- Binning ---

#[test]
fn test_a_binning_has_at_least_one_bin_and_from_rows_takes_the_extras_off() {
    assert_eq!(
        Binning::from_rows(362, 2, true).unwrap(),
        Binning::new(360, true).unwrap()
    );
    assert_eq!(
        Binning::from_rows(8, 0, false).unwrap(),
        Binning::new(8, false).unwrap()
    );
    for (rows, extras) in [(2, 2), (1, 3), (5, -1)] {
        assert!(Binning::from_rows(rows, extras, true).is_err());
    }
    assert!(Binning::new(0, true).is_err());
}

#[test]
fn test_centre_and_width_round_trip_through_float32() {
    for b in binnings() {
        let n = b.bins() as i64;
        for i in 0..n {
            assert_eq!(b.bin(f64::from(b.centre(i).unwrap() as f32)), i as usize);
        }
        for span in 1..=n {
            assert_eq!(
                b.span(f64::from(b.width(span).unwrap() as f32)).unwrap(),
                span as usize
            );
        }
        for bad in [-1, n] {
            assert!(b.centre(bad).is_err());
        }
        for bad in [0, n + 1] {
            assert!(b.width(bad).is_err());
        }
    }
}

#[test]
fn test_span_rounds_half_to_even_and_stops_at_every_bin() {
    let five = Binning::new(5, true).unwrap();
    assert_eq!(five.span(0.7).unwrap(), 4);
    assert_eq!(five.span(0.5).unwrap(), 2);
    assert_eq!(five.span(0.9).unwrap(), 4);
    assert_eq!(five.span(1.0).unwrap(), 5);
    assert_eq!(five.span(7.0).unwrap(), 5);
    for bad in [0.09, 0.0, -0.5, NAN, INF] {
        assert!(five.span(bad).is_err(), "{bad}");
    }
}

#[test]
fn test_digitize_wraps_when_circular_and_clips_when_linear() {
    let positions = [-0.001, 0.0, 0.5, 0.999999, 1.0, 2.25, -1.5];
    for bins in [5i64, 8, 360] {
        let circular = Binning::new(bins, true).unwrap().digitize(&positions);
        assert_eq!(circular[0], bins as usize - 1);
        assert_eq!(circular[4], 0);
        let expected: Vec<usize> = positions
            .iter()
            .map(|p| ((p * bins as f64).floor() as i64).rem_euclid(bins) as usize)
            .collect();
        assert_eq!(circular, expected);
        let linear = Binning::new(bins, false).unwrap().digitize(&positions);
        assert_eq!(linear[0], 0);
        assert_eq!(linear[4], bins as usize - 1);
        let expected: Vec<usize> = positions
            .iter()
            .map(|p| ((p * bins as f64).floor() as i64).clamp(0, bins - 1) as usize)
            .collect();
        assert_eq!(linear, expected);
        assert_eq!(
            Binning::new(bins, true).unwrap().bin(-0.001),
            bins as usize - 1
        );
    }
}

#[test]
fn test_rows_are_the_old_slice_rows_in_turns() {
    let h = hue();
    assert_eq!(
        h.rows(100.5 / 360.0, 5.0 / 360.0).unwrap(),
        vec![98, 99, 100, 101, 102]
    );
    assert_eq!(
        h.rows(100.5 / 360.0, 4.0 / 360.0).unwrap(),
        vec![98, 99, 100, 101]
    );
    let wrap: Vec<usize> = (352..360).chain(0..14).collect();
    assert_eq!(h.rows(3.5 / 360.0, 22.0 / 360.0).unwrap(), wrap);
    assert_eq!(
        h.rows(-0.5 / 360.0, 3.0 / 360.0).unwrap(),
        vec![358, 359, 0]
    );
    assert_eq!(h.rows(725.5 / 360.0, 1.0 / 360.0).unwrap(), vec![5]);
    assert_eq!(h.rows(10.5 / 360.0, 21.6 / 360.0).unwrap().len(), 22);
    assert_eq!(h.rows(10.5 / 360.0, 0.6 / 360.0).unwrap(), vec![10]);
    let mut all = h.rows(10.5 / 360.0, 3.0).unwrap();
    all.sort_unstable();
    assert_eq!(all, (0..360).collect::<Vec<_>>());
    for (centre, width) in [(NAN, 0.1), (INF, 0.1), (0.5, NAN), (0.5, 0.4 / 360.0)] {
        assert!(h.rows(centre, width).is_err());
    }
}

#[test]
fn test_a_linear_window_over_an_end_is_cut_there() {
    let eight = Binning::new(8, false).unwrap();
    assert_eq!(eight.rows(0.5 / 8.0, 3.0 / 8.0).unwrap(), vec![0, 1]);
    assert_eq!(eight.rows(7.5 / 8.0, 4.0 / 8.0).unwrap(), vec![5, 6, 7]);
    assert_eq!(eight.rows(3.5 / 8.0, 3.0 / 8.0).unwrap(), vec![2, 3, 4]);
    assert_eq!(
        eight.rows(3.5 / 8.0, 1.0).unwrap(),
        (0..7).collect::<Vec<_>>()
    );
    assert_eq!(
        eight.rows(4.5 / 8.0, 1.0).unwrap(),
        (0..8).collect::<Vec<_>>()
    );
}

#[test]
fn test_window_sums_are_the_sums_over_rows_and_linear_ones_that_do_not_fit_are_minus_inf() {
    for b in binnings() {
        let n = b.bins();
        let values = Generator::new(n as u128).random_f64_n(n);
        let step = (n / 12).max(1);
        for span in (1..=n).step_by(step) {
            let sums = b.window_sums(&values, span as i64).unwrap();
            let offsets: Vec<i64> = (-(span as i64 / 2)..(span as i64 - span as i64 / 2)).collect();
            for c in 0..n {
                let window: Vec<i64> = offsets.iter().map(|o| c as i64 + o).collect();
                if b.circular() {
                    let total: f64 = window
                        .iter()
                        .map(|w| values[w.rem_euclid(n as i64) as usize])
                        .sum();
                    assert!(close(sums[c], total), "{span} {c}");
                } else if window[0] < 0 || *window.last().unwrap() >= n as i64 {
                    assert_eq!(sums[c], f64::NEG_INFINITY, "{span} {c}");
                } else {
                    let rows = b
                        .rows(b.centre(c as i64).unwrap(), b.width(span as i64).unwrap())
                        .unwrap();
                    let total: f64 = rows.iter().map(|&r| values[r]).sum();
                    assert!(close(sums[c], total), "{span} {c}");
                }
            }
        }
        assert!(b.window_sums(&values[..n - 1], 1).is_err());
        for bad in [0, n as i64 + 1] {
            assert!(b.window_sums(&values, bad).is_err());
        }
    }
}

#[test]
fn test_gap_is_the_short_way_round_or_the_plain_difference() {
    let (h, line) = (hue(), Binning::new(360, false).unwrap());
    assert_eq!(h.gap(350, 10), 20);
    assert_eq!(line.gap(350, 10), 340);
    assert_eq!([0, 90, 180, 270].map(|a| h.gap(a, 0)), [0, 90, 180, 90]);
    assert_eq!([0, 90, 180, 270].map(|a| line.gap(a, 0)), [0, 90, 180, 270]);
    let five = Binning::new(5, true).unwrap();
    assert_eq!(five.gap(4, 0), 1);
    assert_eq!(five.gap(3, 0), 2);
}

// --- The slots layout ---

#[test]
fn test_slot_kind_reads_the_kind_column_alone() {
    assert_eq!(slot_kind(&[1.0, NAN, NAN]), SlotKind::Range);
    assert_eq!(slot_kind(&[2.2, NAN, NAN]), SlotKind::Extra);
    assert_eq!(slot_kind(&[1.6, 0.5, 0.1]), SlotKind::Extra);
    for kind in [0.0, 3.0, 7.0, -1.0, NAN, INF] {
        assert_eq!(slot_kind(&[kind, 0.5, 0.1]), SlotKind::Empty);
    }
}

#[test]
fn test_slot_rows_names_a_window_an_extra_row_or_nothing() {
    let h = hue();
    assert_eq!(
        slot_rows(&[1.0, 100.5 / 360.0, 5.0 / 360.0], &h, 2),
        vec![98, 99, 100, 101, 102]
    );
    assert_eq!(slot_rows(&[2.0, 0.0, NAN], &h, 2), vec![360]);
    assert_eq!(slot_rows(&[2.0, 1.0, NAN], &h, 2), vec![361]);
    assert_eq!(slot_rows(&[2.0, 0.8, NAN], &h, 2), vec![361]);
    assert!(slot_rows(&[0.0, NAN, NAN], &h, 2).is_empty());
}

#[test]
fn test_a_malformed_slot_names_no_rows_and_never_raises() {
    for slot in [
        [1.0, 29.0, 40.0],
        [1.0, 0.5, 0.0],
        [1.0, 0.5, 1.2],
        [1.0, NAN, 0.1],
        [1.0, 0.5, NAN],
        [1.0, 1.0, 0.1],
        [1.0, -0.01, 0.1],
        [1.0, 0.5, 0.001],
        [2.0, 2.0, NAN],
        [2.0, -1.0, NAN],
        [2.0, NAN, NAN],
        [7.0, 0.5, 0.1],
        [NAN, 0.5, 0.1],
        [1.0, INF, 0.1],
    ] {
        assert!(slot_rows(&slot, &hue(), 2).is_empty(), "{slot:?}");
    }
}

#[test]
fn test_what_encode_slots_writes_slot_rows_reads_back_as_the_window_that_was_scored() {
    for (b, extras) in [(hue(), 2usize), (Binning::new(8, false).unwrap(), 1)] {
        let n = b.bins();
        let mut rng = Generator::new(n as u128);
        for span in (1..=n).step_by((n / 9).max(1)) {
            let mut held: Vec<Option<i64>> = vec![None];
            held.extend((n..n + extras).map(|r| Some(r as i64)));
            held.extend(rng.integers(0, n as i64, 6).unwrap().into_iter().map(Some));
            let slots = encode_slots(&held, &b, span as i64).unwrap();
            assert_eq!(slots.dim(), (held.len(), SLOT_COLUMNS));
            let offsets: Vec<i64> = (-(span as i64 / 2)..(span as i64 - span as i64 / 2)).collect();
            for (j, row) in held.iter().enumerate() {
                let slot: Vec<f64> = slots.row(j).iter().map(|&v| f64::from(v)).collect();
                let got = slot_rows(&slot, &b, extras);
                match row {
                    None => {
                        assert!(got.is_empty());
                        assert_eq!(slot_kind(&slot), SlotKind::Empty);
                    }
                    Some(row) if *row as usize >= n => {
                        assert_eq!(got, vec![*row as usize]);
                        assert_eq!(slot[1], (*row as usize - n) as f64);
                        assert!(slot[2].is_nan());
                    }
                    Some(row) => {
                        let expected: Vec<usize> = offsets
                            .iter()
                            .map(|o| row + o)
                            .filter_map(|w| {
                                if b.circular() {
                                    Some(w.rem_euclid(n as i64) as usize)
                                } else if (0..n as i64).contains(&w) {
                                    Some(w as usize)
                                } else {
                                    None
                                }
                            })
                            .collect();
                        assert_eq!(got, expected, "{span} {row}");
                    }
                }
            }
        }
    }
}

#[test]
fn test_encode_slots_writes_the_layout_and_refuses_a_bad_span_or_row() {
    let h = hue();
    let slots = encode_slots(&[Some(29), Some(360), None], &h, 22).unwrap();
    assert_eq!(
        slots.row(0).to_vec(),
        vec![1.0, (29.5f64 / 360.0) as f32, (22.0f64 / 360.0) as f32]
    );
    assert_eq!(slots[[1, 0]], 2.0);
    assert_eq!(slots[[1, 1]], 0.0);
    assert!(slots[[1, 2]].is_nan());
    assert_eq!(slots[[2, 0]], 0.0);
    assert!(slots[[2, 1]].is_nan() && slots[[2, 2]].is_nan());
    for span in [0, 361] {
        assert!(encode_slots(&[Some(1)], &h, span).is_err());
    }
    assert!(encode_slots(&[Some(-1)], &h, 5).is_err());
    assert_eq!(encode_slots(&[], &h, 5).unwrap().dim(), (0, 3));
}

#[test]
fn test_slot_sums_are_the_brute_force_sums_zeros_for_an_empty_slot_and_overlaps_count_twice() {
    let h = hue();
    let mut rng = Generator::new(4);
    let table = Array2::from_shape_vec((362, 7), rng.random_f64_n(362 * 7)).unwrap();
    let slots = array![
        [1.0, 100.5 / 360.0, 40.0 / 360.0],
        [1.0, 110.5 / 360.0, 40.0 / 360.0],
        [2.0, 1.0, NAN],
        [0.0, NAN, NAN],
        [1.0, 29.0, 40.0]
    ];
    let sums = slot_sums(table.view(), slots.view(), &h).unwrap();
    assert_eq!(sums.dim(), (5, 7));
    let brute = |rows: std::ops::Range<usize>| table.slice(s![rows, ..]).sum_axis(ndarray::Axis(0));
    for c in 0..7 {
        assert!(close(sums[[0, c]], brute(80..120)[c]));
        assert!(close(sums[[1, c]], brute(90..130)[c]));
        assert!(close(sums[[2, c]], table[[361, c]]));
    }
    assert!(sums.slice(s![3.., ..]).iter().all(|&v| v == 0.0));
    let eight = Binning::new(8, false).unwrap();
    let small = Array2::from_shape_vec((9, 3), (0..27).map(f64::from).collect()).unwrap();
    let got = slot_sums(
        small.view(),
        array![[1.0, 0.5 / 8.0, 3.0 / 8.0], [2.0, 0.0, NAN]].view(),
        &eight,
    )
    .unwrap();
    let first = small.slice(s![..2, ..]).sum_axis(ndarray::Axis(0));
    assert_eq!(got.row(0), first);
    assert_eq!(got.row(1), small.row(8));
    assert_eq!(
        slot_sums(table.view(), Array2::<f64>::zeros((0, 3)).view(), &h)
            .unwrap()
            .dim(),
        (0, 7)
    );
    assert!(slot_sums(table.slice(s![..359, ..]), slots.view(), &h).is_err());
    assert!(slot_sums(table.view(), slots.slice(s![.., ..2]), &h).is_err());
}

// --- The slot decision: pick and assign ---

/// `bins + extras` values, 0 but for ("b", i, v) (bin i) and ("e", i, v) (extra row i).
fn rows(bins: usize, extras: usize, values: &[(&str, usize, f64)]) -> Vec<f64> {
    let mut out = vec![0.0; bins + extras];
    for &(kind, i, v) in values {
        out[i + if kind == "e" { bins } else { 0 }] = v;
    }
    out
}

struct Settings {
    count: usize,
    span: Option<usize>,
    min_coverage: f64,
    stickiness: f64,
    shown: Option<Vec<Option<usize>>>,
    part: Option<f64>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            count: 1,
            span: None,
            min_coverage: 0.03,
            stickiness: 1.2,
            shown: None,
            part: None,
        }
    }
}

fn c(row: usize, held: Option<usize>) -> Candidate {
    Candidate { row, held }
}

/// `pick` with today's defaults (count 1, span 22 or the binning's, min_coverage 0.03, stickiness 1.2).
fn pick_(cover: &[f64], b: &Binning, score: Option<&[f64]>, s: Settings) -> Vec<Candidate> {
    let rules = PickRules {
        count: s.count,
        span: s.span.unwrap_or(22.min(b.bins())),
        min_coverage: s.min_coverage,
        stickiness: s.stickiness,
    };
    let shown = s.shown.unwrap_or_else(|| vec![None; s.count]);
    pick(cover, score.unwrap_or(cover), b, rules, &shown, s.part).unwrap()
}

fn rows_of(got: &[Candidate]) -> Vec<usize> {
    got.iter().map(|c| c.row).collect()
}

#[test]
fn test_a_window_is_centred_on_its_score_among_windows_of_equal_score() {
    let h = hue();
    assert_eq!(
        pick_(
            &rows(360, 2, &[("b", 100, 1.0)]),
            &h,
            None,
            Settings::default()
        ),
        vec![c(100, None)]
    );
    assert_eq!(
        pick_(
            &rows(360, 2, &[("b", 3, 1.0)]),
            &h,
            None,
            Settings::default()
        ),
        vec![c(3, None)]
    );
    let eight = Binning::new(8, false).unwrap();
    let got = pick_(
        &rows(8, 0, &[("b", 4, 1.0)]),
        &eight,
        None,
        Settings {
            span: Some(3),
            ..Default::default()
        },
    );
    assert_eq!(got, vec![c(4, None)]);
}

#[test]
fn test_windows_are_ranked_by_score_spaced_a_span_apart_and_cover_gates_them() {
    let h = hue();
    let cover = rows(360, 2, &[("b", 100, 0.5), ("b", 110, 0.2), ("b", 200, 0.3)]);
    assert_eq!(
        rows_of(&pick_(
            &cover,
            &h,
            None,
            Settings {
                count: 3,
                ..Default::default()
            }
        )),
        vec![100, 200]
    );
    let score = rows(360, 2, &[("b", 100, 0.5), ("b", 110, 0.2), ("b", 200, 2.0)]);
    assert_eq!(
        rows_of(&pick_(
            &cover,
            &h,
            Some(&score),
            Settings {
                count: 3,
                ..Default::default()
            }
        )),
        vec![200, 100]
    );
    let got = pick_(
        &cover,
        &h,
        None,
        Settings {
            count: 3,
            min_coverage: 0.4,
            ..Default::default()
        },
    );
    assert_eq!(rows_of(&got), vec![100]);
}

#[test]
fn test_negative_cover_and_score_count_as_zero() {
    let h = hue();
    let cover = rows(360, 2, &[("b", 100, 0.5), ("b", 200, -5.0)]);
    assert_eq!(
        pick_(
            &cover,
            &h,
            None,
            Settings {
                count: 2,
                ..Default::default()
            }
        ),
        vec![c(100, None)]
    );
    let score = cover.clone();
    assert_eq!(
        pick_(
            &cover,
            &h,
            Some(&score),
            Settings {
                count: 2,
                ..Default::default()
            }
        ),
        vec![c(100, None)]
    );
}

#[test]
fn test_nothing_lit_picks_nothing_and_a_lit_part_under_the_limit_is_taken_anyway() {
    let h = hue();
    let four = || Settings {
        count: 4,
        ..Default::default()
    };
    assert!(pick_(&vec![0.0; 362], &h, None, four()).is_empty());
    assert!(pick_(&rows(360, 2, &[("b", 100, 5e-7)]), &h, None, four()).is_empty());
    assert_eq!(PART_EPS, 1e-6);
    assert_eq!(
        pick_(
            &rows(360, 2, &[("b", 100, 0.01), ("b", 200, 0.02)]),
            &h,
            None,
            four()
        ),
        vec![c(200, None)]
    );
    assert_eq!(
        pick_(&rows(360, 2, &[("e", 0, 0.01)]), &h, None, four()),
        vec![c(360, None)]
    );
    assert_eq!(
        pick_(&rows(360, 2, &[("e", 1, 0.01)]), &h, None, four()),
        vec![c(361, None)]
    );
}

#[test]
fn test_a_part_measured_elsewhere_gates_in_place_of_the_cover_sum() {
    let h = hue();
    let with = |part| Settings {
        count: 4,
        part: Some(part),
        ..Default::default()
    };
    assert_eq!(
        pick_(&rows(360, 2, &[("b", 100, 5e-7)]), &h, None, with(0.5)),
        vec![c(100, None)]
    );
    assert!(pick_(&rows(360, 2, &[("b", 100, 0.5)]), &h, None, with(PART_EPS)).is_empty());
    assert!(pick_(&vec![0.0; 362], &h, None, with(0.5)).is_empty());
}

#[test]
fn test_an_extra_row_competes_alone_with_its_own_score() {
    let h = hue();
    let two = || Settings {
        count: 2,
        ..Default::default()
    };
    let cover = rows(360, 2, &[("b", 100, 0.4), ("e", 0, 0.5)]);
    assert_eq!(
        pick_(&cover, &h, None, two()),
        vec![c(360, None), c(100, None)]
    );
    let score = rows(360, 2, &[("b", 100, 0.4), ("e", 0, 0.1)]);
    assert_eq!(
        pick_(&cover, &h, Some(&score), two()),
        vec![c(100, None), c(360, None)]
    );
    assert_eq!(
        pick_(
            &rows(360, 2, &[("b", 100, 0.4), ("e", 0, 0.02)]),
            &h,
            None,
            two()
        ),
        vec![c(100, None)]
    );
}

#[test]
fn test_a_shown_extra_row_keeps_its_stickiness_margin() {
    let eight = Binning::new(8, true).unwrap();
    let cover = rows(8, 1, &[("b", 2, 0.5), ("e", 0, 0.45)]);
    let one = |count, shown: Option<Vec<Option<usize>>>| Settings {
        span: Some(1),
        count,
        shown,
        ..Default::default()
    };
    assert_eq!(pick_(&cover, &eight, None, one(1, None)), vec![c(2, None)]);
    assert_eq!(
        pick_(&cover, &eight, None, one(1, Some(vec![Some(8)]))),
        vec![c(8, Some(0))]
    );
    let faint = rows(8, 1, &[("b", 2, 0.5), ("e", 0, 0.026)]);
    assert_eq!(pick_(&faint, &eight, None, one(2, None)), vec![c(2, None)]);
    assert_eq!(
        pick_(&faint, &eight, None, one(2, Some(vec![None, Some(8)]))),
        vec![c(2, None), c(8, Some(1))]
    );
}

#[test]
fn test_a_shown_window_stays_until_a_near_one_beats_it_by_stickiness_or_goes() {
    let h = hue();
    let shown = || Settings {
        shown: Some(vec![Some(100)]),
        ..Default::default()
    };
    assert_eq!(
        pick_(
            &rows(360, 2, &[("b", 100, 0.5), ("b", 125, 0.55)]),
            &h,
            None,
            shown()
        ),
        vec![c(100, Some(0))]
    );
    assert_eq!(
        pick_(
            &rows(360, 2, &[("b", 100, 0.4), ("b", 125, 0.55)]),
            &h,
            None,
            shown()
        ),
        vec![c(122, Some(0))]
    );
    assert_eq!(
        pick_(
            &rows(360, 2, &[("b", 100, 0.0), ("b", 300, 0.55)]),
            &h,
            None,
            shown()
        ),
        vec![c(300, None)]
    );
}

#[test]
fn test_a_shown_window_whose_place_a_stronger_slot_took_moves_keeping_its_row() {
    let sixteen = Binning::new(16, true).unwrap();
    let cover = rows(16, 0, &[("b", 11, 0.3), ("b", 14, 0.4)]);
    let got = pick_(
        &cover,
        &sixteen,
        None,
        Settings {
            span: Some(3),
            count: 2,
            shown: Some(vec![Some(10), Some(12)]),
            ..Default::default()
        },
    );
    assert_eq!(got, vec![c(13, Some(0)), c(10, Some(1))]);
}

#[test]
fn test_a_linear_tie_break_counts_nothing_past_the_ends() {
    let values = [2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let got = pick_(
        &values,
        &Binning::new(8, false).unwrap(),
        None,
        Settings {
            span: Some(2),
            count: 2,
            min_coverage: 0.0,
            ..Default::default()
        },
    );
    assert_eq!(got, vec![c(1, None), c(6, None)]);
}

#[test]
fn test_a_linear_binning_takes_only_windows_that_fit_and_nothing_wraps() {
    let eight = Binning::new(8, false).unwrap();
    for extras in [0, 1] {
        let three = |count| Settings {
            span: Some(3),
            count,
            ..Default::default()
        };
        assert_eq!(
            pick_(&rows(8, extras, &[("b", 0, 1.0)]), &eight, None, three(1)),
            vec![c(1, None)]
        );
        assert_eq!(
            pick_(&rows(8, extras, &[("b", 7, 1.0)]), &eight, None, three(1)),
            vec![c(6, None)]
        );
        let mut ends = rows_of(&pick_(
            &rows(8, extras, &[("b", 0, 0.4), ("b", 7, 0.4)]),
            &eight,
            None,
            three(2),
        ));
        ends.sort_unstable();
        assert_eq!(ends, vec![1, 6]);
        if extras == 1 {
            let both = rows(8, 1, &[("b", 3, 0.3), ("e", 0, 0.5)]);
            assert_eq!(
                pick_(&both, &eight, None, three(2)),
                vec![c(8, None), c(3, None)]
            );
        }
    }
}

#[test]
fn test_pick_refuses_rows_that_do_not_fit() {
    let h = hue();
    let rules = |count| PickRules {
        count,
        span: 22,
        min_coverage: 0.03,
        stickiness: 1.2,
    };
    assert!(pick(&[0.0; 362], &[0.0; 361], &h, rules(1), &[None], None).is_err());
    assert!(pick(&[0.0; 359], &[0.0; 359], &h, rules(1), &[None], None).is_err());
    assert!(pick(&[0.0; 362], &[0.0; 362], &h, rules(2), &[None], None).is_err());
}

#[test]
fn test_a_kept_slot_stays_in_its_row_and_a_new_window_takes_the_nearest_row_a_window_freed() {
    let h = hue();
    assert_eq!(
        assign(&[c(120, Some(0))], &[Some(100)], &h).unwrap(),
        vec![Some(120)]
    );
    assert_eq!(
        assign(
            &[c(360, Some(1)), c(195, None)],
            &[Some(100), Some(360), Some(200)],
            &h
        )
        .unwrap(),
        vec![None, Some(360), Some(195)]
    );
    assert_eq!(
        assign(&[c(100, None)], &[Some(90), Some(110)], &h).unwrap(),
        vec![Some(100), None]
    );
    assert_eq!(
        assign(&[c(5, None)], &[Some(350), Some(100)], &h).unwrap(),
        vec![Some(5), None]
    );
    let line = Binning::new(360, false).unwrap();
    assert_eq!(
        assign(&[c(5, None)], &[Some(350), Some(100)], &line).unwrap(),
        vec![None, Some(5)]
    );
}

#[test]
fn test_a_new_extra_row_takes_the_row_that_held_it_else_another_extra_rows() {
    let h = hue();
    assert_eq!(
        assign(
            &[c(100, Some(1)), c(360, None)],
            &[Some(361), Some(100), Some(360)],
            &h
        )
        .unwrap(),
        vec![None, Some(100), Some(360)]
    );
    assert_eq!(
        assign(
            &[c(100, Some(0)), c(360, None)],
            &[Some(100), None, Some(361)],
            &h
        )
        .unwrap(),
        vec![Some(100), None, Some(360)]
    );
}

#[test]
fn test_a_new_slot_never_prefers_a_row_the_other_kind_freed_and_else_takes_the_lowest_free() {
    let h = hue();
    assert_eq!(
        assign(&[c(50, None)], &[None, Some(360), Some(200)], &h).unwrap(),
        vec![None, None, Some(50)]
    );
    assert_eq!(
        assign(
            &[c(200, Some(2)), c(50, None)],
            &[None, Some(360), Some(200)],
            &h
        )
        .unwrap(),
        vec![Some(50), None, Some(200)]
    );
    assert_eq!(
        assign(&[c(360, None)], &[None, Some(100), None], &h).unwrap(),
        vec![Some(360), None, None]
    );
    assert_eq!(
        assign(&[], &[Some(100), Some(360)], &h).unwrap(),
        vec![None, None]
    );
}

#[test]
fn test_assign_refuses_more_slots_than_rows_or_two_in_one_row() {
    let h = hue();
    assert!(assign(&[c(1, None), c(100, None)], &[None], &h).is_err());
    assert!(assign(&[c(1, Some(0)), c(100, Some(0))], &[Some(1), None], &h).is_err());
}
