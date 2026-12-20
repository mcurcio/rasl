//! `tests/nodes/test_lift_node.py`, the pull tests. The graph tests (an unfed or silent level
//! is 1, the models refused or taken at load) build a config and belong with S4/S8.

use std::str::FromStr;

use rasl_graph::testing::TestIo;
use serde_json::json;

use super::*;
use crate::color::lift::LiftNode;

const LEVELS: [f64; 3] = [1.0, 0.37, 0.05];
const LIGHT_MODELS: [&str; 5] = ["linear", "oklab", "oklch", "rec709_rgb_prime", "srgb"];

fn vivid() -> Array2<f32> {
    rows(&[
        [0.8, 0.2, 0.1],
        [0.1, 0.6, 0.3],
        [0.2, 0.3, 0.9],
        [0.6, 0.45, 0.4],
        [0.35, 0.0, 0.0],
        [0.9, 0.85, 0.2],
    ])
}

fn model(name: &str) -> Model {
    Model::from_str(name).unwrap()
}

/// `srgb` rows converted to `name`'s model, as that model's payload.
fn payload(name: &str, srgb: &Array2<f32>) -> MatrixPayload {
    color(name, conv(srgb.view(), Model::Srgb, model(name)))
}

fn lift(input: Option<MatrixPayload>, level: Option<f32>, stamp: f64) -> Option<Frame> {
    let mut node = LiftNode::new(&crate::support::parse(&json!({"id": "lift"})).unwrap());
    let mut io = TestIo::for_node(&node);
    if let Some(p) = input {
        io.set("input", Frame::new("t", stamp, p));
    }
    if let Some(l) = level {
        io.set(
            "level",
            Frame::new("l", stamp, MatrixPayload::new(Array2::from_elem((1, 1), l))),
        );
    }
    rasl_graph::testing::pull(&mut node, &tick_at(0, 7.0), &mut io).unwrap();
    io.last("out").cloned()
}

fn data(frame: &Frame) -> Array2<f32> {
    frame.payload().as_matrix().unwrap().data().clone()
}

/// OKLCH hue (turns) and chroma over lightness of OKLab rows.
fn hue_sat(lab: &Array2<f32>) -> Vec<(f64, f64)> {
    lab.rows()
        .into_iter()
        .map(|r| {
            let (l, a, b) = (f64::from(r[0]), f64::from(r[1]), f64::from(r[2]));
            (
                (b.atan2(a) / std::f64::consts::TAU).rem_euclid(1.0),
                a.hypot(b) / l,
            )
        })
        .collect()
}

fn row_max(a: &Array2<f32>) -> Vec<f32> {
    a.rows()
        .into_iter()
        .map(|r| r.iter().copied().fold(f32::MIN, f32::max))
        .collect()
}

#[test]
fn test_lift_takes_exactly_the_models_whose_light_scales_in_their_own_space() {
    let types: Vec<_> = LIGHT_MODELS
        .iter()
        .map(|m| api::model_type(m).unwrap())
        .collect();
    assert_eq!(api::LIGHT_TYPES.len(), types.len());
    for (a, b) in api::LIGHT_TYPES.iter().zip(types) {
        assert!(std::ptr::eq(*a, b));
    }
}

#[test]
fn test_each_model_comes_out_in_its_own_model_at_the_level_with_its_hue() {
    for name in LIGHT_MODELS {
        for level in LEVELS {
            let input = payload(name, &vivid());
            let frame = lift(Some(input.clone()), Some(level as f32), 4.5).unwrap();
            assert_eq!(frame.timestamp(), 4.5);
            let out = frame.payload().as_matrix().unwrap();
            assert!(
                std::ptr::eq(out.payload_type(), input.payload_type()),
                "{name}"
            );
            for m in row_max(&conv(out.view(), model(name), Model::Srgb)) {
                assert!((f64::from(m) - level).abs() <= 1e-5, "{name} {level}: {m}");
            }
            let got = hue_sat(&conv(out.view(), model(name), Model::Oklab));
            let want = hue_sat(&conv(input.view(), model(name), Model::Oklab));
            for ((h, s), (wh, ws)) in got.iter().zip(&want) {
                assert!(
                    ((h - wh + 0.5).rem_euclid(1.0) - 0.5).abs() < 1e-5,
                    "{name} {level}"
                );
                assert!((s - ws).abs() < 1e-5, "{name} {level}");
            }
        }
    }
}

