//! The real-time rule for the effect nodes that keep their output buffers (SeededRandom,
//! Waveform, cron): once running, a pull allocates and frees nothing. The other effect nodes
//! write a fresh array on every pull, as Python's do, until bead rasl-r7t.

use ndarray::Array2;
use rasl_graph::testing::alloc::{allocations, CountingAllocator};
use rasl_graph::testing::{TestIo, UnsharedResources};
use rasl_graph::{get_node_type, Node, NodeContext, TickContext};
use rasl_signal::{Frame, MatrixPayload};
use serde_json::json;
use std::sync::Arc;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Link the node registry in.
use rasl_nodes as _;

fn tick(n: u64) -> TickContext {
    let t = n as f64 * 0.025;
    TickContext::new(n, t, 0.025, t)
}

/// Allocator calls made by 50 steady pulls of `node`, published as a runtime does (keeping
/// only the newest frame), after two pulls that make the output's two buffers.
fn steady_pull_calls(node: &mut dyn Node, io: &mut TestIo) -> u64 {
    let mut published = None;
    let mut run = |from: u64, n: u64, io: &mut TestIo| {
        for k in from..from + n {
            node.pull(&tick(k), io).unwrap();
            published = io.buffers_mut("out").unwrap().publish();
        }
    };
    run(0, 2, io);
    let calls = allocations(|| run(2, 50, io));
    drop(published);
    assert_eq!(io.buffers("out").unwrap().fallbacks(), 0);
    calls
}

/// A context whose background tasks run on the test's tokio runtime (cron fails its pulls
/// once its clock task is gone).
fn running_context() -> NodeContext {
    NodeContext::new(
        "n",
        Arc::new(UnsharedResources::default()),
        Default::default(),
        |task| {
            tokio::spawn(task);
        },
        |_| None,
    )
}

fn build(name: &str, settings: serde_json::Value) -> Box<dyn Node> {
    (get_node_type(name).unwrap().build)(&settings).unwrap()
}

#[test]
fn a_seeded_random_pull_allocates_nothing() {
    let mut node = build(
        "SeededRandomNode",
        json!({"id": "r", "output_channels": 530}),
    );
    let mut io = TestIo::for_node(node.as_ref());
    assert_eq!(steady_pull_calls(node.as_mut(), &mut io), 0);
}

#[test]
fn a_waveform_pull_allocates_nothing_with_or_without_modulation() {
    for modulated in [false, true] {
        let mut node = build(
            "WaveformNode",
            json!({"id": "w", "shape": "attack_decay", "output_channels": 530}),
        );
        let mut io = TestIo::for_node(node.as_ref());
        if modulated {
            let column = |v: f32| MatrixPayload::new(Array2::from_elem((200, 1), v));
            io.set("phase", Frame::new("p", 0.0, column(0.25)));
            io.set("speed", Frame::new("s", 0.0, column(1.5)));
        } else {
            io.clear("phase").clear("speed");
        }
        assert_eq!(
            steady_pull_calls(node.as_mut(), &mut io),
            0,
            "modulated {modulated}"
        );
    }
}

