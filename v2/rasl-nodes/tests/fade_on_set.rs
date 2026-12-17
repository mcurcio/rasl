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
    TickContext::new(n, t, DT, t)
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

/// One tick's outputs: the reloaded node's, a node built fresh from the new settings', and
/// a node that kept the old settings'.
struct Outputs {
    got: Vec<u32>,
    new: Vec<u32>,
    old: Vec<u32>,
}

/// A node of `name` running `old` until tick 10, reloaded there with `new` over `seconds`,
/// pulled until tick `until`; a node built fresh from `new`, pulled from tick 10 on with the
/// same inputs; and a node that runs `old` throughout. Returns their outputs per tick from 10.
fn reloaded_and_fresh(
    name: &str,
    old: Value,
    new: Value,
    seconds: f64,
    until: u64,
    port: &str,
    inputs: &dyn Fn(&mut TestIo, u64),
) -> Vec<Outputs> {
    let (old, new) = (with_id(old), with_id(new));
    let mut node = build(name, &old);
    let mut io = TestIo::for_node(node.as_ref());
    let mut kept = build(name, &old);
    let mut kept_io = TestIo::for_node(kept.as_ref());
    for n in 0..10 {
        inputs(&mut io, n);
        inputs(&mut kept_io, n);
        pull(node.as_mut(), &mut io, n, port);
        pull(kept.as_mut(), &mut kept_io, n, port);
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
            inputs(&mut kept_io, n);
            Outputs {
                got: pull(node.as_mut(), &mut io, n, port),
                new: pull(fresh.as_mut(), &mut fresh_io, n, port),
                old: pull(kept.as_mut(), &mut kept_io, n, port),
            }
        })
        .collect()
}

/// At 0 s the reloaded node is the fresh one from the first pull on. Over `seconds` its
/// first pull shows what the old settings would have (no jump at the reload), each later
/// pull moves no further than the inputs moved plus a share of the old-to-new gap that the
/// curve allows, it differs from the fresh node during the fade, and it is the fresh one,
/// bit for bit, once the fade has ended.
fn check_steps_at_zero_and_lands_after_the_fade(
    name: &str,
    old: Value,
    new: Value,
    port: &str,
    inputs: &dyn Fn(&mut TestIo, u64),
) {
    let at_zero = reloaded_and_fresh(name, old.clone(), new.clone(), 0.0, 30, port, inputs);
    for (k, o) in at_zero.iter().enumerate() {
        assert_eq!(o.got, o.new, "{name} at 0 s, tick {}", 10 + k);
    }
    // 0.5 s is 20 ticks: the fade runs from tick 10 to tick 30
    let eased = reloaded_and_fresh(name, old, new, 0.5, 40, port, inputs);
    assert_eq!(eased[0].got, eased[0].old, "{name}: jumped at the reload");
    // No tick of the fade makes more than a third of an element's whole move (a jump makes
    // all of it). The quintic's steepest tick is under a tenth of a linear setting's move;
    // a third leaves room for a setting the output is not linear in (Bands' blend reaches a
    // light only once the edge's width covers it). Ticks where the inputs moved are left to
    // the 0 s and after-the-fade checks.
    let f = |v: &Vec<u32>, i: usize| f32::from_bits(v[i]);
    let fade = &eased[..21];
    for i in 0..fade[0].got.len() {
        let values = fade.iter().map(|o| f(&o.got, i));
        let travel = values.clone().fold(f32::MIN, f32::max) - values.fold(f32::MAX, f32::min);
        for (k, w) in fade.windows(2).enumerate() {
            let (a, b) = (&w[0], &w[1]);
            if f(&a.old, i) != f(&b.old, i) || f(&a.new, i) != f(&b.new, i) {
                continue;
            }
            let step = (f(&b.got, i) - f(&a.got, i)).abs();
            assert!(
                step <= travel / 3.0 + 1e-6,
                "{name}: element {i} stepped {step} of {travel} at tick {}",
                11 + k
            );
        }
    }
    assert!(
        eased[1..19].iter().any(|o| o.got != o.new),
        "{name}: the fade changes nothing"
    );
    for (k, o) in eased[20..].iter().enumerate() {
        assert_eq!(o.got, o.new, "{name} after the fade, tick {}", 30 + k);
    }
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
    for o in eased {
        assert_eq!(o.got, o.new);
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
        json!({"count": 24, "blend": 0.5}),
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
        .map(|o| floats(&o.got)[0])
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
        .map(|o| {
            let v = floats(&o.got);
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

/// Which in-place changes step a node's output (`NodeType::steps`), so a reload with a
/// transition crossfades the sinks below instead: a setting a node eases does not, nor does
/// a time constant; a setting it cannot ease does, and so does an eased one added or removed.
#[test]
fn test_which_in_place_changes_step_the_output() {
    let math = get_node_type("Math").expect("Math");
    let with = |extra: Value| {
        let mut v = json!({ "id": "m", "operation": "add", "constant_b": 1.0 });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v
    };
    let old = with(json!({}));
    assert!(!math.steps(&old, &with(json!({ "constant_b": 2.0, "mix": 0.3 }))));
    assert!(math.steps(&old, &with(json!({ "operation": "multiply" }))));
    let mut unset = old.clone();
    unset.as_object_mut().unwrap().remove("constant_b");
    assert!(math.steps(&old, &unset), "a constant removed");
    assert!(math.steps(&unset, &old), "a constant added");
    let smooth = get_node_type("Smooth").expect("Smooth");
    let s = json!({ "id": "s", "smooth_period": "1s" });
    assert!(!smooth.steps(&s, &json!({ "id": "s", "smooth_period": "2s" })));
    let threshold = get_node_type("Threshold").expect("Threshold");
    let t = json!({ "id": "t", "below_for": "1s", "above_for": "1s" });
    assert!(!threshold.steps(
        &t,
        &json!({ "id": "t", "below_for": "2s", "above_for": "0s" })
    ));
    assert!(threshold.steps(
        &t,
        &json!({ "id": "t", "level": 0.5, "below_for": "1s", "above_for": "1s" })
    ));
}
