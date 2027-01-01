//! Every node type's time model, and the proof behind each Pure one.
//!
//! `MODELS` classifies every registered node type of this crate, with the settings it is
//! built from: a type added later fails `every_registered_type_is_classified` until it is
//! listed. Each type listed Pure runs `rasl_graph::testing::assert_pure` below, on inputs that
//! change with `t`.

use ndarray::Array2;
use rasl_color::hue_table::{measure, read_cells};
use rasl_graph::testing::{assert_pure, TestIo};
use rasl_graph::{get_node_type, node_registry, Node, TimeModel};
use rasl_signal::{Frame, MatrixPayload, Payload};
use serde_json::{json, Value};

/// Link the node registry in.
use rasl_nodes as _;

use TimeModel::{External, Pure, Stateful};

/// Every node type of this crate: its time model when built from these settings, and why.
const MODELS: &[(&str, TimeModel, &str, &str)] = &[
    (
        "AccentNode",
        Stateful,
        "{}",
        "keeps its accent until a newer frame",
    ),
    (
        "AllocateNode",
        Stateful,
        r#"{"count": 3}"#,
        "draws from a generator it advances",
    ),
    (
        "BandsNode",
        Stateful,
        r#"{"count": 3}"#,
        "accumulates a drift offset by dt, kept across reloads",
    ),
    ("ColorCorrectionNode", Pure, "{}", ""),
    ("ColorNode", Pure, r#"{"model": "oklch"}"#, ""),
    (
        "ComposeNode",
        Stateful,
        r#"{"ports": ["hue", "saturation", "lightness"]}"#,
        "keeps the length it first saw",
    ),
    ("ConsoleSinkNode", External, "{}", "writes to the console"),
    ("CrossfadeNode", Stateful, "{}", "steps its fade by dt"),
    ("EnergyNode", Stateful, "{}", "smooths over time"),
    ("HueColorNode", Pure, "{}", ""),
    ("HueDistanceNode", Pure, "{}", ""),
    (
        "HueHistogramNode",
        Stateful,
        "{}",
        "keeps its table until a newer frame",
    ),
    ("HueStatsNode", Pure, "{}", ""),
    ("LiftNode", Pure, "{}", ""),
    (
        "LiteralNode",
        Pure,
        r#"{"payload_kind": "matrix", "literal_value": "1"}"#,
        "",
    ),
    (
        "MatchDistributionNode",
        Stateful,
        r#"{"count": 3}"#,
        "moves its rows from where they were, by dt",
    ),
    ("MathNode", Pure, "{}", ""),
    (
        "MatrixMultiplyNode",
        Pure,
        r#"{"matrix": [[1.0, 0.5], [0.25, -1.0]]}"#,
        "",
    ),
    ("PadRowsNode", Pure, r#"{"rows": 2, "value": 0.5}"#, ""),
    (
        "PropagateNode",
        Stateful,
        r#"{"spread": "1s"}"#,
        "spreads over time",
    ),
    (
        "RandomMapNode",
        Stateful,
        "{}",
        "draws its mapping from entropy",
    ),
    ("RangeMapNode", Pure, r#"{"ranges": [[0.0, 2.0]]}"#, ""),
    ("ReshapeNode", Pure, r#"{"components": 2}"#, ""),
    ("SeededRandomNode", Pure, r#"{"output_channels": 12}"#, ""),
    ("SelectColumnsNode", Pure, r#"{"columns": [1, 0]}"#, ""),
    ("ComparatorNode", Pure, "{}", ""),
    ("SharesNode", Pure, "{}", ""),
    (
        "SineSourceNode",
        External,
        "{}",
        "pushes from its own clock",
    ),
    (
        "SlotPickerNode",
        Stateful,
        "{}",
        "holds its picks with stickiness",
    ),
    (
        "RisesNode",
        Stateful,
        "{}",
        "keeps its count and its input's last value",
    ),
    ("SlotSumNode", Pure, "{}", ""),
    ("SmoothNode", Stateful, "{}", "smooths over time"),
    (
        "ThresholdNode",
        Stateful,
        r#"{"level": 0.5}"#,
        "holds its state with hysteresis",
    ),
    ("TwinkleEffectNode", Pure, "{}", ""),
    ("WaveformNode", Pure, "{}", ""),
    ("CycleNode", Pure, "{}", ""),
    (
        "CycleBlendNode",
        Stateful,
        "{}",
        "keeps the unwrapped difference of its two cycles",
    ),
    (
        "CueStackNode",
        Stateful,
        r#"{"cues": [{}, {"fade": 1.0}]}"#,
        "keeps its cue, its triggers' last counts and its fade timers",
    ),
    (
        "RecorderNode",
        External,
        r#"{"ports": ["a"], "max_size": "1GB"}"#,
        "writes to the disk",
    ),
    (
        "cron",
        External,
        r#"{"schedule": "* * * * *"}"#,
        "follows the wall clock",
    ),
];

fn settings(json: &str) -> Value {
    let mut value: Value = serde_json::from_str(json).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .insert("id".into(), json!("n"));
    value
}

fn build(name: &str, settings: &Value) -> Box<dyn Node> {
    (get_node_type(name).unwrap().build)(settings)
        .unwrap_or_else(|e| panic!("{name} {settings}: {e}"))
}

#[test]
fn every_registered_type_is_classified() {
    for (name, ty) in node_registry() {
        if *name == ty.name {
            assert!(
                MODELS.iter().any(|(n, ..)| n == name),
                "node type {name} has no time model in MODELS: classify it (and prove Pure)"
            );
        }
    }
    for (name, ..) in MODELS {
        assert!(get_node_type(name).is_some(), "{name} is not registered");
    }
}

#[test]
fn each_type_declares_the_listed_model() {
    for (name, model, json, _) in MODELS {
        assert_eq!(
            build(name, &settings(json)).time_model(&rasl_graph::Wiring::default()),
            *model,
            "{name}"
        );
    }
}

#[test]
fn settings_decide_the_model_where_they_change_purity() {
    let random =
        |s: &str| build("RandomMapNode", &settings(s)).time_model(&rasl_graph::Wiring::default());
    assert_eq!(random("{}"), Stateful);
    assert_eq!(random(r#"{"seed": 7}"#), Pure);
    let compose =
        |s: &str| build("ComposeNode", &settings(s)).time_model(&rasl_graph::Wiring::default());
    assert_eq!(compose(r#"{"ports": ["hue"]}"#), Stateful);
    assert_eq!(compose(r#"{"ports": ["hue"], "output_channels": 4}"#), Pure);
}

// The proofs

/// Times out of order, with repeats of nothing, from 0 to well past a period.
const TIMES: [f64; 9] = [0.0, 0.3, 7.25, 1.0, 2.5, 0.05, 40.0, 3.75, 13.0];

/// A value in 0..1 that changes with `t` and with `i`.
fn wave(t: f64, i: usize, k: f64) -> f32 {
    (0.5 + 0.45 * (t * k + i as f64 * 0.7).sin()) as f32
}

/// `rows` x `cols` values changing with `t`.
fn grid(t: f64, rows: usize, cols: usize, k: f64) -> Array2<f32> {
    Array2::from_shape_fn((rows, cols), |(r, c)| wave(t, r * cols + c, k))
}

fn frame(payload: impl Into<Payload>) -> Frame {
    Frame::new("in", 0.0, payload)
}

fn plain(data: Array2<f32>) -> Frame {
    frame(MatrixPayload::new(data))
}

/// An sRGB colour payload of `rows` colours changing with `t`.
fn srgb(t: f64, rows: usize) -> Frame {
    let ty = rasl_color::model_type("srgb").unwrap();
    frame(rasl_color::new_color(ty, grid(t, rows, 3, 1.3), None).unwrap())
}

/// The hue table of a picture changing with `t`.
fn table(t: f64, k: f64) -> MatrixPayload {
    let picture = Payload::Matrix(MatrixPayload::new(grid(t, 64, 3, k)));
    measure(&read_cells(&picture).unwrap(), 0.07).unwrap()
}

/// Prove `name` Pure from `json`, its ports set up by `ports` and its inputs by `inputs`.
fn prove(
    name: &str,
    json: &str,
    ports: impl Fn(&mut TestIo),
    inputs: impl FnMut(f64, &mut TestIo),
) {
    let settings = settings(json);
    assert_pure(
        || {
            let node = build(name, &settings);
            let mut io = TestIo::for_node(node.as_ref());
            ports(&mut io);
            (node, io)
        },
        inputs,
        &TIMES,
    );
}

fn no_ports(_: &mut TestIo) {}

#[test]
fn colour_correction_is_pure() {
    prove(
        "ColorCorrectionNode",
        r#"{"gamma": 2.2, "saturation": 1.3}"#,
        no_ports,
        |t, io| {
            io.set("input", srgb(t, 8));
        },
    );
}

#[test]
fn colour_is_pure() {
    prove("ColorNode", r#"{"model": "oklch"}"#, no_ports, |t, io| {
        io.set("input", srgb(t, 8));
    });
}

#[test]
fn compose_with_a_length_is_pure_with_inputs_present_or_absent() {
    let json = r#"{"ports": ["hue", "saturation", "lightness"], "output_channels": 5,
                   "fill": ["saturation", 1.0]}"#;
    prove("ComposeNode", json, no_ports, |t, io| {
        io.set("hue", plain(grid(t, 5, 1, 0.9)));
        if t < 5.0 {
            io.set("saturation", plain(grid(t, 5, 1, 2.0)));
        } else {
            io.clear("saturation");
        }
        io.set("lightness", plain(grid(t, 5, 1, 0.4)));
    });
}

#[test]
fn hue_color_is_pure() {
    prove("HueColorNode", "{}", no_ports, |t, io| {
        let table = table(t, 0.8).data().clone();
        let mut sums = Array2::<f32>::zeros((3, 7));
        sums.row_mut(0).assign(&table.row(10));
        sums.row_mut(1).assign(&table.row(360));
        let slots = Array2::from_shape_vec(
            (3, 3),
            vec![
                1.0,
                wave(t, 0, 0.5),
                0.06,
                2.0,
                0.0,
                f32::NAN,
                0.0,
                f32::NAN,
                f32::NAN,
            ],
        )
        .unwrap();
        io.set("sums", plain(sums));
        io.set("slots", plain(slots));
    });
}

#[test]
fn hue_distance_is_pure_with_b_present_or_absent() {
    prove("HueDistanceNode", "{}", no_ports, |t, io| {
        io.set("a", frame(table(t, 0.8)));
        if t < 5.0 {
            io.set("b", frame(table(t, 1.7)));
        } else {
            io.clear("b");
        }
    });
}

#[test]
fn hue_stats_is_pure() {
    prove("HueStatsNode", "{}", no_ports, |t, io| {
        io.set("input", frame(table(t, 1.1)));
    });
}

#[test]
fn lift_is_pure() {
    prove("LiftNode", "{}", no_ports, |t, io| {
        io.set("input", srgb(t, 8));
        io.set("level", plain(grid(t, 1, 1, 0.6)));
    });
}

#[test]
fn literal_is_pure() {
    prove(
        "LiteralNode",
        r#"{"payload_kind": "matrix", "literal_value": "[[0.25, 0.5]]"}"#,
        no_ports,
        |_, _| {},
    );
}

#[test]
fn math_is_pure_for_each_operation() {
    for op in [
        "multiply", "add", "subtract", "min", "max", "screen", "lerp",
    ] {
        prove(
            "MathNode",
            &format!(r#"{{"operation": "{op}"}}"#),
            no_ports,
            |t, io| {
                io.set("a", plain(grid(t, 6, 1, 1.0)));
                io.set("b", plain(grid(t, 6, 1, 2.3)));
            },
        );
    }
}

#[test]
fn matrix_multiply_is_pure() {
    prove(
        "MatrixMultiplyNode",
        r#"{"matrix": [[1.0, 0.5], [0.25, -1.0]]}"#,
        no_ports,
        |t, io| {
            io.set("input", plain(grid(t, 4, 2, 1.0)));
        },
    );
}

#[test]
fn pad_rows_is_pure() {
    prove(
        "PadRowsNode",
        r#"{"rows": 2, "value": 0.5}"#,
        no_ports,
        |t, io| {
            io.set("input", plain(grid(t, 3, 2, 1.0)));
        },
    );
}

#[test]
fn a_seeded_random_map_is_pure() {
    prove(
        "RandomMapNode",
        r#"{"seed": 7, "channel_count": 12}"#,
        no_ports,
        |t, io| {
            io.set("input", plain(grid(t, 9, 1, 1.0)));
        },
    );
}

#[test]
#[should_panic(expected = "does not declare TimeModel::Pure")]
fn an_unseeded_random_map_is_not_pure() {
    prove("RandomMapNode", "{}", no_ports, |t, io| {
        io.set("input", plain(grid(t, 9, 1, 1.0)));
    });
}

#[test]
fn range_map_is_pure() {
    prove(
        "RangeMapNode",
        r#"{"ranges": [[0.0, 2.0], [-1.0, 1.0]], "clamp": true}"#,
        no_ports,
        |t, io| {
            io.set("input", plain(grid(t, 5, 2, 1.0).mapv(|v| v * 3.0 - 1.0)));
        },
    );
}

#[test]
fn reshape_is_pure() {
    prove("ReshapeNode", r#"{"components": 2}"#, no_ports, |t, io| {
        io.set("input", plain(grid(t, 6, 1, 1.0)));
    });
}

#[test]
fn seeded_random_is_pure_for_each_output_type() {
    for kind in ["phase", "speed", "binary", "uniform"] {
        prove(
            "SeededRandomNode",
            &format!(r#"{{"output_channels": 12, "output_type": "{kind}"}}"#),
            no_ports,
            |_, _| {},
        );
    }
}

#[test]
fn select_columns_is_pure() {
    prove(
        "SelectColumnsNode",
        r#"{"columns": [2, 0]}"#,
        no_ports,
        |t, io| {
            io.set("input", plain(grid(t, 4, 3, 1.0)));
        },
    );
}

#[test]
fn comparator_is_pure() {
    prove(
        "ComparatorNode",
        r#"{"tolerance": 0.3}"#,
        no_ports,
        |t, io| {
            io.set("input", plain(grid(t, 4, 3, 1.0)));
            io.set("reference", plain(grid(0.0, 4, 3, 1.0)));
        },
    );
}

#[test]
fn shares_is_pure() {
    prove("SharesNode", "{}", no_ports, |t, io| {
        io.set("parts", plain(grid(t, 4, 1, 1.0)));
        io.set("off", plain(grid(t, 1, 1, 0.3).mapv(|v| v * 0.2)));
    });
}

#[test]
fn slot_sum_is_pure() {
    prove("SlotSumNode", r#"{"extras": 1}"#, no_ports, |t, io| {
        io.set("table", plain(grid(t, 10, 2, 1.0)));
        let slots = Array2::from_shape_vec(
            (2, 3),
            vec![
                1.0,
                wave(t, 0, 0.4) * 0.8,
                0.2,
                1.0,
                wave(t, 1, 0.9) * 0.8,
                0.3,
            ],
        )
        .unwrap();
        io.set("slots", plain(slots));
    });
}

#[test]
fn twinkle_is_pure_in_each_mode() {
    for mode in ["brightness", "whiteness"] {
        prove(
            "TwinkleEffectNode",
            &format!(
                r#"{{"mode": "{mode}", "seed": 7, "frequency_hz": 0.7, "min_speed": 0.5, "max_speed": 2.5}}"#
            ),
            |io: &mut TestIo| {
                io.clear("cycle");
            },
            |t, io| {
                io.set("input", srgb(t, 10));
            },
        );
    }
}

/// [`prove`] with input ports the plan leaves unconnected.
fn prove_unwired(name: &str, json: &str, unwired: &[&str], inputs: impl FnMut(f64, &mut TestIo)) {
    let settings = settings(json);
    rasl_graph::testing::assert_pure_unwired(
        || {
            let node = build(name, &settings);
            let io = TestIo::for_node(node.as_ref());
            (node, io)
        },
        inputs,
        &TIMES,
        unwired,
    );
}

#[test]
fn waveform_is_pure_for_each_shape_without_a_speed_input() {
    for shape in ["sine", "triangle", "sawtooth", "attack_decay", "square"] {
        for offsets in [false, true] {
            let json =
                format!(r#"{{"shape": "{shape}", "output_channels": 7, "frequency_hz": 0.9}}"#);
            let unwired: &[&str] = if offsets {
                &["speed", "cycle"]
            } else {
                &["phase", "speed", "cycle"]
            };
            prove_unwired("WaveformNode", &json, unwired, |t, io| {
                io.clear("speed").clear("cycle");
                if offsets {
                    io.set("phase", plain(grid(t, 7, 1, 0.5)));
                } else {
                    io.clear("phase");
                }
            });
        }
    }
}

#[test]
fn waveform_fed_by_a_cycle_is_pure_in_its_inputs() {
    prove(
        "WaveformNode",
        r#"{"shape": "sine", "output_channels": 7, "harmonic": 3}"#,
        no_ports,
        |t, io| {
            io.set("cycle", plain(grid(t, 7, 1, 0.5)));
            io.set("phase", plain(grid(t, 7, 1, 0.3)));
            io.set("speed", plain(grid(t, 7, 1, 0.2)));
        },
    );
}

#[test]
fn a_waveform_or_cycle_with_speed_connected_integrates_it_and_is_stateful() {
    let wired = |ports: &[&str]| rasl_graph::Wiring {
        inputs: ports.iter().map(|p| std::sync::Arc::from(*p)).collect(),
        outputs: Default::default(),
    };
    for name in ["WaveformNode", "CycleNode"] {
        let node = build(name, &settings("{}"));
        assert_eq!(node.time_model(&wired(&["speed"])), Stateful, "{name}");
        assert_eq!(node.time_model(&wired(&[])), Pure, "{name}");
    }
}

#[test]
fn cycle_is_pure_without_a_speed_input() {
    prove_unwired(
        "CycleNode",
        r#"{"output_channels": 5, "frequency_hz": 0.6}"#,
        &["speed"],
        |_, io| {
            io.clear("speed");
        },
    );
}
