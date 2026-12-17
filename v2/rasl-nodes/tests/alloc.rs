//! The real-time rule for the effect nodes that keep their output buffers (SeededRandom,
//! Waveform, cron): once running, a pull allocates and frees nothing. The other effect nodes
//! write a fresh array on every pull, as Python's do, until bead rasl-r7t.

use ndarray::Array2;
use rasl_graph::testing::alloc::{allocations, CountingAllocator};
use rasl_graph::testing::{test_context, TestIo};
use rasl_graph::{get_node_type, Node, TickContext};
use rasl_signal::{Frame, MatrixPayload};
use serde_json::json;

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

// BOOL has a validator, so `MatrixPayload::shared` copies the committed buffer (two
// allocations per commit) instead of sharing it: the fix is in rasl-graph/rasl-signal,
// bead rasl-b0v. Un-ignore once commit validates the back buffer in place.
#[tokio::test]
#[ignore = "rasl-b0v: a BOOL commit copies its buffer"]
async fn a_started_cron_pull_allocates_nothing() {
    let mut node = build("cron", json!({"id": "c", "schedule": "* * * * *"}));
    let ctx = test_context("c", Default::default());
    node.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(node.as_ref());
    assert_eq!(steady_pull_calls(node.as_mut(), &mut io), 0);
}
