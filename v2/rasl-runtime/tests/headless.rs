//! A headless runtime ([`Runtime::headless`]), the editor's preview engine: ticked by hand,
//! on a simulated clock of its own, sharing nothing with any other runtime.

mod common;

use std::sync::atomic::Ordering;
use std::sync::Arc;

use common::*;
use rasl_runtime::{Runtime, Ticker};

fn names(nodes: Vec<(String, Box<dyn rasl_graph::Node>)>) -> Vec<rasl_runtime::NamedNode> {
    nodes
        .into_iter()
        .map(|(id, node)| (Arc::from(id), node))
        .collect()
}

/// Two headless runtimes in one process each keep their own clock and nodes: ticking one
/// moves nothing in the other. A multi-thread test runtime, where pausing tokio's clock
/// would panic: neither touches it.
#[tokio::test(flavor = "multi_thread")]
async fn two_headless_runtimes_stay_independent() {
    let (a, b) = (Probe::sink("sink", 10.0), Probe::sink("sink", 10.0));
    let (log_a, log_b) = (Arc::clone(&a.log), Arc::clone(&b.log));
    let mut one = Runtime::headless(plan(&["sink"], &[]), names(vec![a.boxed()])).unwrap();
    let mut two = Runtime::headless(plan(&["sink"], &[]), names(vec![b.boxed()])).unwrap();
    let mut first = Ticker::start(&mut one).await.unwrap();
    let mut second = Ticker::start(&mut two).await.unwrap();
    for at in [0.0, 1.0, 2.0] {
        first.tick(at).await.unwrap();
    }
    second.tick(5.0).await.unwrap();
    first.finish().await;
    second.finish().await;
    let times =
        |log: &SharedLog| -> Vec<f64> { log.lock().unwrap().ticks.iter().map(|t| t.t).collect() };
    assert_eq!(times(&log_a), [0.0, 1.0, 2.0]);
    assert_eq!(times(&log_b), [5.0]);
    assert_eq!(
        (log_a.lock().unwrap().stops, log_b.lock().unwrap().stops),
        (1, 1)
    );
}

/// A headless runtime disables no node for failing: a preview shows a failing tick as no
/// frame and goes on.
#[tokio::test]
async fn a_headless_runtime_disables_no_node_for_failing() {
    let sink = Probe::sink("sink", 10.0);
    sink.broken.store(true, Ordering::SeqCst);
    let log = Arc::clone(&sink.log);
    let mut runtime = Runtime::headless(plan(&["sink"], &[]), names(vec![sink.boxed()])).unwrap();
    let mut ticker = Ticker::start(&mut runtime).await.unwrap();
    for n in 0..30 {
        ticker.tick(f64::from(n) * 0.1).await.unwrap();
    }
    ticker.finish().await;
    // Far past the 10 failures in a row after which a config's run disables a node
    assert_eq!(log.lock().unwrap().ticks.len(), 30);
}

/// A node whose stop writes to its I/O task and waits for its answer stops: the write
/// itself wakes the task (no tick rings the bell then, and no thread rings it for the
/// runtime: waking is event-driven).
#[tokio::test]
async fn a_stop_that_waits_for_its_io_task_is_woken_by_its_own_write() {
    let mut sink = Probe::sink("sink", 10.0);
    sink.stop_waits_for_task = true;
    let log = Arc::clone(&sink.log);
    let waiting = Arc::clone(&sink.io_task_waiting);
    let mut runtime = Runtime::headless(plan(&["sink"], &[]), names(vec![sink.boxed()])).unwrap();
    let mut ticker = Ticker::start(&mut runtime).await.unwrap();
    ticker.tick(0.0).await.unwrap();
    // The I/O task waits on its mailbox before the stop writes to it (one thread: it runs
    // to its wait before this goes on)
    waiting.notified().await;
    tokio::time::timeout(std::time::Duration::from_secs(10), ticker.finish())
        .await
        .expect("the stop's write wakes its I/O task");
    assert_eq!(log.lock().unwrap().stops, 1);
}
