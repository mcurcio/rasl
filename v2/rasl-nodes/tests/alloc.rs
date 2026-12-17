//! The real-time rule for the effect nodes that keep their output buffers (SeededRandom,
//! Waveform, cron): once running, a pull allocates and frees nothing, a Waveform's fade
//! after a reload included. The other effect nodes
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
    TickContext {
        tick: n,
        t,
        dt: 0.025,
        wall_time: t,
    }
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

/// A reload with a transition: taking the settings (`apply_update_eased`) frees only the
/// prepared settings it is handed, as dropping them would, and every pull of the fade,
/// the one that starts it included, allocates nothing.
#[test]
fn a_waveform_fading_to_a_new_frequency_allocates_nothing() {
    let ty = get_node_type("WaveformNode").unwrap();
    let old = json!({"id": "w", "shape": "attack_decay", "output_channels": 530});
    let new = json!({"id": "w", "shape": "attack_decay", "output_channels": 530,
                     "frequency_hz": 3.5, "attack_ratio": 0.6});
    let prepared = || match rasl_graph::prepare_update(ty, &old, ty, &new).unwrap() {
        rasl_graph::PreparedUpdate::InPlace { own, .. } => own,
        rasl_graph::PreparedUpdate::Restart(_) => panic!("expected in place"),
    };
    for modulated in [false, true] {
        let mut node = build("WaveformNode", old.clone());
        let mut io = TestIo::for_node(node.as_ref());
        if modulated {
            let column = |v: f32| MatrixPayload::new(Array2::from_elem((200, 1), v));
            io.set("phase", Frame::new("p", 0.0, column(0.25)));
            io.set("speed", Frame::new("s", 0.0, column(1.5)));
        } else {
            io.clear("phase").clear("speed");
        }
        let mut published = None;
        for k in 0..2 {
            node.pull(&tick(k), &mut io).unwrap();
            published = io.buffers_mut("out").unwrap().publish();
        }
        let (own, same) = (prepared(), prepared());
        let applying = allocations(|| node.apply_update_eased(own, 2.0));
        assert_eq!(
            applying,
            allocations(|| drop(same)),
            "modulated {modulated}"
        );
        // 50 pulls of 25 ms: all inside the 2 s fade
        let calls = allocations(|| {
            for k in 2..52 {
                node.pull(&tick(k), &mut io).unwrap();
                published = io.buffers_mut("out").unwrap().publish();
            }
        });
        drop(published);
        assert_eq!(calls, 0, "modulated {modulated}");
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
