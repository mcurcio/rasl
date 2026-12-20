//! The show thread allocates nothing in steady state: every shipped config (at the
//! repository root) and every per-node graph in `parity/graphs/` ticks, after a warm-up,
//! with no allocator call in the show thread's own tick
//! ([`rasl_runtime::Runtime::tick_as_show_thread`]: lateness, statistics and due times
//! included; the control side's turn after it is not counted).
//!
//! Not covered: a reader that holds a frame longer than the ideal schedule here lets it
//! (the tracer lets every task run before each tick, so the double buffers never fall
//! back), the first pull of nodes a reload makes, and the paths the shipped graphs do not
//! reach (a model outside Lift's light models, Compose widening, Propagate on a type it
//! cannot keep).
//!
//! Each graph runs as the parity tracer runs it ([`tracer::tick_allocations`]: simulated
//! clocks, the sACN stimulus, offline devices), recording nothing. Offline device sends are
//! not counted: a running runtime makes them on each device's own task. The warm-up lets
//! reused buffers and scratch arrays reach their size; nothing is counted in it.

use std::path::{Path, PathBuf};

use rasl_graph::testing::alloc::CountingAllocator;
use rasl_parity::tracer;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Ticks per graph: 20 s at 30 Hz.
const TICKS: i64 = 600;
/// Ticks not counted at the start.
const WARM_UP: usize = 150;
/// The last tick of the warm-up that may allocate: a graph still allocating later is
/// ramping up slowly (a history growing with a spread), which a longer setting would
/// carry past any fixed warm-up.
const SETTLED_BY: usize = 100;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every graph checked, by its path from the repository root.
fn configs() -> Vec<String> {
    let mut configs: Vec<String> = [
        "examples/family_room.conf",
        "examples/hyperhdr.conf",
        "examples/virtual.conf",
    ]
    .map(String::from)
    .to_vec();
    let graphs = root().join("parity/graphs");
    for entry in std::fs::read_dir(&graphs).expect("parity/graphs is readable") {
        let path = entry.expect("a directory entry").path();
        if path.extension().is_some_and(|e| e == "conf") {
            let name = path.file_name().expect("a file name").to_string_lossy();
            configs.push(format!("parity/graphs/{name}"));
        }
    }
    configs.sort();
    configs
}

#[test]
fn every_shipped_config_and_parity_graph_ticks_without_allocating() {
    let configs = configs();
    assert!(configs.len() > 30, "the parity graphs are found");
    let mut failures = Vec::new();
    for label in &configs {
        let config = root().join(label);
        let run = tracer::Run {
            config: &config,
            label,
            ticks: TICKS,
            record_every: 1,
        };
        let calls = tracer::tick_allocations(&run).unwrap_or_else(|e| panic!("{label}: {e}"));
        if let Some(last) = calls[..WARM_UP.min(calls.len())]
            .iter()
            .rposition(|&c| c > 0)
            .filter(|&last| last > SETTLED_BY)
        {
            failures.push(format!(
                "{label}: still allocating at tick {last} of the warm-up (settled by {SETTLED_BY})"
            ));
        }
        let steady = &calls[WARM_UP.min(calls.len())..];
        let total: u64 = steady.iter().sum();
        if total > 0 {
            let first = steady
                .iter()
                .position(|&c| c > 0)
                .expect("a tick allocated")
                + WARM_UP;
            failures.push(format!(
                "{label}: {total} allocator calls in {} ticks (first at tick {first})",
                steady.len()
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "the show allocated in steady state:\n{}",
        failures.join("\n")
    );
}
