//! Port of tests/color/test_hue_table.py: how a picture is summed by hue, its validity, merging,
//! distance and readings. Python's pictures are plain sRGB matrices, as here.
//! `test_a_plain_matrix_coerces_through_a_hue_table_port_only_when_it_is_a_valid_table` is ported
//! here for its payload half; its graph half lives with the HueStats node.

mod common;

use std::f64::consts::PI;

use ndarray::{concatenate, s, Array1, Array2, Axis};
use rasl_color::hue_table::{
    self as ht, Col, COLUMNS, DARK_PEAK, DARK_ROW, HUE_ROWS, NEUTRAL_ROW, ROWS,
};
use rasl_color::payloads::type_of_model;
use rasl_color::{convert, new_color, ColorError, Model};
use rasl_signal::bins::SlotKind;
use rasl_signal::{MatrixPayload, Payload};

/// `rows` as a payload of `model`'s own type.
fn color(model: Model, rows: ndarray::ArrayView2<'_, f32>) -> Payload {
    new_color(type_of_model(model), rows.to_owned(), None)
        .unwrap()
        .into()
}

/// `rows` as a plain matrix payload.
fn plain(rows: ndarray::ArrayView2<'_, f32>) -> Payload {
    MatrixPayload::new(rows.to_owned()).into()
}

const RED: [f32; 3] = [1.0, 0.0, 0.0];
const BLUE: [f32; 3] = [0.0, 0.0, 1.0];
const GREY: [f32; 3] = [0.5, 0.5, 0.5];
const BLACK: [f32; 3] = [0.0, 0.0, 0.0];

/// Seeded uniform values in 0..1.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn uniform(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    fn normal(&mut self) -> f64 {
        let (u, v) = (self.uniform().max(1e-300), self.uniform());
        (-2.0 * u.ln()).sqrt() * (2.0 * PI * v).cos()
    }

    fn picture(&mut self, n: usize) -> Array2<f32> {
        Array2::from_shape_fn((n, 3), |_| self.uniform() as f32)
    }
}

fn measure(picture: &Array2<f32>, min_saturation: f64) -> MatrixPayload {
    ht::measure(
        &ht::read_cells(&plain(picture.view())).unwrap(),
        min_saturation,
    )
    .unwrap()
}

fn is_coloured(picture: &Array2<f32>, min_saturation: f64) -> Vec<bool> {
    ht::is_coloured(
        &ht::read_cells(&plain(picture.view())).unwrap(),
        min_saturation,
    )
    .to_vec()
}

/// An N x 3 sRGB picture: each colour repeated its number of cells.
fn cells(parts: &[(&Array2<f32>, usize)]) -> Array2<f32> {
    let blocks: Vec<Array2<f32>> = parts
        .iter()
        .map(|(rows, n)| {
            if rows.nrows() == 1 {
                rows.broadcast((*n, 3)).unwrap().to_owned()
            } else {
                (*rows).clone()
            }
        })
        .collect();
    concatenate(
        Axis(0),
        &blocks.iter().map(|b| b.view()).collect::<Vec<_>>(),
    )
    .unwrap()
}

fn colour(c: [f32; 3]) -> Array2<f32> {
    Array2::from_shape_vec((1, 3), c.to_vec()).unwrap()
}

fn oklab(rows: &Array2<f32>) -> Array2<f64> {
    convert(rows.view(), Model::Srgb, Model::Oklab)
        .unwrap()
        .mapv(f64::from)
}

/// sRGB rows (clipped) of OKLCH colours at one lightness and chroma, one per hue in degrees.
fn lch(lightness: f64, chroma: f64, hues: &[f64]) -> Array2<f32> {
    let lab = Array2::from_shape_fn((hues.len(), 3), |(i, j)| {
        let h = hues[i].to_radians();
        [lightness, chroma * h.cos(), chroma * h.sin()][j] as f32
    });
    convert(lab.view(), Model::Oklab, Model::Srgb)
        .unwrap()
        .mapv(|v| v.clamp(0.0, 1.0))
}

/// A still gradient of `n` cells, hue 20 to 90 degrees (plus `shift`), as sRGB.
fn sunset(n: usize, shift: f64) -> Array2<f32> {
    let lab = Array2::from_shape_fn((n, 3), |(i, j)| {
        let k = i as f64 / (n - 1) as f64;
        let h = (20.0 + 70.0 * k + shift).to_radians();
        let c = 0.17 - 0.03 * k;
        [0.55 + 0.3 * k, c * h.cos(), c * h.sin()][j] as f32
    });
    convert(lab.view(), Model::Oklab, Model::Srgb)
        .unwrap()
        .mapv(|v| v.clamp(0.0, 1.0))
}

/// The weighted average of `tables` (equal weights by default): what smoothing makes of them.
fn average(tables: &[&MatrixPayload], weights: Option<&[f64]>) -> MatrixPayload {
    let equal = vec![1.0 / tables.len() as f64; tables.len()];
    let w = weights.unwrap_or(&equal);
    let mut sum = Array2::<f64>::zeros((ROWS, COLUMNS));
    for (t, wi) in tables.iter().zip(w) {
        sum = sum + t.data().mapv(f64::from) * *wi;
    }
    ht::new_hue_table(sum.mapv(|v| v as f32)).unwrap()
}

