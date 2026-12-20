//! The engine against the golden traces recorded from Python: each golden's config is traced
//! (`rasl_parity::tracer`) and compared with the golden.
//!
//! The example configs are in `examples/`, the per-node graphs in `parity/graphs/`
//! ([`config_path`]). Govee is checked apart: its golden was recorded from Python before
//! mcurcio/rasl PR 32, which the engine follows (UDP `colorwc` datagrams instead of TCP
//! lines with segments), so the frames are compared and, of the packets, only the colours sent (rasl-p9g).
//!
//! Error rows are compared without Python's `Type: ` prefix, which a Rust error has no
//! counterpart for ([`tracer::strip_error_type`]).
//!
//! Ignored by default (a release build runs them in seconds, a debug build in minutes): CI's
//! blocking `golden-traces` job runs them. Run with
//! `cargo test --release -p rasl-parity --test rust_parity -- --ignored`.

use std::path::{Path, PathBuf};

use rasl_parity::{compare, tracer, Tolerance, Trace};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Where the config a golden's header names (`label`, its path when it was recorded, before the
/// repository took its Cargo layout) is now: `examples/` for the example configs, `parity/graphs/`
/// for the per-node graphs.
fn config_path(label: &str) -> PathBuf {
    match label.strip_prefix("v2/") {
        Some(graph) => root().join(graph),
        None => root().join("examples").join(label),
    }
}

/// The Rust trace of `label`'s config ([`config_path`]) over `ticks` ticks, keeping every
/// `every`-th; the trace's header names `label`, as the golden's does.
fn rust_trace(label: &str, ticks: i64, every: i64) -> Trace {
    let config = config_path(label);
    let run = tracer::Run {
        config: &config,
        label,
        ticks,
        record_every: every,
    };
    let out = tracer::trace(&run, Vec::new()).unwrap_or_else(|e| panic!("{label}: {e}"));
    Trace::read(&out[..]).expect("the tracer writes a readable trace")
}

/// `trace` with every error row's Python class name taken off.
fn without_error_types(mut trace: Trace) -> Trace {
    let all = trace
        .ticks
        .iter_mut()
        .chain([&mut trace.startup, &mut trace.shutdown]);
    for tick in all {
        for (_, error) in &mut tick.errors {
            *error = tracer::strip_error_type(error).to_string();
        }
    }
    trace
}

/// Stricter than the S0 contract's tolerance (4 ULP or 1e-6), which stays the comparer's
/// default: Rust is bit-exact with the goldens, so every float64 and every float32 must be
/// equal, except a float32 within 1e-18 of the golden. That floor admits only cancellation
/// residue around zero. In hyperhdr's 300-tick golden, three `rec709_to_rgb` values are `0.0` in
/// Python and at most `6.2e-19` in Rust (tick 148 `[3,0]`; tick 149 `[105,0]` and one more),
/// because colour-science's `XYZ_to_RGB` sums its matrix product in OpenBLAS's order and Rust in
/// index order. Their copies downstream (`leds_random_map`, `leds.pixels`) pass by the same
/// floor. The long goldens and every other golden pass with no floor at all. Any float32 of
/// magnitude above about 1e-11 that moves by one ULP fails.
const BIT_EXACT: Tolerance = Tolerance {
    f32_ulps: 0,
    f32_abs: 1e-18,
    f64_tol: 0.0,
};

fn check(golden: PathBuf) -> rasl_parity::Report {
    let golden_trace =
        Trace::read_path(&golden).unwrap_or_else(|e| panic!("{}: {e}", golden.display()));
    let label = golden_trace.header["config"]
        .as_str()
        .expect("config")
        .to_string();
    let ticks = golden_trace.header["ticks"].as_i64().expect("ticks");
    let every = golden_trace.header["record_every"]
        .as_i64()
        .expect("record_every");
    let candidate = rust_trace(&label, ticks, every);
    let report = compare(
        &without_error_types(golden_trace),
        &candidate,
        &BIT_EXACT,
        5,
    );
    assert!(report.passed(), "{}: {report}", golden.display());
    assert!(
        report.frames > 0,
        "{}: no frames compared",
        golden.display()
    );
    report
}

#[test]
#[ignore = "golden traces: CI's golden-traces job runs them in release"]
fn test_the_shipped_configs_match_python() {
    for name in ["family_room", "hyperhdr", "virtual"] {
        check(root().join(format!("parity/golden/{name}.jsonl.gz")));
    }
}

#[test]
#[ignore = "golden traces: CI's golden-traces job runs them in release"]
fn test_the_shipped_configs_match_python_over_12000_ticks() {
    for name in ["family_room", "hyperhdr", "virtual"] {
        check(root().join(format!("parity/golden/long/{name}.jsonl.gz")));
    }
}

#[test]
#[ignore = "golden traces: CI's golden-traces job runs them in release"]
fn test_every_node_graph_matches_python() {
    let dir = root().join("parity/golden/graphs");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("golden graphs")
        .filter_map(|e| {
            let name = e.ok()?.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".jsonl.gz").map(str::to_string)
        })
        .filter(|n| n != "govee")
        .collect();
    names.sort();
    assert!(names.len() >= 32, "found {} golden graphs", names.len());
    let failed: Vec<String> = names
        .iter()
        .filter_map(|name| {
            let golden = dir.join(format!("{name}.jsonl.gz"));
            std::panic::catch_unwind(|| check(golden)).err().map(|e| {
                e.downcast_ref::<String>()
                    .cloned()
                    .unwrap_or_else(|| name.clone())
            })
        })
        .collect();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
#[ignore = "golden traces: CI's golden-traces job runs them in release"]
fn test_govee_sends_python_s_colours_as_pr_32_datagrams() {
    let golden = Trace::read_path(root().join("parity/golden/graphs/govee.jsonl.gz")).unwrap();
    let candidate = rust_trace("v2/parity/graphs/govee.conf", 300, 1);
    let colours = |trace: &Trace| -> Vec<(i64, serde_json::Value)> {
        trace
            .ticks
            .iter()
            .flat_map(|t| t.packets.iter().map(move |p| (t.tick, p)))
            .map(|(tick, p)| {
                let body: serde_json::Value =
                    serde_json::from_slice(&p.bytes().expect("base64")).expect("JSON datagram");
                (tick, body["msg"]["data"]["color"].clone())
            })
            .collect()
    };
    // Every frame the graph publishes matches; only the packets differ in format
    let without_packets = |trace: &Trace| {
        let mut t = trace.clone();
        for tick in t.ticks.iter_mut().chain([&mut t.startup, &mut t.shutdown]) {
            tick.packets.clear();
        }
        t
    };
    let report = compare(
        &without_packets(&golden),
        &without_packets(&candidate),
        &Tolerance::default(),
        5,
    );
    assert!(report.passed(), "govee frames: {report}");
    assert!(report.frames > 0);
    let (g, c) = (colours(&golden), colours(&candidate));
    assert_eq!(g.len(), 300);
    assert_eq!(g, c);
    for t in &candidate.ticks {
        for p in &t.packets {
            assert_eq!(p.proto, "udp");
            assert_eq!(p.dest, "10.0.60.60:4003");
        }
    }
}