#[test]
fn test_a_screen_colour_lifted_to_full_and_back_to_its_brightness_is_itself() {
    let decode = |c: f64| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let encode = |l: f64| {
        if l <= 0.003_130_8 {
            12.92 * l
        } else {
            1.055 * l.powf(1.0 / 2.4) - 0.055
        }
    };
    for screen in [[0.2f32, 0.1, 0.05], [0.5, 0.3, 0.1], [0.1, 0.05, 0.08]] {
        let linear: Vec<f64> = screen.iter().map(|&c| decode(f64::from(c))).collect();
        let top = linear.iter().copied().fold(f64::MIN, f64::max);
        let full: Vec<f32> = linear.iter().map(|l| encode(l / top) as f32).collect();
        let full = rows(&[[full[0], full[1], full[2]]]);
        for name in ["srgb", "oklab"] {
            let up = lift(Some(payload(name, &rows(&[screen]))), Some(1.0), 0.0).unwrap();
            assert!(
                close(
                    conv(data(&up).view(), model(name), Model::Srgb).view(),
                    full.view(),
                    1e-4
                ),
                "{name}"
            );
            let peak = screen.iter().copied().fold(f32::MIN, f32::max);
            let back = lift(Some(payload(name, &full)), Some(peak), 0.0).unwrap();
            assert!(close(
                conv(data(&back).view(), model(name), Model::Srgb).view(),
                rows(&[screen]).view(),
                1e-4
            ));
        }
    }
}

#[test]
fn test_with_no_level_frame_the_level_is_1() {
    let frame = lift(
        Some(color("srgb", rows(&[[0.35, 0.0, 0.0], [0.0, 0.0, 0.4]]))),
        None,
        0.0,
    )
    .unwrap();
    assert!(close(
        data(&frame).view(),
        rows(&[[1.0, 0.0, 0.0], [0.0, 0.0, 1.0]]).view(),
        1e-5
    ));
}

fn black(name: &str) -> f32 {
    if name == "rec709_rgb_prime" {
        16.0 / 255.0
    } else {
        0.0
    }
}

fn assert_black(name: &str, out: ndarray::ArrayView2<'_, f32>) {
    if name == "oklch" {
        assert!(out
            .columns()
            .into_iter()
            .take(2)
            .all(|c| c.iter().all(|v| v.abs() <= 1e-6)));
    } else {
        assert!(
            out.iter().all(|v| (v - black(name)).abs() <= 1e-6),
            "{name}: {out}"
        );
    }
}

#[test]
fn test_level_0_and_black_and_nan_rows_come_out_as_the_models_black() {
    for name in LIGHT_MODELS {
        let frame = lift(Some(payload(name, &vivid())), Some(0.0), 0.0).unwrap();
        assert_black(name, data(&frame).view());
        let zero = conv(Array2::zeros((1, 3)).view(), Model::Srgb, model(name));
        let first = conv(
            vivid().slice(ndarray::s![..1, ..]),
            Model::Srgb,
            model(name),
        );
        let mut input = Array2::zeros((3, 3));
        input.row_mut(0).assign(&zero.row(0));
        input
            .row_mut(1)
            .assign(&ndarray::arr1(&[f32::NAN, 0.5, 0.5]));
        input.row_mut(2).assign(&first.row(0));
        let out = data(&lift(Some(color(name, input)), Some(0.8), 0.0).unwrap());
        assert_black(name, out.slice(ndarray::s![..2, ..]));
        let top = row_max(&conv(
            out.slice(ndarray::s![2.., ..]),
            model(name),
            Model::Srgb,
        ))[0];
        assert!((top - 0.8).abs() <= 1e-5, "{name}");
    }
}

#[test]
fn test_a_row_with_every_linear_channel_at_or_under_0_comes_out_as_the_models_black() {
    for (name, row) in [
        ("linear", [-0.01, -0.02, -0.005]),
        ("oklab", [-0.3, 0.0, 0.0]),
        ("oklch", [-0.3, 0.0, 0.2]),
        ("rec709_rgb_prime", [0.03, 0.02, 0.05]),
        ("srgb", [-0.1, -0.2, -0.05]),
    ] {
        let out = data(&lift(Some(color(name, rows(&[row]))), Some(0.8), 0.0).unwrap());
        assert_black(name, out.view());
    }
}

#[test]
fn test_a_newer_level_alone_stamps_the_output_with_the_levels_timestamp() {
    let mut node = LiftNode::new(&crate::support::parse(&json!({"id": "lift"})).unwrap());
    let mut io = TestIo::for_node(&node);
    io.set("input", Frame::new("t", 2.0, color("srgb", vivid())));
    io.set(
        "level",
        Frame::new("l", 3.5, MatrixPayload::new(Array2::from_elem((1, 1), 0.5))),
    );
    rasl_graph::testing::pull(&mut node, &tick_at(0, 7.0), &mut io).unwrap();
    assert_eq!(io.last("out").unwrap().timestamp(), 3.5);
}

