//! Fade-on-set: a reload with a transition eases the settings a node takes in place
//! (`Node::apply_update_eased`), and one at 0 s does exactly what a reload did before.
//! For the nodes whose output is a function of their inputs and `t`, "exactly" is checked
//! against a node built fresh with the new settings, bit for bit, both right after a 0 s
//! reload and once a fade has ended.

use ndarray::{array, Array2};
use rasl_graph::testing::TestIo;
use rasl_graph::{get_node_type, Node, TickContext};
use rasl_signal::{Frame, MatrixPayload};
use serde_json::{json, Value};

/// Link the node registry in.
use rasl_nodes as _;

const DT: f64 = 0.025;

fn tick(n: u64) -> TickContext {
    let t = 1000.0 + n as f64 * DT;
    TickContext {
        tick: n,
        t,
        dt: DT,
        wall_time: t,
    }
}

fn build(name: &str, settings: &Value) -> Box<dyn Node> {
    (get_node_type(name).unwrap().build)(settings).unwrap()
}

fn frame(t: f64, data: Array2<f32>) -> Frame {
    Frame::new("in", t, MatrixPayload::new(data))
}

/// The output `port` after a pull at tick `n`, as f32 bits (so NaN compares too).
fn pull(node: &mut dyn Node, io: &mut TestIo, n: u64, port: &str) -> Vec<u32> {
    rasl_graph::testing::pull(node, &tick(n), io).unwrap();
    let out = io.last(port).expect("an output");
    let m = out.payload().as_matrix().unwrap();
    m.data().iter().map(|v| v.to_bits()).collect()
}

fn floats(bits: &[u32]) -> Vec<f32> {
    bits.iter().map(|b| f32::from_bits(*b)).collect()
}

/// Reload `node` from `old` to `new` as the runtime does, over `seconds`; true when it took
/// the settings in place.
fn reload(name: &str, node: &mut dyn Node, old: &Value, new: &Value, seconds: f64) -> bool {
    let ty = get_node_type(name).unwrap();
    let prepared = rasl_graph::prepare_update(ty, old, ty, new).unwrap();
    rasl_graph::check_update(node, &prepared).unwrap();
    match prepared {
        rasl_graph::PreparedUpdate::InPlace { base, own } => {
            rasl_graph::commit_update(node, &base, own, seconds);
            true
        }
        rasl_graph::PreparedUpdate::Restart(_) => false,
    }
}

fn with_id(settings: Value) -> Value {
    let mut v = json!({"id": "n"});
    v.as_object_mut()
        .unwrap()
        .extend(settings.as_object().unwrap().clone());
    v
}

/// A node of `name` running `old` until tick 10, reloaded there with `new` over `seconds`,
/// pulled until tick `until`; and a node built fresh from `new`, pulled from tick 10 on with
/// the same inputs. Returns both outputs per tick from 10.
fn reloaded_and_fresh(
    name: &str,
    old: Value,
    new: Value,
    seconds: f64,
    until: u64,
    port: &str,
    inputs: &dyn Fn(&mut TestIo, u64),
) -> Vec<(Vec<u32>, Vec<u32>)> {
    let (old, new) = (with_id(old), with_id(new));
    let mut node = build(name, &old);
    let mut io = TestIo::for_node(node.as_ref());
    for n in 0..10 {
        inputs(&mut io, n);
        pull(node.as_mut(), &mut io, n, port);
    }
    assert!(
        reload(name, node.as_mut(), &old, &new, seconds),
        "{name} restarted"
    );
    let mut fresh = build(name, &new);
    let mut fresh_io = TestIo::for_node(fresh.as_ref());
    (10..until)
        .map(|n| {
            inputs(&mut io, n);
            inputs(&mut fresh_io, n);
            (
                pull(node.as_mut(), &mut io, n, port),
                pull(fresh.as_mut(), &mut fresh_io, n, port),
            )
        })
        .collect()
}

/// At 0 s the reloaded node is the fresh one from the first pull on; over `seconds` it
/// differs during the fade and is the fresh one, bit for bit, once the fade has ended.
fn check_steps_at_zero_and_lands_after_the_fade(
    name: &str,
    old: Value,
    new: Value,
    port: &str,
    inputs: &dyn Fn(&mut TestIo, u64),
) {
    let at_zero = reloaded_and_fresh(name, old.clone(), new.clone(), 0.0, 30, port, inputs);
    for (k, (got, want)) in at_zero.iter().enumerate() {
        assert_eq!(got, want, "{name} at 0 s, tick {}", 10 + k);
    }
    // 0.5 s is 20 ticks: the fade runs from tick 10 to tick 30
    let eased = reloaded_and_fresh(name, old, new, 0.5, 40, port, inputs);
    assert!(
        eased[1..19].iter().any(|(got, want)| got != want),
        "{name}: the fade changes nothing"
    );
    for (k, (got, want)) in eased[20..].iter().enumerate() {
        assert_eq!(got, want, "{name} after the fade, tick {}", 30 + k);
    }
}

