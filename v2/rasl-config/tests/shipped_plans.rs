//! The three configs at the repository root build the same plan as Python: the plan dump
//! (`ExecutionPlan::plan_dump`) of each equals the one `tools/parity/plans.py` wrote from
//! Python (`v2/parity/plans/<name>.json`).
//!
//! Ignored until every node type the configs name is registered in Rust (the effect and
//! colour node crates, and the device crate's sinks); run with `cargo test -- --ignored`.

use std::path::Path;

// The node crates register their types through inventory, which links only crates in use.
use rasl_devices as _;
use rasl_nodes as _;

fn check(name: &str) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let config = root.join(format!("{name}.conf"));
    let plan = rasl_config::load_config(&config).unwrap_or_else(|e| panic!("{name}: {e}"));
    let got = plan.plan_dump(&format!("{name}.conf"));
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
#[ignore = "needs every node type the config names registered in Rust (S5a, S5b, S6)"]
fn test_family_room_builds_the_same_plan_as_python() {
    check("family_room");
}

#[test]
#[ignore = "needs every node type the config names registered in Rust (S5a, S5b, S6)"]
fn test_hyperhdr_builds_the_same_plan_as_python() {
    check("hyperhdr");
}

#[test]
#[ignore = "needs every node type the config names registered in Rust (S5a, S5b, S6)"]
fn test_virtual_builds_the_same_plan_as_python() {
    check("virtual");
}
