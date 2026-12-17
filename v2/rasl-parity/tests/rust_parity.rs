//! The Rust runtime against Python's goldens: each golden's config is traced in Rust
//! (`rasl_parity::tracer`) and compared with the golden, at the S0 tolerance.
//!
//! The shipped configs are at the repository root, the per-node graphs in
//! `v2/parity/graphs/`. Govee is checked apart: its golden was recorded from Python before
//! mcurcio/rasl PR 32, which the Rust port follows (UDP `colorwc` datagrams instead of TCP
//! lines with segments), so the frames are compared and, of the packets, only the colours sent (rasl-p9g).
//!
//! Ignored by default, because whether golden parity gates CI is the owner's call. Run with
//! `cargo test -p rasl-parity --test rust_parity -- --ignored` (about 20 s in a debug build).

use std::path::{Path, PathBuf};

use rasl_parity::{compare, tracer, Tolerance, Trace};

fn v2() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

async fn rust_trace(config: &Path, ticks: u64) -> Trace {
    let mut out = Vec::new();
    tracer::trace(config, ticks, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{}: {e}", config.display()));
    Trace::read(&out[..]).expect("the tracer writes a readable trace")
}

async fn check(golden: PathBuf, config: PathBuf) {
    let golden_trace =
        Trace::read_path(&golden).unwrap_or_else(|e| panic!("{}: {e}", golden.display()));
    let ticks = golden_trace.ticks.len() as u64;
    let candidate = rust_trace(&config, ticks).await;
    let report = compare(&golden_trace, &candidate, &Tolerance::default(), 5);
    assert!(report.passed(), "{}: {report}", golden.display());
    assert!(
        report.frames > 0,
        "{}: no frames compared",
        golden.display()
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "golden parity: run with --ignored (not in CI until the owner decides)"]
async fn test_the_shipped_configs_match_python() {
    for name in ["family_room", "hyperhdr", "virtual"] {
        check(
            v2().join(format!("parity/golden/{name}.jsonl.gz")),
            v2().join(format!("../{name}.conf")),
        )
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "golden parity: run with --ignored (not in CI until the owner decides)"]
async fn test_every_node_graph_matches_python() {
    let dir = v2().join("parity/golden/graphs");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("golden graphs")
        .filter_map(|e| {
            let name = e.ok()?.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".jsonl.gz").map(str::to_string)
        })
        .filter(|n| n != "govee")
        .collect();
    names.sort();
    assert!(names.len() >= 31, "found {} golden graphs", names.len());
    for name in names {
        check(
            dir.join(format!("{name}.jsonl.gz")),
            v2().join(format!("parity/graphs/{name}.conf")),
        )
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "golden parity: run with --ignored (not in CI until the owner decides)"]
async fn test_govee_sends_python_s_colours_as_pr_32_datagrams() {
    let golden = Trace::read_path(v2().join("parity/golden/graphs/govee.jsonl.gz")).unwrap();
    let candidate = rust_trace(&v2().join("parity/graphs/govee.conf"), 300).await;
    let colours = |trace: &Trace| -> Vec<(u64, serde_json::Value)> {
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
        for tick in t.ticks.iter_mut().chain(std::iter::once(&mut t.shutdown)) {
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