fn valid() -> Array2<f32> {
    measure(&cells(&[(&colour(RED), 3), (&colour(BLACK), 1)]), 0.07)
        .data()
        .clone()
}

fn approx(a: f64, b: f64, abs: f64) -> bool {
    (a - b).abs() <= abs.max(1e-6 * b.abs())
}

fn n_col(t: &MatrixPayload) -> Array1<f32> {
    t.data().column(Col::N as usize).to_owned()
}

fn hue_part(t: &MatrixPayload) -> f64 {
    t.data()
        .slice(s![..HUE_ROWS, Col::N as usize])
        .iter()
        .map(|&v| f64::from(v))
        .sum()
}

// --- measure ---------------------------------------------------------------------------------------

#[test]
fn test_a_cell_is_dark_under_0_11_on_its_largest_channel_whatever_its_hue() {
    // one float32 step under the limit, and the limit: read through linear light, neither crosses it
    let under = f32::from_bits((DARK_PEAK as f32).to_bits() - 1);
    let at = DARK_PEAK as f32;
    let picture = Array2::from_shape_vec(
        (7, 3),
        vec![
            under, 0.0, 0.0, 0.0, under, 0.0, 0.0, 0.0, under, under, under, under, at, 0.0, 0.0,
            0.0, 0.0, at, at, at, at,
        ],
    )
    .unwrap();
    let peak = ht::read_cells(&plain(picture.view())).unwrap().peak;
    assert_eq!(
        ht::is_dark(peak.view()).to_vec(),
        [true, true, true, true, false, false, false]
    );
    assert_eq!(ht::is_dark(Array1::<f64>::zeros(0).view()).len(), 0);
    let table = measure(&picture, 0.07);
    assert!(approx(
        f64::from(table.data()[[DARK_ROW, 0]]),
        4.0 / 7.0,
        1e-6
    ));
    assert!(approx(
        f64::from(table.data()[[DARK_ROW, 1]]),
        4.0 * f64::from(under) / 7.0,
        1e-6
    ));
}

#[test]
fn test_a_lit_cell_is_neutral_under_min_saturation_times_its_lightness() {
    let tint = lch(0.7, 0.7 * 0.069, &[200.0]); // chroma / L 0.069
    let vivid = lch(0.7, 0.7 * 0.071, &[200.0]); // 0.071
    let picture = cells(&[(&tint, 1), (&vivid, 1), (&colour(GREY), 1)]);
    let table = measure(&picture, 0.07);
    assert!(approx(
        f64::from(table.data()[[NEUTRAL_ROW, 0]]),
        2.0 / 3.0,
        1e-6
    )); // the tint and the grey
    assert!(approx(hue_part(&table), 1.0 / 3.0, 1e-6));
    let table = measure(&picture, 0.05);
    assert!(approx(
        f64::from(table.data()[[NEUTRAL_ROW, 0]]),
        1.0 / 3.0,
        1e-6
    )); // chroma 0 is always neutral
    assert!(approx(hue_part(&table), 2.0 / 3.0, 1e-6));
}

#[test]
fn test_each_coloured_cell_sits_in_the_row_of_its_hue_and_every_value_is_a_sum_over_all_cells() {
    let picture = cells(&[
        (&colour(RED), 2),
        (&colour(BLUE), 1),
        (&colour(GREY), 1),
        (&colour(BLACK), 1),
        (&lch(0.7, 0.12, &[359.6]), 1),
    ]);
    let table = measure(&picture, 0.07);
    assert_eq!(table.data().shape(), &[ROWS, COLUMNS]);
    let lab = oklab(&picture);
    let chroma: Vec<f64> = (0..6).map(|i| lab[[i, 1]].hypot(lab[[i, 2]])).collect();
    let hue_row = |i: usize| {
        (lab[[i, 2]].atan2(lab[[i, 1]]).to_degrees().floor() as i64).rem_euclid(360) as usize
    };
    assert_eq!([hue_row(0), hue_row(2), hue_row(5)], [29, 264, 359]);
    for (row, members) in [
        (29, &[0, 1][..]),
        (264, &[2]),
        (359, &[5]),
        (NEUTRAL_ROW, &[3]),
        (DARK_ROW, &[4]),
    ] {
        let sum = |f: &dyn Fn(usize) -> f64| members.iter().map(|&i| f(i)).sum::<f64>() / 6.0;
        let want = [
            members.len() as f64 / 6.0,
            sum(&|i| f64::from(picture.row(i).iter().copied().fold(f32::MIN, f32::max))),
            sum(&|i| lab[[i, 0]]),
            sum(&|i| lab[[i, 1]]),
            sum(&|i| lab[[i, 2]]),
            sum(&|i| chroma[i]),
            sum(&|i| {
                if lab[[i, 0]] > 0.0 {
                    chroma[i] * chroma[i] / lab[[i, 0]]
                } else {
                    0.0
                }
            }),
        ];
        common::assert_allclose(&table.data().row(row).to_vec(), &want, 1e-6);
    }
    assert!(approx(
        n_col(&table).iter().map(|&v| f64::from(v)).sum(),
        1.0,
        1e-6
    ));
    assert_eq!(table.data()[[DARK_ROW, Col::Satw as usize]], 0.0); // L = 0: no saturation
    assert_eq!(n_col(&table).iter().filter(|&&v| v != 0.0).count(), 5);
}

