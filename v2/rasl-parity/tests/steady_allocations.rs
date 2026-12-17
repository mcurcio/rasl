//! The show thread allocates nothing in steady state: every shipped config (at the
//! repository root) and every per-node graph in `v2/parity/graphs/` ticks, after a warm-up,
//! with no allocator call in [`rasl_runtime::Runtime::tick`] (the show's tick, inline).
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

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every graph checked, by its path from the repository root.
fn configs() -> Vec<String> {
    let mut configs: Vec<String> = ["family_room.conf", "hyperhdr.conf", "virtual.conf"]
        .map(String::from)
        .to_vec();
    let graphs = root().join("v2/parity/graphs");
    for entry in std::fs::read_dir(&graphs).expect("v2/parity/graphs is readable") {
        let path = entry.expect("a directory entry").path();
        if path.extension().is_some_and(|e| e == "conf") {
            let name = path.file_name().expect("a file name").to_string_lossy();
            configs.push(format!("v2/parity/graphs/{name}"));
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