#[test]
fn waveform_frequency_attack_and_duty() {
    for shape in ["sine", "attack_decay", "square"] {
        let clear = |io: &mut TestIo, _: u64| {
            io.clear("phase").clear("speed");
        };
        check_steps_at_zero_and_lands_after_the_fade(
            "WaveformNode",
            json!({"shape": shape, "frequency_hz": 0.7, "output_channels": 8,
                   "attack_ratio": 0.3, "duty": 0.2}),
            json!({"shape": shape, "frequency_hz": 2.9, "output_channels": 8,
                   "attack_ratio": 0.6, "duty": 0.7}),
            "out",
            &clear,
        );
        let modulated = |io: &mut TestIo, _: u64| {
            io.set("speed", frame(0.0, array![[1.0], [1.5], [0.3]]));
            io.set("phase", frame(0.0, array![[0.1], [0.9]]));
        };
        check_steps_at_zero_and_lands_after_the_fade(
            "WaveformNode",
            json!({"shape": shape, "frequency_hz": 0.7, "output_channels": 8}),
            json!({"shape": shape, "frequency_hz": 2.9, "output_channels": 8}),
            "out",
            &modulated,
        );
    }
}

/// The phase each channel shows does not jump at a frequency change: the first pull after
/// the reload shows what the old frequency would have shown (to rounding).
#[test]
fn waveform_keeps_each_channels_phase_at_the_change() {
    let speeds = |io: &mut TestIo, _: u64| {
        io.set("speed", frame(0.0, array![[1.0], [1.5], [0.37], [2.2]]));
        io.clear("phase");
    };
    let old = json!({"shape": "sawtooth", "frequency_hz": 0.7, "output_channels": 4});
    let new = json!({"shape": "sawtooth", "frequency_hz": 3.1, "output_channels": 4});
    let eased = reloaded_and_fresh("WaveformNode", old.clone(), new, 1.0, 11, "out", &speeds);
    let mut before = build("WaveformNode", &with_id(old));
    let mut io = TestIo::for_node(before.as_ref());
    speeds(&mut io, 10);
    let want = floats(&pull(before.as_mut(), &mut io, 10, "out"));
    for (g, w) in floats(&eased[0].0).iter().zip(&want) {
        let d = (g - w).abs();
        assert!(d.min(1.0 - d) < 1e-4, "{g} vs {w}");
    }
}

#[test]
fn a_waveform_reload_restarts_only_for_channels_fps_or_topic() {
    let ty = get_node_type("WaveformNode").unwrap();
    let old = with_id(json!({"frequency_hz": 1.0}));
    let in_place = |new: Value| {
        matches!(
            rasl_graph::prepare_update(ty, &old, ty, &with_id(new)).unwrap(),
            rasl_graph::PreparedUpdate::InPlace { .. }
        )
    };
    assert!(in_place(
        json!({"frequency_hz": 2.0, "shape": "triangle", "duty": 0.1, "attack_ratio": 0.5})
    ));
    assert!(!in_place(
        json!({"frequency_hz": 1.0, "output_channels": 3})
    ));
    assert!(!in_place(json!({"frequency_hz": 1.0, "fps": 30})));
    assert!(!in_place(json!({"frequency_hz": 1.0, "topic": "other"})));
}

#[test]
fn twinkle_frequency_and_attack() {
    let colours = |io: &mut TestIo, _: u64| {
        io.set(
            "input",
            frame(
                0.0,
                array![
                    [0.8, 0.2, 0.1],
                    [0.1, 0.6, 0.3],
                    [0.2, 0.3, 0.9],
                    [0.5, 0.5, 0.5]
                ],
            ),
        );
    };
    for mode in ["brightness", "whiteness"] {
        check_steps_at_zero_and_lands_after_the_fade(
            "TwinkleEffectNode",
            json!({"mode": mode, "seed": 7, "frequency_hz": 0.3, "attack_ratio": 0.33}),
            json!({"mode": mode, "seed": 7, "frequency_hz": 2.5, "attack_ratio": 0.7}),
            "out",
            &colours,
        );
    }
}

#[test]
fn a_twinkle_reload_restarts_only_for_seed_mode_or_speeds() {
    let ty = get_node_type("TwinkleEffectNode").unwrap();
    let old = with_id(json!({}));
    let in_place = |new: Value| {
        matches!(
            rasl_graph::prepare_update(ty, &old, ty, &with_id(new)).unwrap(),
            rasl_graph::PreparedUpdate::InPlace { .. }
        )
    };
    assert!(in_place(json!({"frequency_hz": 2.0, "attack_ratio": 0.5})));
    assert!(!in_place(json!({"seed": 1})));
    assert!(!in_place(json!({"mode": "whiteness"})));
    assert!(!in_place(json!({"min_speed": 2.0})));
    assert!(!in_place(json!({"max_speed": 2.0})));
}