/// Taking eased settings in place (`apply_update_eased`, on the show thread at a swap)
/// allocates nothing: it makes no more allocator calls than dropping the prepared settings
/// would (the frees of the box, or of the settings it replaces, rasl-v22e). Checked as a
/// fade starts, mid-fade, and at 0 s.
#[test]
fn taking_eased_settings_allocates_nothing() {
    let cases = [
        (
            "MathNode",
            json!({"id": "m", "operation": "lerp", "mix": 0.2, "constant_b": 0.1}),
            json!({"id": "m", "operation": "lerp", "mix": 0.9, "constant_b": 0.7}),
        ),
        (
            "EnergyNode",
            json!({"id": "e", "gain": 1.0}),
            json!({"id": "e", "gain": 6.0}),
        ),
        (
            "BandsNode",
            json!({"id": "b", "count": 30, "blend": 0.1}),
            json!({"id": "b", "count": 30, "blend": 0.8}),
        ),
        (
            "PropagateNode",
            json!({"id": "p", "spread": "1s"}),
            json!({"id": "p", "spread": "0.2s"}),
        ),
        (
            "WaveformNode",
            json!({"id": "w", "frequency_hz": 1.0, "attack_ratio": 0.2, "output_channels": 64}),
            json!({"id": "w", "frequency_hz": 3.0, "attack_ratio": 0.6, "output_channels": 64}),
        ),
        (
            "TwinkleEffectNode",
            json!({"id": "t", "frequency_hz": 1.0}),
            json!({"id": "t", "frequency_hz": 2.5}),
        ),
    ];
    for (name, old, new) in cases {
        let ty = get_node_type(name).unwrap();
        let prepared =
            |from: &serde_json::Value, to: &serde_json::Value| match rasl_graph::prepare_update(
                ty, from, ty, to,
            )
            .unwrap()
            {
                rasl_graph::PreparedUpdate::InPlace { own, .. } => own,
                rasl_graph::PreparedUpdate::Restart(_) => panic!("{name}: expected in place"),
            };
        let mut node = build(name, old.clone());
        for (from, to, seconds) in [(&old, &new, 2.0), (&new, &old, 2.0), (&old, &new, 0.0)] {
            let (own, same) = (prepared(from, to), prepared(from, to));
            let applying = allocations(|| node.apply_update_eased(own, seconds));
            assert_eq!(applying, allocations(|| drop(same)), "{name} {seconds} s");
        }
    }
}

#[tokio::test]
async fn a_started_cron_pull_allocates_nothing() {
    let mut node = build("cron", json!({"id": "c", "schedule": "* * * * *"}));
    let ctx = running_context();
    node.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(node.as_ref());
    assert_eq!(steady_pull_calls(node.as_mut(), &mut io), 0);
}

/// Allocator calls of the first pull of a node built from `settings`, on outputs that an
/// earlier node of the same settings already warmed (so only the new node's own first pull
/// is counted: its kept frame header must already share its metadata).
async fn first_pull_calls(name: &str, settings: serde_json::Value) -> u64 {
    let start = |mut node: Box<dyn Node>| async move {
        node.start(&running_context()).await.unwrap();
        node
    };
    let mut warm = start(build(name, settings.clone())).await;
    let mut io = TestIo::for_node(warm.as_ref());
    let mut published = None;
    for k in 0..2 {
        warm.pull(&tick(k), &mut io).unwrap();
        published = io.buffers_mut("out").unwrap().publish();
    }
    let mut node = start(build(name, settings)).await;
    let calls = allocations(|| {
        node.pull(&tick(2), &mut io).unwrap();
        published = io.buffers_mut("out").unwrap().publish();
    });
    drop(published);
    calls
}

#[tokio::test]
async fn a_new_node_s_first_pull_frees_nothing() {
    let cases = [
        (
            "SeededRandomNode",
            json!({"id": "n", "output_channels": 30}),
        ),
        ("WaveformNode", json!({"id": "n", "output_channels": 30})),
        ("cron", json!({"id": "n", "schedule": "* * * * *"})),
    ];
    for (name, settings) in cases {
        assert_eq!(first_pull_calls(name, settings).await, 0, "{name}");
    }
}

/// A Waveform whose frequency eases after a reload (its phase integrating) still pulls
/// without allocating.
#[test]
fn a_waveform_pull_allocates_nothing_while_its_frequency_eases() {
    let ty = get_node_type("WaveformNode").unwrap();
    let old = json!({"id": "w", "frequency_hz": 1.0, "output_channels": 530});
    let new = json!({"id": "w", "frequency_hz": 5.0, "output_channels": 530});
    let mut node = build("WaveformNode", old.clone());
    let mut io = TestIo::for_node(node.as_ref());
    let column = |v: f32| MatrixPayload::new(Array2::from_elem((200, 1), v));
    io.set("speed", Frame::new("s", 0.0, column(1.5)));
    io.clear("phase");
    node.pull(&tick(0), &mut io).unwrap();
    match rasl_graph::prepare_update(ty, &old, ty, &new).unwrap() {
        rasl_graph::PreparedUpdate::InPlace { own, .. } => node.apply_update_eased(own, 100.0),
        rasl_graph::PreparedUpdate::Restart(_) => panic!("expected in place"),
    }
    assert_eq!(steady_pull_calls(node.as_mut(), &mut io), 0);
}

