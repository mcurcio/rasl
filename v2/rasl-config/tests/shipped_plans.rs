//! The three configs at the repository root, and every per-node parity graph, build the same
//! plan as Python: the plan dump
//! (`ExecutionPlan::plan_dump`) of each equals the one `tools/parity/plans.py` wrote from
//! Python (`v2/parity/plans/<name>.json`).
//!
//! The node crates (`rasl-nodes`, `rasl-devices`) are dev-dependencies, so every node type the
//! configs name is registered.

use std::path::Path;

// The node crates register their types through inventory, which links only crates in use.
use rasl_devices as _;
use rasl_nodes as _;

/// Input ports the Rust runtime adds that Python's node types lack (time model T5: phase
/// from a Cycle), by node type. The comparison leaves them out of Rust's description; every
/// other port must match.
const RUST_ONLY_INPUTS: &[(&str, &str)] =
    &[("WaveformNode", "cycle"), ("TwinkleEffectNode", "cycle")];

/// `dump` without the [`RUST_ONLY_INPUTS`].
fn without_rust_only_inputs(mut dump: serde_json::Value) -> serde_json::Value {
    if let Some(nodes) = dump["describe"]["nodes"].as_array_mut() {
        for node in nodes {
            let ty = node["type"].as_str().unwrap_or_default().to_string();
            if let Some(inputs) = node["inputs"].as_array_mut() {
                inputs.retain(|port| {
                    !RUST_ONLY_INPUTS
                        .iter()
                        .any(|(t, p)| *t == ty && port.as_str() == Some(p))
                });
            }
        }
    }
    dump
}

/// Every node of the plan has a time model in `describe.time`, and every output of it a
/// seekability (Rust only, so not in Python's dump).
fn check_time(name: &str, dump: &serde_json::Value) {
    let time = dump["describe"]["time"].as_object().expect("describe.time");
    for node in dump["describe"]["nodes"].as_array().expect("nodes") {
        let id = node["id"].as_str().unwrap();
        let entry = &time[id];
        assert!(entry["model"].is_string(), "{name}: {id} has no time model");
        for port in node["outputs"].as_array().unwrap() {
            let port = port.as_str().unwrap();
            assert!(
                entry["outputs"][port].is_string(),
                "{name}: {id}.{port} has no seekability"
            );
        }
    }
}

fn check(name: &str) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let config = root.join(format!("{name}.conf"));
    let plan = rasl_config::load_config(&config).unwrap_or_else(|e| panic!("{name}: {e}"));
    // describe.time and the cycle inputs are Rust only
    let dump = plan.plan_dump(&format!("{name}.conf"));
    check_time(name, &dump);
    let got = without_rust_only_inputs(rasl_graph::python_comparable(&dump));
    let expected_path = root.join(format!("v2/parity/plans/{name}.json"));
    let text = std::fs::read_to_string(&expected_path)
        .unwrap_or_else(|e| panic!("{}: {e}", expected_path.display()));
    let expected: serde_json::Value = serde_json::from_str(&text).expect("valid JSON");
    assert_eq!(
        got,
        expected,
        "{name}: the plan differs from Python's\n--- got:\n{}",
        serde_json::to_string_pretty(&got).unwrap_or_default()
    );
}

#[test]
fn test_family_room_builds_the_same_plan_as_python() {
    check("family_room");
}

#[test]
fn test_hyperhdr_builds_the_same_plan_as_python() {
    check("hyperhdr");
}

#[test]
fn test_virtual_builds_the_same_plan_as_python() {
    check("virtual");
}

/// Every per-node parity graph (`v2/parity/graphs/*.conf`) builds the plan Python dumped for it
/// (`v2/parity/plans/graphs/<name>.json`).
#[test]
fn test_every_parity_graph_builds_the_same_plan_as_python() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut names: Vec<String> = std::fs::read_dir(root.join("v2/parity/graphs"))
        .expect("the parity graphs")
        .filter_map(|e| {
            let path = e.expect("an entry").path();
            (path.extension()? == "conf").then(|| path.file_stem()?.to_str().map(str::to_string))?
        })
        .collect();
    names.sort();
    assert!(!names.is_empty(), "no parity graphs found");
    for name in &names {
        let config = root.join(format!("v2/parity/graphs/{name}.conf"));
        let plan = rasl_config::load_config(&config).unwrap_or_else(|e| panic!("{name}: {e}"));
        // describe.time and the cycle inputs are Rust only
        let got = without_rust_only_inputs(rasl_graph::python_comparable(
            &plan.plan_dump(&format!("{name}.conf")),
        ));
        let expected_path = root.join(format!("v2/parity/plans/graphs/{name}.json"));
        let text = std::fs::read_to_string(&expected_path)
            .unwrap_or_else(|e| panic!("{}: {e}", expected_path.display()));
        let expected: serde_json::Value = serde_json::from_str(&text).expect("valid JSON");
        assert_eq!(
            got,
            expected,
            "{name}: the plan differs from Python's\n--- got:\n{}",
            serde_json::to_string_pretty(&got).unwrap_or_default()
        );
    }
}