#[test]
fn test_measure_refuses_no_cells_and_read_cells_refuses_a_plain_matrix_that_is_not_3_wide() {
    let none = ht::read_cells(&plain(Array2::<f32>::zeros((0, 3)).view())).unwrap();
    assert!(ht::measure(&none, 0.07)
        .unwrap_err()
        .message()
        .contains("at least one cell"));
    let err = ht::read_cells(&plain(Array2::<f32>::zeros((2, 4)).view())).unwrap_err();
    assert!(
        matches!(&err, ColorError::Coercion(e) if e.message.contains("4 columns")),
        "{err:?}"
    );
}

// --- read_cells ------------------------------------------------------------------------------------

#[test]
fn test_read_cells_of_an_srgb_picture_is_its_largest_channel_and_oklab_clipped_with_nan_as_0() {
    let data = ndarray::array![[0.2_f32, f32::NAN, 1.5], [-0.1, 0.5, 0.25], [0.3, 0.2, 0.1]];
    let want = data.mapv(|v| if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) });
    let got = ht::read_cells(&plain(data.view())).unwrap();
    let peaks: Vec<f32> = got.peak.iter().map(|&v| v as f32).collect();
    let want_peaks: Vec<f64> = want
        .rows()
        .into_iter()
        .map(|r| f64::from(r.iter().copied().fold(f32::MIN, f32::max)))
        .collect();
    common::assert_allclose(&peaks, &want_peaks, 1e-6);
    let lab: Vec<f32> = got.lab.iter().map(|&v| v as f32).collect();
    common::assert_allclose(
        &lab,
        &oklab(&want).iter().copied().collect::<Vec<_>>(),
        1e-6,
    );
}

#[test]
fn test_an_oklab_picture_gives_the_table_of_the_same_picture_in_srgb() {
    let picture = cells(&[
        (&colour(RED), 5),
        (&colour(BLUE), 4),
        (&colour(GREY), 7),
        (&colour([0.9, 0.7, 0.2]), 6),
        (&colour(BLACK), 3),
        (&colour([0.02, 0.03, 0.02]), 2),
    ]);
    let srgb = measure(&picture, 0.07);
    let lab = convert(picture.view(), Model::Srgb, Model::Oklab).unwrap();
    let from_lab = ht::measure(
        &ht::read_cells(&color(Model::Oklab, lab.view())).unwrap(),
        0.07,
    )
    .unwrap();
    let want: Vec<f64> = srgb.data().iter().map(|&v| f64::from(v)).collect();
    common::assert_allclose(
        &from_lab.data().iter().copied().collect::<Vec<_>>(),
        &want,
        1e-5,
    );
}

fn own_row(a: f64, b: f64) -> usize {
    let turns = (b.atan2(a) / (2.0 * PI)).rem_euclid(1.0);
    (turns * HUE_ROWS as f64).floor() as usize
}

#[test]
fn test_an_out_of_gamut_oklab_cell_is_binned_by_its_own_hue_not_its_clipped_one() {
    let cell = ndarray::array![[0.6_f32, -0.3, 0.05]]; // greener than sRGB holds
    let table = ht::measure(
        &ht::read_cells(&color(Model::Oklab, cell.view())).unwrap(),
        0.07,
    )
    .unwrap();
    let rows: Vec<usize> = (0..HUE_ROWS)
        .filter(|&r| table.data()[[r, 0]] != 0.0)
        .collect();
    assert_eq!(rows, [own_row(-0.3, 0.05)]);
}

#[test]
fn test_an_infinite_or_huge_chroma_is_held_with_its_hue_and_the_table_stays_finite() {
    let inf = f32::INFINITY;
    for (model, row) in [
        (Model::Oklab, [0.6, 1e30, 0.0]),
        (Model::Oklab, [0.6, inf, 0.0]),
        (Model::Oklab, [0.6, -inf, 1e30]),
        (Model::Oklch, [0.6, 1e30, 0.25]),
        (Model::Oklch, [0.6, inf, 0.25]),
    ] {
        let good = if model == Model::Oklab {
            [0.7, 0.1, 0.05]
        } else {
            [0.7, 0.11, 0.07]
        };
        let picture = Array2::from_shape_vec((2, 3), [row, good].concat()).unwrap();
        let table = ht::measure(
            &ht::read_cells(&color(model, picture.view())).unwrap(),
            0.07,
        )
        .unwrap();
        assert!(table.data().iter().all(|v| v.is_finite()));
        assert!(approx(
            n_col(&table).iter().map(|&v| f64::from(v)).sum(),
            1.0,
            1e-6
        ));
        if row.iter().all(|v| v.is_finite()) {
            // a finite one stays in the row of its own hue
            let lab = convert(ndarray::arr2(&[row]).view(), model, Model::Oklab).unwrap();
            let own = own_row(f64::from(lab[[0, 1]]), f64::from(lab[[0, 2]]));
            assert!(
                approx(f64::from(table.data()[[own, 0]]), 0.5, 1e-6),
                "{model} {row:?}"
            );
        }
    }
}