#[test]
fn cycle_and_cycle_blend_pulls_allocate_nothing() {
    let mut cycle = build("CycleNode", json!({"id": "c", "output_channels": 64}));
    let mut io = TestIo::for_node(cycle.as_ref());
    let column = |v: f32| MatrixPayload::new(Array2::from_elem((64, 1), v));
    io.set("speed", Frame::new("s", 0.0, column(1.5)));
    assert_eq!(steady_pull_calls(cycle.as_mut(), &mut io), 0);

    let mut blend = build("CycleBlendNode", json!({"id": "b", "mix": 0.3}));
    let mut io = TestIo::for_node(blend.as_ref());
    io.set("a", Frame::new("a", 0.0, column(0.2)));
    io.set("b", Frame::new("b", 0.0, column(0.7)));
    io.clear("mix");
    assert_eq!(steady_pull_calls(blend.as_mut(), &mut io), 0);
}

/// Option C (time model decision 2): Waveform, Twinkle and Cycle follow a move to another
/// show clock by shifting their phase anchors, on the show thread at the swap, with no
/// allocation; Waveform's output then carries on from where it was.
#[test]
fn a_rebase_on_a_clock_move_allocates_nothing_and_keeps_the_waveform_continuous() {
    let first = |io: &TestIo| -> f32 {
        io.last("out")
            .unwrap()
            .payload()
            .as_matrix()
            .unwrap()
            .data()[[0, 0]]
    };
    let at = |t: f64| TickContext::new(0, t, 0.1, t);
    let mut wave = build(
        "WaveformNode",
        json!({"id": "w", "shape": "sawtooth", "frequency_hz": 0.1}),
    );
    let mut io = TestIo::for_node(wave.as_ref());
    io.clear("phase").clear("speed").clear("cycle");
    wave.pull(&at(9.9), &mut io).unwrap();
    wave.pull(&at(10.0), &mut io).unwrap();
    assert!(wave.rebases_show_time());
    // Moved to a clock that shows 3.0 where the old one showed 10.0
    let calls = allocations(|| wave.rebase_show_time(10.0, 3.0));
    assert_eq!(calls, 0);
    wave.pull(&at(3.1), &mut io).unwrap();
    io.publish();
    // The phase of 10.1 s (0.01 of a cycle), not a fresh node's 0.31
    assert!((first(&io) - 0.01).abs() < 1e-5, "{}", first(&io));
    for (name, settings) in [
        ("TwinkleEffectNode", json!({"id": "t"})),
        ("CycleNode", json!({"id": "c", "output_channels": 64})),
    ] {
        let mut node = build(name, settings);
        let mut io = TestIo::for_node(node.as_ref());
        for port in ["speed", "phase", "cycle"] {
            if node.inputs().iter().any(|(p, _)| p == port) {
                io.clear(port);
            }
        }
        if node.inputs().iter().any(|(p, _)| p == "input") {
            let pixels = MatrixPayload::new(Array2::from_elem((64, 3), 0.5));
            io.set("input", Frame::new("i", 0.0, pixels));
        }
        node.pull(&at(10.0), &mut io).unwrap();
        assert!(node.rebases_show_time(), "{name}");
        assert_eq!(
            allocations(|| node.rebase_show_time(10.0, 3.0)),
            0,
            "{name}"
        );
    }
}

/// Matt, 2026-12-17 (2a): Smooth and CueStack keep running on a clock move, as they are
/// (their state follows the wall clock), so a cue stack does not go back to its home cue.
#[test]
fn smooth_and_cue_stack_keep_running_on_a_clock_move() {
    for (name, settings) in [
        ("SmoothNode", json!({"id": "s"})),
        (
            "CueStackNode",
            json!({"id": "q", "cues": [{"fade": 1.0}, {"fade": 0.5}]}),
        ),
    ] {
        let mut node = build(name, settings);
        assert!(node.rebases_show_time(), "{name}");
        assert_eq!(
            allocations(|| node.rebase_show_time(10.0, 3.0)),
            0,
            "{name}"
        );
    }
}