#[test]
fn math_mix_and_constants() {
    let ab = |io: &mut TestIo, n: u64| {
        let v = (n % 7) as f32 / 7.0;
        io.set("a", frame(n as f64, array![[v, 0.1], [0.3, 0.9]]));
        io.set("b", frame(n as f64, array![[0.9, 0.4], [1.0 - v, 0.2]]));
    };
    check_steps_at_zero_and_lands_after_the_fade(
        "MathNode",
        json!({"operation": "lerp", "mix": 0.1}),
        json!({"operation": "lerp", "mix": 0.85}),
        "out",
        &ab,
    );
    let a_only = |io: &mut TestIo, n: u64| {
        io.set("a", frame(n as f64, array![[0.5, 0.25], [0.75, 1.0]]));
        io.clear("b");
    };
    check_steps_at_zero_and_lands_after_the_fade(
        "MathNode",
        json!({"operation": "multiply", "constant_b": 0.2}),
        json!({"operation": "multiply", "constant_b": 0.9}),
        "out",
        &a_only,
    );
}

/// A constant that appears or goes away has no value to ease from: it steps.
#[test]
fn a_math_constant_that_appears_steps() {
    let a_only = |io: &mut TestIo, n: u64| {
        io.set("a", frame(n as f64, array![[0.5, 0.25]]));
        io.clear("b");
    };
    let eased = reloaded_and_fresh(
        "MathNode",
        json!({"operation": "add"}),
        json!({"operation": "add", "constant_b": 0.3}),
        1.0,
        14,
        "out",
        &a_only,
    );
    for (got, want) in eased {
        assert_eq!(got, want);
    }
}

#[test]
fn bands_blend() {
    let inputs = |io: &mut TestIo, n: u64| {
        io.set(
            "colors",
            frame(
                n as f64,
                array![[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]],
            ),
        );
        io.set("shares", frame(n as f64, array![[0.5], [0.3], [0.2]]));
    };
    check_steps_at_zero_and_lands_after_the_fade(
        "BandsNode",
        json!({"count": 24, "blend": 0.05}),
        json!({"count": 24, "blend": 0.9}),
        "out",
        &inputs,
    );
}

/// Energy with no smoothing follows `gain * raw`; a gain change glides over the transition.
#[test]
fn energy_gain_glides() {
    let alternating = |io: &mut TestIo, n: u64| {
        let v = if n.is_multiple_of(2) { 0.0 } else { 0.1 };
        io.set("input", frame(n as f64, Array2::from_elem((4, 1), v)));
    };
    let old = json!({"gain": 1.0, "smoothing": "0s"});
    let new = json!({"gain": 5.0, "smoothing": "0s"});
    let energy = |seconds: f64| -> Vec<f32> {
        reloaded_and_fresh(
            "EnergyNode",
            old.clone(),
            new.clone(),
            seconds,
            40,
            "energy",
            &alternating,
        )
        .into_iter()
        .map(|(got, _)| floats(&got)[0])
        .collect()
    };
    let stepped = energy(0.0);
    assert!(
        stepped.iter().all(|&e| (e - 0.5).abs() < 1e-6),
        "{stepped:?}"
    );
    let glided = energy(0.5);
    assert!(
        (glided[0] - 0.1).abs() < 1e-6,
        "starts from the old gain: {glided:?}"
    );
    for w in glided[..21].windows(2) {
        assert!(w[1] >= w[0], "rises steadily: {glided:?}");
    }
    assert!(glided[5] > 0.11 && glided[5] < 0.49, "{glided:?}");
    assert_eq!(glided[20..], stepped[20..]);
}

/// Propagate's spread glides, so the last row's delay shrinks a little each tick instead of
/// jumping.
#[test]
fn propagate_spread_glides() {
    // Each frame's value is its tick, so a row's value says how far behind it is
    let ramp = |io: &mut TestIo, n: u64| {
        io.set(
            "input",
            frame(n as f64, Array2::from_elem((2, 1), n as f32)),
        );
    };
    let old = json!({"spread": "0.2s"});
    let new = json!({"spread": "0s"});
    let lag = |seconds: f64| -> Vec<f32> {
        reloaded_and_fresh(
            "PropagateNode",
            old.clone(),
            new.clone(),
            seconds,
            40,
            "out",
            &ramp,
        )
        .into_iter()
        .map(|(got, _)| {
            let v = floats(&got);
            v[0] - v[1]
        })
        .collect()
    };
    assert!(lag(0.0).iter().all(|&l| l == 0.0));
    let glided = lag(0.5);
    assert!(
        glided[0] >= 8.0,
        "0.2 s is 8 ticks or more behind at the reload: {glided:?}"
    );
    for w in glided.windows(2) {
        assert!(w[1] <= w[0] && w[0] - w[1] <= 1.0, "{glided:?}");
    }
    assert_eq!(glided[20..].iter().copied().fold(0.0, f32::max), 0.0);
}
