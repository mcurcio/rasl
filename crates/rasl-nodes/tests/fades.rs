//! Every continuous setting's `fading()` contract (`rasl_graph::Node::fading`).
//!
//! `EASES` lists one row per continuous setting (`NodeType::continuous`) of every registered
//! node type: a type or setting added later fails `every_continuous_setting_is_listed` until
//! it is listed. Each row runs `rasl_graph::testing::assert_fades`, changing exactly that one
//! setting: an `Eased` row proves the node reports `fading()` for the whole ease, an `AtOnce`
//! row that it never does and its output is the same as at 0 s.

use ndarray::Array2;
use rasl_graph::testing::{assert_fades, SettingEase, TestIo};
use rasl_graph::{get_node_type, node_registry};
use rasl_signal::{Frame, MatrixPayload};
use serde_json::{json, Value};

/// Link the node registry in.
use rasl_nodes as _;

use SettingEase::{AtOnce, Eased};

/// A row: the node type, its settings, the setting changed, its new value, how the type
/// takes it, and the input frames for a tick at `t`.
struct Row {
    node: &'static str,
    base: &'static str,
    setting: &'static str,
    to: &'static str,
    expect: SettingEase,
    inputs: fn(f64, &mut TestIo),
}

const fn row(
    node: &'static str,
    base: &'static str,
    setting: &'static str,
    to: &'static str,
    expect: SettingEase,
    inputs: fn(f64, &mut TestIo),
) -> Row {
    Row {
        node,
        base,
        setting,
        to,
        expect,
        inputs,
    }
}

const EASES: &[Row] = &[
    row(
        "CycleNode",
        r#"{"frequency_hz": 1.0}"#,
        "frequency_hz",
        "2.0",
        Eased,
        none,
    ),
    row(
        "CycleBlendNode",
        r#"{"mix": 0.25}"#,
        "mix",
        "0.75",
        Eased,
        two,
    ),
    row(
        "PropagateNode",
        r#"{"spread": "1s"}"#,
        "spread",
        r#""2s""#,
        Eased,
        column,
    ),
    row(
        "BandsNode",
        r#"{"count": 3, "blend": 0.25, "drift": 1.0}"#,
        "blend",
        "0.75",
        Eased,
        bands,
    ),
    row(
        "BandsNode",
        r#"{"count": 3, "blend": 0.25, "drift": 1.0}"#,
        "drift",
        "2.0",
        AtOnce,
        bands,
    ),
    row(
        "EnergyNode",
        r#"{"gain": 1.0, "smoothing": "1s", "cut_hold": "1s"}"#,
        "gain",
        "2.0",
        Eased,
        column,
    ),
    row(
        "EnergyNode",
        r#"{"gain": 1.0, "smoothing": "1s", "cut_hold": "1s"}"#,
        "smoothing",
        r#""2s""#,
        AtOnce,
        column,
    ),
    row(
        "EnergyNode",
        r#"{"gain": 1.0, "smoothing": "1s", "cut_hold": "1s"}"#,
        "cut_hold",
        r#""2s""#,
        AtOnce,
        column,
    ),
    row(
        "TwinkleEffectNode",
        r#"{"frequency_hz": 1.0, "attack_ratio": 0.25}"#,
        "frequency_hz",
        "2.0",
        Eased,
        colours,
    ),
    row(
        "TwinkleEffectNode",
        r#"{"frequency_hz": 1.0, "attack_ratio": 0.25}"#,
        "attack_ratio",
        "0.5",
        Eased,
        colours,
    ),
    row(
        "WaveformNode",
        r#"{"frequency_hz": 1.0, "attack_ratio": 0.25, "duty": 0.5}"#,
        "frequency_hz",
        "2.0",
        Eased,
        none,
    ),
    row(
        "WaveformNode",
        r#"{"frequency_hz": 1.0, "attack_ratio": 0.25, "duty": 0.5}"#,
        "attack_ratio",
        "0.5",
        Eased,
        none,
    ),
    row(
        "WaveformNode",
        r#"{"frequency_hz": 1.0, "attack_ratio": 0.25, "duty": 0.5}"#,
        "duty",
        "0.25",
        Eased,
        none,
    ),
    row(
        "MathNode",
        r#"{"mix": 0.25, "constant_a": 0.5, "constant_b": 0.25}"#,
        "mix",
        "0.75",
        Eased,
        none,
    ),
    row(
        "MathNode",
        r#"{"mix": 0.25, "constant_a": 0.5, "constant_b": 0.25}"#,
        "constant_a",
        "1.0",
        Eased,
        none,
    ),
    row(
        "MathNode",
        r#"{"mix": 0.25, "constant_a": 0.5, "constant_b": 0.25}"#,
        "constant_b",
        "1.0",
        Eased,
        none,
    ),
    row(
        "SmoothNode",
        r#"{"smooth_period": "1s", "slew_period": "1s"}"#,
        "smooth_period",
        r#""2s""#,
        AtOnce,
        column,
    ),
    row(
        "SmoothNode",
        r#"{"smooth_period": "1s", "slew_period": "1s"}"#,
        "slew_period",
        r#""2s""#,
        AtOnce,
        column,
    ),
    row(
        "ThresholdNode",
        r#"{"level": 0.5, "below_for": "1s", "above_for": "1s"}"#,
        "below_for",
        r#""2s""#,
        AtOnce,
        column,
    ),
    row(
        "ThresholdNode",
        r#"{"level": 0.5, "below_for": "1s", "above_for": "1s"}"#,
        "above_for",
        r#""2s""#,
        AtOnce,
        column,
    ),
];