#[test]
fn test_a_level_out_of_range_is_clipped_and_nan_reads_as_0() {
    let lab = color(
        "oklab",
        conv(
            vivid().slice(ndarray::s![..1, ..]),
            Model::Srgb,
            Model::Oklab,
        ),
    );
    for (level, want) in [(1.7f32, 1.0f32), (-0.2, 0.0), (f32::NAN, 0.0)] {
        let out = data(&lift(Some(lab.clone()), Some(level), 0.0).unwrap());
        let top = row_max(&conv(out.view(), Model::Oklab, Model::Srgb))[0];
        assert!((top - want).abs() <= 1e-5, "{level}");
    }
}

#[test]
fn test_nothing_is_written_without_an_input_frame_and_a_level_of_two_values_is_refused() {
    assert!(lift(None, Some(0.5), 0.0).is_none());
    let mut node = LiftNode::new(&crate::support::parse(&json!({"id": "lift"})).unwrap());
    let mut io = TestIo::for_node(&node);
    io.set("input", Frame::new("t", 0.0, color("srgb", vivid())));
    io.set(
        "level",
        Frame::new("l", 0.0, MatrixPayload::new(Array2::from_elem((2, 1), 0.5))),
    );
    let error = rasl_graph::testing::pull(&mut node, &tick_at(0, 7.0), &mut io).unwrap_err();
    assert!(error.message.contains("one value"), "{}", error.message);
}

/// Linear-light sRGB of an OKLab row, unclipped, from Ottosson's published matrices (an
/// independent reading, as Python's test has it).
fn linear_of_lab(lab: ndarray::ArrayView1<'_, f32>) -> [f64; 3] {
    const LMS_OF_LAB: [[f64; 3]; 3] = [
        [1.0, 0.396_337_777_4, 0.215_803_757_3],
        [1.0, -0.105_561_345_8, -0.063_854_172_8],
        [1.0, -0.089_484_177_5, -1.291_485_548_0],
    ];
    const RGB_OF_LMS: [[f64; 3]; 3] = [
        [4.076_741_662_1, -3.307_711_591_3, 0.230_969_929_2],
        [-1.268_438_004_6, 2.609_757_401_1, -0.341_319_396_5],
        [-0.004_196_086_3, -0.703_418_614_7, 1.707_614_701_0],
    ];
    let lab = [f64::from(lab[0]), f64::from(lab[1]), f64::from(lab[2])];
    let lms: Vec<f64> = LMS_OF_LAB
        .iter()
        .map(|r| (r[0] * lab[0] + r[1] * lab[1] + r[2] * lab[2]).powi(3))
        .collect();
    RGB_OF_LMS.map(|r| r[0] * lms[0] + r[1] * lms[1] + r[2] * lms[2])
}

#[test]
fn test_an_out_of_gamut_oklab_colour_keeps_its_hue_and_its_negative_channel() {
    for level in LEVELS {
        let lab = rows(&[[0.6, -0.3, 0.05]]);
        let out = data(&lift(Some(color("oklab", lab.clone())), Some(level as f32), 0.0).unwrap());
        let hue = |r: ndarray::ArrayView1<'_, f32>| f64::from(r[2]).atan2(f64::from(r[1]));
        assert!((hue(out.row(0)) - hue(lab.row(0))).abs() <= 1e-6);
        let linear = linear_of_lab(out.row(0));
        assert!(
            linear_of_lab(lab.row(0)).iter().any(|&v| v < 0.0),
            "out of the sRGB gamut"
        );
        assert!(linear.iter().any(|&v| v < 0.0));
        let top = linear.iter().copied().fold(f64::MIN, f64::max);
        assert!(
            (1.055 * top.powf(1.0 / 2.4) - 0.055 - level).abs() <= 1e-5,
            "{level}"
        );
    }
}

#[test]
fn test_the_node_writes_what_lift_gives_bit_for_bit() {
    // The node lifts into its output's buffer; `lift` builds a new array: the same values
    let mut srgb = vivid();
    srgb[[1, 2]] = f32::NAN;
    srgb[[2, 0]] = f32::INFINITY;
    srgb.row_mut(3).fill(0.0);
    for name in LIGHT_MODELS {
        let input = payload(name, &srgb);
        for level in [1.0f32, 0.37, 0.0, f32::NAN] {
            let out = data(&lift(Some(input.clone()), Some(level), 1.0).unwrap());
            let whole = crate::color::lift::lift(&input, f64::from(level)).unwrap();
            let same = out
                .iter()
                .zip(&whole)
                .all(|(a, b)| a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan()));
            assert!(same, "{name} at {level}: {out} vs {whole}");
        }
    }
}