// --- validity --------------------------------------------------------------------------------------

#[test]
fn test_the_constructor_refuses_an_invalid_table() {
    let set = |mut d: Array2<f32>, at: (usize, usize), v: f32| {
        d[at] = v;
        d
    };
    let cases: Vec<(Array2<f32>, &str)> = vec![
        (valid().slice(s![..-1, ..]).to_owned(), "362 x 7"),
        (valid().slice(s![.., ..-1]).to_owned(), "362 x 7"),
        // Python's case is the 1-D ravel, shape (2534,); payload data here is always 2-D
        (
            valid().into_shape_with_order((1, ROWS * COLUMNS)).unwrap(),
            "362 x 7",
        ),
        (set(valid(), (5, Col::L as usize), f32::NAN), "finite"),
        (set(valid(), (5, Col::A as usize), f32::INFINITY), "finite"),
        (set(set(valid(), (5, 0), -0.25), (6, 0), 0.25), "negative"),
        (
            {
                let d = valid();
                let v = d[[DARK_ROW, 0]] + 2e-4;
                set(d, (DARK_ROW, 0), v)
            },
            "sums to 1",
        ),
    ];
    for (data, needle) in cases {
        // the constructor's error is a ValueError, not a coercion error
        let err = ht::new_hue_table(data.clone()).unwrap_err();
        assert!(
            matches!(&err, ColorError::Value(m) if m.contains(needle)),
            "{err:?} lacks {needle}"
        );
        // retyping bare data (Python's _from_data) refuses it with the same message
        let err = MatrixPayload::new(data)
            .retyped(&ht::HUE_TABLE)
            .unwrap_err();
        assert!(err.0.contains(needle), "{err} lacks {needle}");
    }
}

#[test]
fn test_a_sum_within_float32_rounding_is_valid() {
    let mut data = valid();
    data[[DARK_ROW, 0]] += 5e-5;
    assert!(ht::new_hue_table(data.clone()).is_ok());
    let retyped = MatrixPayload::new(data).retyped(&ht::HUE_TABLE).unwrap();
    assert!(std::ptr::eq(retyped.payload_type(), &ht::HUE_TABLE));
}

/// The payload half of Python's test: coercion of a plain matrix into the hue-table type. Python's
/// graph half (the port's CoercionError naming "plain.out into stats.input") is ported with the
/// HueStats node in rasl-nodes.
#[test]
fn test_a_plain_matrix_coerces_through_a_hue_table_port_only_when_it_is_a_valid_table() {
    assert!(ht::HUE_TABLE.coerces_from(&rasl_signal::MATRIX));
    let delivered = ht::HUE_TABLE
        .coerce(&MatrixPayload::new(valid()).into())
        .unwrap();
    assert!(std::ptr::eq(delivered.payload_type(), &ht::HUE_TABLE));
    let mut broken = valid();
    broken[[0, 0]] = 0.5;
    let err = ht::HUE_TABLE
        .coerce(&MatrixPayload::new(broken).into())
        .unwrap_err();
    assert!(err.message.contains("sums to 1"), "{err}");
}

// --- merging ---------------------------------------------------------------------------------------

#[test]
fn test_the_average_of_two_pictures_tables_is_the_table_of_both_pictures() {
    let mut rng = Rng::new(4);
    let p = concatenate![
        Axis(0),
        sunset(100, 0.0),
        cells(&[(&colour(BLACK), 20), (&colour(GREY), 24)])
    ];
    let q = rng.picture(144);
    let (mp, mq, both) = (
        measure(&p, 0.07),
        measure(&q, 0.07),
        measure(&concatenate![Axis(0), p, q], 0.07),
    );
    let merged = average(&[&mp, &mq], None);
    let want: Vec<f64> = both.data().iter().map(|&v| f64::from(v)).collect();
    common::assert_allclose(
        &merged.data().iter().copied().collect::<Vec<_>>(),
        &want,
        2e-7,
    );
    for (name, read) in [
        ("lit", ht::lit as fn(&MatrixPayload) -> f64),
        ("dark", ht::dark),
        ("neutral", ht::neutral),
        ("brightness", ht::brightness),
        ("dark_depth", ht::dark_depth),
        ("saturation", ht::saturation),
    ] {
        assert!((read(&merged) - read(&both)).abs() <= 1e-6, "{name}");
    }
    for (a, b) in ht::hues(&merged).iter().zip(ht::hues(&both).iter()) {
        assert!((a - b).abs() <= 1e-6);
    }
    assert!(ht::distance(&merged, &both).abs() <= 1e-5);
}

// --- distance --------------------------------------------------------------------------------------

