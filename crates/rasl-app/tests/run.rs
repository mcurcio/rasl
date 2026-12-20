//! The binary's run path, in process: a shipped config on the real show thread
//! (`ShowMode::Thread`, the system clock) ticks and pulls its sinks. The golden traces run
//! the same tick body inline; this checks the thread path does too.

use std::path::Path;

use rasl_app::engine::Engine;
use rasl_runtime::{RuntimeError, ShowMode};

fn config(name: &str) -> Engine {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../examples/{name}"));
    Engine::load(&path).unwrap_or_else(|e| panic!("{name}: {e}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn virtual_conf_ticks_on_the_show_thread() {
    let (mut runtime, _updater) = config("virtual.conf")
        .into_runtime(None, ShowMode::default())
        .expect("a runtime");
    let handle = runtime.handle();
    // virtual.conf's one rate driver is a 1 Hz console: ticks at 0, 1 and 2 s
    runtime.stop_after(2.5);
    runtime.run().await.expect("runs and stops");
    let stats = handle.stats();
    assert_eq!(
        stats.timing.total_ticks, 3,
        "the show thread ticked on time"
    );
    let pulls: u64 = stats
        .monitor
        .get_all_stats()
        .values()
        .map(|s| s.success_count)
        .sum();
    assert!(pulls > 0, "nodes were pulled on the show thread");
}

struct Nothing;

impl rasl_runtime::TickObserver for Nothing {
    fn published(&mut self, _: &str, _: &str, _: &rasl_signal::Frame) {}
    fn input(&mut self, _: &str, _: &str, _: &rasl_signal::Frame) {}
    fn failed(&mut self, _: &str, _: &rasl_graph::NodeError) {}
}

#[tokio::test(flavor = "multi_thread")]
async fn an_observer_is_refused_on_the_show_thread() {
    let (mut runtime, _updater) = config("virtual.conf")
        .into_runtime(None, ShowMode::default())
        .expect("a runtime");
    runtime.executor_mut().observer = Some(Box::new(Nothing));
    assert!(matches!(runtime.run().await, Err(RuntimeError::Observer)));
}
