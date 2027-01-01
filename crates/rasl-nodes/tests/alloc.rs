//! The real-time rule for the effect nodes that keep their output buffers (SeededRandom,
//! Waveform, cron, CueStack, Crossfade, MatchDistribution): once running, a pull allocates and frees nothing. The other
//! effect nodes write a fresh array on every pull, as Python's do, until bead rasl-r7t.

use ndarray::Array2;
use rasl_graph::testing::alloc::{allocations, uncounted, CountingAllocator};
use rasl_graph::testing::{TestIo, UnsharedResources};
use rasl_graph::{get_node_type, Node, NodeContext, TickContext};
use rasl_nodes::recorder::{RecorderConfig, RecorderNode};
use rasl_signal::{CountSource, Frame, MatrixPayload, RollingCounter};
use serde_json::json;
use std::collections::BTreeMap;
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
fn a_match_distribution_pull_allocates_nothing() {
    let mut node = build("MatchDistributionNode", json!({"id": "m", "count": 530}));
    let mut io = TestIo::for_node(node.as_ref());
    let rows = Array2::from_shape_fn((1296, 3), |(r, c)| ((r * 7 + c * 31) % 97) as f32 / 97.0);
    io.set("rows", Frame::new("r", 0.0, MatrixPayload::new(rows)));
    io.set(
        "shares",
        Frame::new("s", 0.0, MatrixPayload::new(Array2::ones((1296, 1)))),
    );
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

/// A CueStack pull that a go, back or halt press moves (starting, reversing or stopping a
/// fade) allocates nothing: the stepping pull itself is in the window. Published as a
/// runtime does, keeping only each output's newest frame.
#[test]
fn a_cue_stack_pull_that_steps_allocates_nothing() {
    let mut node = build(
        "CueStackNode",
        json!({"id": "s", "cues": [{}, {"fade": 1.0}, {"fade": 1.0}]}),
    );
    let mut io = TestIo::for_node(node.as_ref());
    for i in 0..3 {
        let look = MatrixPayload::new(Array2::from_elem((2, 1), 100.0 * (i as f32 + 1.0)));
        io.set(&format!("cue{i}"), Frame::new("c", 0.0, look));
    }
    let mut counts = BTreeMap::new();
    for name in ["go", "back", "halt"] {
        let c = RollingCounter::start();
        io.set(name, Frame::new(name, 0.0, c));
        counts.insert(name, c);
    }
    io.clear("goto");
    let (mut out, mut cue) = (None, None);
    let mut cues = Vec::with_capacity(64);
    let mut pull = |k: u64, io: &mut TestIo| {
        node.pull(&tick(k), io).unwrap();
        out = io.buffers_mut("out").unwrap().publish();
        cue = io.buffers_mut("cue").unwrap().publish();
        let at = cue.as_ref().and_then(|f| f.payload().as_matrix());
        cues.push(at.map(|m| m.data()[[0, 0]]));
    };
    // The presses, made before the window: a go, go, back or halt before every pull
    let presses: Vec<(&str, Frame)> = (0..62)
        .map(|n| {
            let name = ["go", "go", "back", "halt"][n % 4];
            let c = counts[name].advanced(1);
            counts.insert(name, c);
            (name, Frame::new(name, 0.0, c))
        })
        .collect();
    let (warm, steps) = presses.split_at(6);
    let mut k = 0..;
    // Warm up: the first pull takes each count's first reading; the next see each look's
    // shape and make the outputs' buffers (CueStack "allocates nothing once each look's
    // shape has been seen")
    pull(k.next().unwrap(), &mut io);
    for (name, press) in warm {
        io.set(name, press.clone());
        pull(k.next().unwrap(), &mut io);
    }
    let calls = allocations(|| {
        for ((name, press), k) in steps.iter().zip(k) {
            // The runtime writes the input outside the pull; only the pull is counted
            uncounted(|| io.set(name, press.clone()));
            pull(k, &mut io);
        }
    });
    drop((out, cue));
    assert_eq!(calls, 0);
    let stepped = &cues[1 + warm.len()..];
    assert!(
        stepped.windows(2).any(|w| w[0] != w[1]),
        "the presses in the window moved the stack: {stepped:?}"
    );
}

#[test]
fn a_crossfade_pull_allocates_nothing_whichever_input_it_converts() {
    let color = |ty: &'static rasl_signal::PayloadType| {
        let row = Array2::from_elem((200, ty.components.unwrap()), 0.5);
        Frame::new("c", 0.0, rasl_color::new_color(ty, row, None).unwrap())
    };
    let (lab, hsbk) = (&rasl_color::OKLAB, &rasl_color::HSBK);
    for (first, second) in [(hsbk, hsbk), (lab, hsbk), (hsbk, lab)] {
        // Both there, then the one the selector does not pick silent
        for (silent, picked) in [(None, 1.0), (Some("input0"), 1.0), (Some("input1"), 0.0)] {
            let mut node = build("Crossfade", json!({"id": "x", "seconds": 0.5}));
            let mut io = TestIo::for_node(node.as_ref());
            io.set("input0", color(first)).set("input1", color(second));
            if let Some(port) = silent {
                io.clear(port);
            }
            let select = MatrixPayload::of_type(
                &rasl_signal::BOOL,
                Array2::from_elem((1, 1), picked),
                Default::default(),
            );
            io.set("selector", Frame::new("s", 0.0, select.unwrap()));
            io.set_width("out", 4).set_carries("out", hsbk);
            assert_eq!(
                steady_pull_calls(node.as_mut(), &mut io),
                0,
                "{} to {}, {silent:?} silent",
                first.class_name,
                second.class_name
            );
        }
    }
}

/// Every payload kind, switched on by an input, with the task that writes running beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_recorder_pull_allocates_nothing() {
    let root = std::env::temp_dir().join(format!("rasl-recorder-alloc-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let config = RecorderConfig::parse(
        &json!({"id": "r", "ports": ["picture", "count"], "max_size": "1GB"}),
    )
    .unwrap();
    let mut node = RecorderNode::new(&config, Some(root.clone()));
    let ctx = running_context();
    node.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(&node);
    let matrix = |rows, value| {
        let data = Array2::from_elem((rows, 3), value);
        Frame::new("t", 0.0, MatrixPayload::new(data))
    };
    io.set("picture", matrix(1296, 0.5));
    io.set(
        "count",
        Frame::new(
            "c",
            0.0,
            RollingCounter::new(3, 65536, CountSource::issue()).unwrap(),
        ),
    );
    io.set(
        "on",
        Frame::new("on", 0.0, MatrixPayload::new(Array2::ones((1, 1)))),
    );
    let calls = allocations(|| {
        for k in 0..50 {
            node.pull(&tick(k), &mut io).unwrap();
        }
    });
    node.stop(&ctx).await.unwrap();
    let saved = std::fs::read_dir(root.join("r")).unwrap().count();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!((calls, saved), (0, 1));
}
