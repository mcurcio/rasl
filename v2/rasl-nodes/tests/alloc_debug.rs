//! The real-time rule for ConsoleSink: once started, a pull only hands the frame to its
//! logging task (an Arc clone into a preallocated queue), so it allocates and frees nothing.
//! The colour transforms still write a fresh array on every pull (bead rasl-c9r).

use ndarray::Array2;
use rasl_graph::testing::alloc::{allocations, CountingAllocator};
use rasl_graph::testing::{test_context, TestIo};
use rasl_graph::{get_node_type, TickContext, Wiring};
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

#[tokio::test]
async fn a_console_sink_pull_allocates_nothing_even_when_its_queue_is_full() {
    let settings = json!({"id": "sink"});
    let mut node = (get_node_type("ConsoleSinkNode").unwrap().build)(&settings).unwrap();
    // The test context drops the logging task, so nothing drains the queue: the later pulls
    // take the full-queue path, which must not allocate either.
    let ctx = test_context("sink", Wiring::default());
    node.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(node.as_ref());
    io.set(
        "dmx",
        Frame::new("t", 0.0, MatrixPayload::new(Array2::zeros((512, 1)))),
    );
    node.pull(&tick(0), &mut io).unwrap();
    let calls = allocations(|| {
        for k in 1..2000 {
            node.pull(&tick(k), &mut io).unwrap();
        }
    });
    assert_eq!(calls, 0);
}