/// The distance written out from its definition.
fn distance_by_the_rule(x: &MatrixPayload, y: &MatrixPayload) -> f64 {
    let kinds = |t: &MatrixPayload| {
        let n = n_col(t).mapv(f64::from);
        [n.slice(s![..HUE_ROWS]).sum(), n[NEUTRAL_ROW], n[DARK_ROW]]
    };
    let (kx, ky) = (kinds(x), kinds(y));
    let mut d = 0.5 * (0..3).map(|i| (kx[i] - ky[i]).abs()).sum::<f64>();
    if kx[0] > 1e-6 && ky[0] > 1e-6 {
        let (nx, ny) = (n_col(x), n_col(y));
        let mut acc = 0.0;
        let mut gaps: Vec<f64> = (0..HUE_ROWS)
            .map(|i| {
                acc += f64::from(nx[i]) / kx[0] - f64::from(ny[i]) / ky[0];
                acc
            })
            .collect();
        let spread_of = |gaps: &[f64], m: f64| gaps.iter().map(|g| (g - m).abs()).sum::<f64>();
        let mut sorted = gaps.clone();
        sorted.sort_by(f64::total_cmp);
        let median = (sorted[179] + sorted[180]) / 2.0;
        d += kx[0].min(ky[0]) * spread_of(&gaps, median) / 180.0;
        gaps.clear();
    }
    d + ht::lit(x).min(ht::lit(y)) * (ht::brightness(x) - ht::brightness(y)).abs()
}

#[test]
fn test_distance_is_its_rule_zero_for_a_table_and_itself_and_symmetric() {
    let mut rng = Rng::new(7);
    let pictures = [
        sunset(144, 0.0),
        cells(&[
            (&colour(RED), 60),
            (&colour(BLUE), 50),
            (&colour(GREY), 20),
            (&colour(BLACK), 14),
        ]),
        cells(&[(&colour(BLACK), 144)]),
        cells(&[(&colour(GREY), 144)]),
        rng.picture(144),
    ];
    let tables: Vec<MatrixPayload> = pictures.iter().map(|p| measure(p, 0.07)).collect();
    for x in &tables {
        assert_eq!(ht::distance(x, x), 0.0);
        for y in &tables {
            assert!((ht::distance(x, y) - ht::distance(y, x)).abs() <= 1e-12);
            assert!((ht::distance(x, y) - distance_by_the_rule(x, y)).abs() <= 1e-6);
            assert!(ht::distance(x, y) >= 0.0);
        }
    }
    // Black against red: the kinds change whole (half of 1 + 1); with nothing lit in black, brightness adds nothing
    let red = measure(&cells(&[(&colour(RED), 144)]), 0.07);
    assert!(approx(ht::distance(&tables[2], &red), 1.0, 1e-6));
}

/// `hues` as `lch` cells read back their hue: each must sit in its own 1-degree row, not on an edge.
fn off_the_row_edges(hues: &[f64]) -> Array2<f32> {
    let picture = lch(0.75, 0.12, hues);
    let lab = oklab(&picture);
    for i in 0..hues.len() {
        let read = lab[[i, 2]].atan2(lab[[i, 1]]).to_degrees();
        assert!(
            (read - read.round()).abs() > 0.01,
            "a cell sits on a row edge: its row is a coin toss"
        );
    }
    picture
}

#[test]
fn test_a_hue_rotated_by_10_degrees_reads_10_over_180_of_the_coloured_part() {
    // Half-degree hues: each cell is in the middle of its row on every platform
    let hues: Vec<f64> = (0..30).map(|i| 100.5 + f64::from(i)).collect();
    let rotated: Vec<f64> = hues.iter().map(|h| h + 10.0).collect();
    for coloured in [1.0_f64, 0.5] {
        let black = (30.0_f64 * (1.0 - coloured) / coloured).round() as usize;
        let mut parts_x = vec![(off_the_row_edges(&hues), 1)];
        let mut parts_y = vec![(off_the_row_edges(&rotated), 1)];
        if black > 0 {
            parts_x.push((colour(BLACK), black));
            parts_y.push((colour(BLACK), black));
        }
        let x = measure(
            &cells(&parts_x.iter().map(|(a, n)| (a, *n)).collect::<Vec<_>>()),
            0.07,
        );
        let y = measure(
            &cells(&parts_y.iter().map(|(a, n)| (a, *n)).collect::<Vec<_>>()),
            0.07,
        );
        let hue_part = ht::distance(&x, &y)
            - ht::lit(&x).min(ht::lit(&y)) * (ht::brightness(&x) - ht::brightness(&y)).abs();
        let want = 10.0 / 180.0 * coloured;
        assert!(
            (hue_part - want).abs() <= 0.02 * want,
            "{coloured}: {hue_part}"
        );
        assert!((ht::distance(&x, &y) - want).abs() <= 0.25 * want);
    }
}

#[test]
fn test_a_cell_jittering_across_a_row_boundary_costs_one_degree_not_a_whole_row() {
    let x = measure(&lch(0.75, 0.12, &[99.9, 150.0]), 0.07);
    let y = measure(&lch(0.75, 0.12, &[100.1, 150.0]), 0.07);
    let hue_part = ht::distance(&x, &y)
        - ht::lit(&x).min(ht::lit(&y)) * (ht::brightness(&x) - ht::brightness(&y)).abs();
    let want = 1.0 / 180.0 * 0.5; // one row of half the coloured cells
    assert!((hue_part - want).abs() <= 0.01 * want, "{hue_part}");
}