/// The transition every row eases over.
const SECONDS: f64 = 2.0;

fn none(_: f64, _: &mut TestIo) {}

/// A value in 0..1 that changes with `t` and with `i`.
fn wave(t: f64, i: usize) -> f32 {
    (0.5 + 0.45 * (t * 1.7 + i as f64 * 0.7).sin()) as f32
}

/// A plain matrix frame of `rows` x `cols` values changing with `t`, stamped `t`.
fn grid(t: f64, rows: usize, cols: usize) -> Frame {
    let data = Array2::from_shape_fn((rows, cols), |(r, c)| wave(t, r * cols + c));
    Frame::new("in", t, MatrixPayload::new(data))
}

fn column(t: f64, io: &mut TestIo) {
    io.set("input", grid(t, 4, 1));
}

fn two(t: f64, io: &mut TestIo) {
    io.set("a", grid(t, 4, 1));
    io.set("b", grid(t + 0.5, 4, 1));
}

fn bands(t: f64, io: &mut TestIo) {
    io.set("colors", grid(t, 3, 3));
    io.set("shares", grid(t + 0.5, 3, 1));
}

fn colours(t: f64, io: &mut TestIo) {
    io.set("input", grid(t, 4, 3));
}

fn settings(json: &str) -> Value {
    let mut value: Value = serde_json::from_str(json).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .insert("id".into(), json!("n"));
    value
}

#[test]
fn every_continuous_setting_is_listed() {
    let mut wanted: Vec<(&str, &str)> = node_registry()
        .iter()
        .filter(|(name, ty)| **name == ty.name)
        .flat_map(|(name, ty)| ty.continuous.iter().map(move |s| (*name, *s)))
        .collect();
    let mut listed: Vec<(&str, &str)> = EASES.iter().map(|r| (r.node, r.setting)).collect();
    wanted.sort_unstable();
    listed.sort_unstable();
    assert_eq!(
        listed, wanted,
        "EASES must list each continuous setting of every registered type exactly once"
    );
}

#[test]
fn every_continuous_setting_keeps_the_fading_contract() {
    for row in EASES {
        let ty =
            get_node_type(row.node).unwrap_or_else(|| panic!("{} is not registered", row.node));
        let to: Value = serde_json::from_str(row.to).unwrap();
        assert_fades(
            ty,
            &settings(row.base),
            row.setting,
            to,
            row.expect,
            SECONDS,
            |_| {},
            row.inputs,
        );
    }
}