#[test]
fn test_a_few_cells_crossing_the_dark_limit_cost_their_share_not_a_whole_brightness() {
    let black = colour(BLACK);
    let one_lit = measure(&cells(&[(&colour([0.5; 3]), 1), (&black, 999)]), 0.07);
    let none_lit = measure(&cells(&[(&black, 1000)]), 0.07);
    let want = 0.5 * 2.0 / 1000.0; // the kinds move by one cell
    assert!((ht::distance(&one_lit, &none_lit) - want).abs() <= 1e-4 * want);
    let bright = measure(&cells(&[(&colour([0.9; 3]), 1), (&black, 999)]), 0.07);
    let dim = measure(&cells(&[(&colour([0.12; 3]), 1), (&black, 999)]), 0.07);
    let want = (0.9 - 0.12) / 1000.0;
    assert!((ht::distance(&bright, &dim) - want).abs() <= 1e-3 * want);
    // A whole picture dimming keeps its full weight
    let d = ht::distance(
        &measure(&cells(&[(&colour(GREY), 10)]), 0.07),
        &measure(&cells(&[(&colour([0.25; 3]), 10)]), 0.07),
    );
    assert!((d - 0.25).abs() <= 1e-3);
}

fn noisy_frames(n: usize, frames: usize, seed: u64) -> Vec<MatrixPayload> {
    let mut rng = Rng::new(seed);
    let still = sunset(n, 0.0);
    (0..frames)
        .map(|_| {
            measure(
                &still.mapv(|v| (f64::from(v) + rng.normal() * 2.0 / 255.0).clamp(0.0, 1.0) as f32),
                0.07,
            )
        })
        .collect()
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

#[test]
fn test_on_a_noisy_still_picture_distance_sees_only_capture_noise_and_does_not_grow_with_cells() {
    // Noise of 2/255 on a still gradient. Against what is shown (the average of the frames) a frame
    // reads about 0.0032, the design's measurement; two raw frames read sqrt(2) times that.
    let mut noise = std::collections::HashMap::new();
    for n in [144, 576] {
        let tables = noisy_frames(n, 120, 2);
        let shown = average(&tables.iter().collect::<Vec<_>>(), None);
        let level = median(tables.iter().map(|t| ht::distance(t, &shown)).collect());
        let pairs = median(
            tables
                .windows(2)
                .map(|w| ht::distance(&w[0], &w[1]))
                .collect(),
        );
        assert!(
            (pairs - 2f64.sqrt() * level).abs() <= 0.15 * 2f64.sqrt() * level,
            "{n}: {pairs} vs {level}"
        );
        noise.insert(n, level);
    }
    assert!(
        (noise[&144] - 0.0032).abs() <= 0.15 * 0.0032,
        "{}",
        noise[&144]
    );
    assert!(noise[&576] <= noise[&144]); // more cells: less noise per cell, never more
    assert!((noise[&576] - noise[&144] / 2.0).abs() <= 0.2 * noise[&144] / 2.0); // it falls as 1 / sqrt(cells)
    let pan = ht::distance(
        &measure(&sunset(144, 0.0), 0.07),
        &measure(&sunset(144, 2.0), 0.07),
    );
    assert!(pan > 3.0 * noise[&144]); // a pan of two degrees reads well above the noise
}

// --- readings --------------------------------------------------------------------------------------

#[test]
fn test_the_readings_of_a_picture() {
    let (pastel, deep) = (colour([0.6, 0.45, 0.4]), colour([0.0, 0.0, 0.08]));
    let table = measure(
        &cells(&[
            (&pastel, 40),
            (&colour(RED), 20),
            (&colour(GREY), 36),
            (&deep, 30),
            (&colour(BLACK), 18),
        ]),
        0.07,
    );
    assert!(
        approx(ht::dark(&table), 48.0 / 144.0, 1e-6) && approx(ht::lit(&table), 96.0 / 144.0, 1e-6)
    );
    assert!(approx(ht::neutral(&table), 36.0 / 144.0, 1e-6));
    assert!((ht::brightness(&table) - (40.0 * 0.6 + 20.0 * 1.0 + 36.0 * 0.5) / 96.0).abs() <= 1e-6);
    assert!((ht::dark_depth(&table) - 30.0 * 0.08 / 48.0).abs() <= 1e-6);
    let lab = oklab(&concatenate![Axis(0), pastel, colour(RED)]);
    let chroma = [
        lab[[0, 1]].hypot(lab[[0, 2]]),
        lab[[1, 1]].hypot(lab[[1, 2]]),
    ];
    let c = [chroma[0] * 40.0, chroma[1] * 20.0];
    let sat = [chroma[0] / lab[[0, 0]], chroma[1] / lab[[1, 0]]];
    let want = (sat[0] * c[0] + sat[1] * c[1]) / (c[0] + c[1]);
    assert!((ht::saturation(&table) - want).abs() <= 1e-5 * want);
    let hues = ht::hues(&table);
    assert_eq!(hues.len(), 360);
    let lit_rows: Vec<usize> = (0..360).filter(|&i| hues[i] != 0.0).collect();
    let mut want_rows: Vec<usize> = (0..2)
        .map(|i| lab[[i, 2]].atan2(lab[[i, 1]]).to_degrees().floor() as usize)
        .collect();
    want_rows.sort_unstable();
    assert_eq!(lit_rows, want_rows);
    assert!((hues.sum() - 60.0 / 144.0).abs() <= 1e-6);
    assert!((ht::dark(&table) + ht::neutral(&table) + hues.sum() - 1.0).abs() <= 1e-6);
}

#[test]
fn test_each_reading_is_0_when_its_part_is_none() {
    let [black, grey, red] =
        [BLACK, GREY, RED].map(|c| measure(&cells(&[(&colour(c), 144)]), 0.07));
    assert_eq!(
        (
            ht::lit(&black),
            ht::brightness(&black),
            ht::neutral(&black),
            ht::saturation(&black)
        ),
        (0.0, 0.0, 0.0, 0.0)
    );
    assert!(ht::hues(&black).iter().all(|&v| v == 0.0) && ht::dark(&black) == 1.0);
    assert!(ht::dark_depth(&red) == 0.0 && ht::dark(&red) == 0.0 && ht::neutral(&red) == 0.0);
    assert!(
        ht::saturation(&grey) == 0.0
            && ht::hues(&grey).iter().all(|&v| v == 0.0)
            && ht::neutral(&grey) == 1.0
    );
    // A coloured part under PART_EPS (a smoothed-away hue) reads as none, and the parts still add up
    let faded = average(&[&red, &grey], Some(&[1e-7, 1.0 - 1e-7]));
    assert!(ht::saturation(&faded) == 0.0 && ht::hues(&faded).iter().all(|&v| v == 0.0));
    assert!((ht::dark(&faded) + ht::neutral(&faded) + ht::hues(&faded).sum() - 1.0).abs() <= 1e-6);
}

#[test]
fn test_coloured_is_the_hue_rows_part_and_the_three_parts_add_up() {
    let mut rng = Rng::new(11);
    let pictures = [
        cells(&[
            (&colour(RED), 20),
            (&colour(GREY), 36),
            (&colour([0.0, 0.0, 0.08]), 30),
            (&colour(BLACK), 18),
        ]),
        cells(&[(&colour(BLACK), 144)]),
        cells(&[(&colour(GREY), 144)]),
        rng.picture(144),
    ];
    for picture in &pictures {
        let table = measure(picture, 0.07);
        assert!((ht::coloured(&table) - hue_part(&table)).abs() <= 1e-7);
        assert!(
            (ht::dark(&table) + ht::neutral(&table) + ht::coloured(&table) - 1.0).abs() <= 1e-4
        );
    }
    let table = measure(
        &cells(&[
            (&colour(RED), 20),
            (&colour(GREY), 36),
            (&colour(BLACK), 88),
        ]),
        0.07,
    );
    assert!(approx(ht::coloured(&table), 20.0 / 144.0, 1e-6));
}

// --- is_coloured -----------------------------------------------------------------------------------

#[test]
fn test_is_coloured_is_the_rule_measure_sorts_by() {
    let tint = lch(0.7, 0.7 * 0.069, &[200.0]); // chroma / L 0.069: neutral at 0.07
    let vivid = lch(0.7, 0.7 * 0.071, &[200.0]); // 0.071: coloured at 0.07
    let picture = cells(&[
        (&tint, 1),
        (&vivid, 1),
        (&colour(GREY), 1),
        (&colour([0.0, 0.0, 0.1]), 1),
        (&colour(RED), 1),
    ]);
    assert_eq!(
        is_coloured(&picture, 0.07),
        [false, true, false, false, true]
    );
    assert_eq!(
        is_coloured(&picture, 0.05),
        [true, true, false, false, true]
    ); // grey (chroma 0) never
    assert!(is_coloured(&Array2::zeros((0, 3)), 0.07).is_empty());
    let mut rng = Rng::new(12);
    for _ in 0..50 {
        let scale = rng.uniform() as f32;
        let picture = rng.picture(40).mapv(|v| v * scale);
        for min_saturation in [0.02, 0.07, 0.3] {
            let table = measure(&picture, min_saturation);
            let flags = is_coloured(&picture, min_saturation);
            let mean = flags.iter().filter(|&&b| b).count() as f64 / flags.len() as f64;
            assert!((ht::coloured(&table) - mean).abs() <= 1e-6);
        }
    }
}

// --- Hue in turns ---------------------------------------------------------------------------------

#[test]
fn test_measure_puts_a_cell_of_hue_h_degrees_in_bin_floor_h_over_the_whole_wheel() {
    let hues: Vec<f64> = (0..3600).map(|i| f64::from(i) / 10.0).collect();
    let picture = lch(0.75, 0.12, &hues); // every tenth of a degree
    let lab = oklab(&picture); // the cells' own hue, after sRGB in float32
    for i in 0..picture.nrows() {
        let expected = (lab[[i, 2]]
            .atan2(lab[[i, 1]])
            .to_degrees()
            .rem_euclid(360.0)
            .floor() as usize)
            % 360;
        let table = measure(&picture.slice(s![i..i + 1, ..]).to_owned(), 0.07);
        let got = (0..HUE_ROWS)
            .find(|&r| table.data()[[r, 0]] != 0.0)
            .unwrap();
        assert_eq!(got, expected, "cell {i}");
    }
}

#[test]
fn test_the_hue_layout_is_in_turns() {
    assert!(ht::TABLE_LAYOUT.contains("turn") && !ht::TABLE_LAYOUT.contains("degree"));
}

// --- slot_colors -----------------------------------------------------------------------------------

fn sums(picture: &Array2<f32>, rows: &[std::ops::Range<usize>]) -> Array2<f64> {
    let table = measure(picture, 0.07).data().mapv(f64::from);
    let mut out = Array2::zeros((rows.len(), COLUMNS));
    for (i, r) in rows.iter().enumerate() {
        out.row_mut(i)
            .assign(&table.slice(s![r.clone(), ..]).sum_axis(Axis(0)));
    }
    out
}

#[test]
fn test_a_wide_range_slot_of_two_hues_keeps_its_chroma() {
    // Two hues 100 degrees apart in one slot: the mean a, b would lose a third of the chroma; the slot keeps it
    let picture = cells(&[
        (&lch(0.7, 0.12, &[40.0]), 10),
        (&lch(0.7, 0.12, &[140.0]), 10),
    ]);
    #[allow(clippy::single_range_in_vec_init)]
    let sums = sums(&picture, &[0..180]);
    let lab = ht::slot_colors(sums.view(), &[SlotKind::Range]).unwrap();
    let cells_lab = oklab(&picture);
    let chroma: Vec<f64> = cells_lab
        .rows()
        .into_iter()
        .map(|r| r[1].hypot(r[2]))
        .collect();
    let mean_sq_over_l: f64 = cells_lab
        .rows()
        .into_iter()
        .zip(&chroma)
        .map(|(r, c)| c * c / r[0])
        .sum::<f64>()
        / 20.0;
    let kept = mean_sq_over_l / (chroma.iter().sum::<f64>() / 20.0);
    let got = lab[[0, 1]].hypot(lab[[0, 2]]) / lab[[0, 0]];
    assert!((got - kept).abs() <= 1e-6 * kept); // summed satw / summed chroma
    assert!((lab[[0, 2]].atan2(lab[[0, 1]]).to_degrees() - 90.0).abs() <= 1.0);
    let mean_l = cells_lab.column(0).sum() / 20.0;
    assert!((lab[[0, 0]] - mean_l).abs() <= 1e-6 * mean_l);
    let mean = ht::slot_colors(sums.view(), &[SlotKind::Extra]).unwrap(); // the plain mean, for contrast: paler
    assert!(mean[[0, 1]].hypot(mean[[0, 2]]) < 0.7 * lab[[0, 1]].hypot(lab[[0, 2]]));
}

#[test]
fn test_an_extra_slot_is_the_mean_colour_and_an_empty_or_cell_less_slot_is_black() {
    let picture = cells(&[
        (&colour(GREY), 3),
        (&colour([0.45, 0.5, 0.55]), 3),
        (&colour(RED), 2),
    ]);
    let table = measure(&picture, 0.07).data().mapv(f64::from);
    let neutral = table.row(NEUTRAL_ROW).to_owned();
    let mut sums = Array2::<f64>::zeros((4, COLUMNS));
    sums.row_mut(0).assign(&neutral);
    sums.row_mut(1).assign(&neutral);
    sums.row_mut(3)
        .assign(&table.slice(s![..HUE_ROWS, ..]).sum_axis(Axis(0)));
    let colors = ht::slot_colors(
        sums.view(),
        &[
            SlotKind::Extra,
            SlotKind::Empty,
            SlotKind::Range,
            SlotKind::Range,
        ],
    )
    .unwrap();
    for c in 0..3 {
        let want = neutral[Col::L as usize + c] / neutral[0];
        assert!((colors[[0, c]] - want).abs() <= 1e-7 * want.abs());
    }
    assert!(colors.slice(s![1..3, ..]).iter().all(|&v| v == 0.0)); // empty; and a range with no cells
    let tiny = (&neutral * 1e-10).insert_axis(Axis(0)); // n under 1e-9
    assert!(ht::slot_colors(tiny.view(), &[SlotKind::Extra])
        .unwrap()
        .iter()
        .all(|&v| v == 0.0));
    assert_eq!(
        ht::slot_colors(Array2::<f64>::zeros((0, COLUMNS)).view(), &[])
            .unwrap()
            .shape(),
        &[0, 3]
    );
    assert!(ht::slot_colors(sums.slice(s![.., ..6]), &[SlotKind::Range; 4]).is_err());
    assert!(ht::slot_colors(sums.view(), &[SlotKind::Range; 3]).is_err());
}
