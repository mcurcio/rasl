//! Python parity: each `parity/*.conf` runs through the config stages short of building nodes
//! (load, graph lines, expansion, `ui` and `runtime` settings), and the outcome must equal what
//! Python recorded in `parity/expected.json` (`parity/generate.py`): the plan ids, or the error
//! exactly as Python's `str(ConfigError)` prints it.

mod common;

use std::path::Path;

use rasl_config::expand::expand;
use rasl_config::parse_document;
use rasl_config::settings::{runtime_settings, ui_settings};
use rasl_config::structure::read_graph_lines;
use rasl_config::ConfigError;
use serde_json::{json, Value};

fn outcome(text: &str) -> Value {
    let run = || -> Result<Value, ConfigError> {
        let tree = parse_document(text)?;
        let lines = read_graph_lines(&tree)?;
        let expansion = expand(&lines)?;
        let ui = ui_settings(&tree)?;
        let runtime = runtime_settings(&tree)?;
        let nodes: Vec<&str> = expansion.nodes.iter().map(|n| n.path_id.as_str()).collect();
        Ok(json!({
            "nodes": nodes,
            "ui": [ui.enabled, ui.host, ui.port],
            "runtime": [runtime.max_consecutive_errors, runtime.debug_frames],
        }))
    };
    run().unwrap_or_else(|error| json!({"error": error.formatted()}))
}

#[test]
fn every_parity_case_matches_python() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/parity");
    let expected: serde_json::Map<String, Value> =
        serde_json::from_str(&std::fs::read_to_string(here.join("expected.json")).unwrap())
            .unwrap();
    let mut cases: Vec<_> = std::fs::read_dir(&here)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "conf"))
        .collect();
    cases.sort();
    assert_eq!(
        cases.len(),
        expected.len(),
        "run parity/generate.py: cases and expected.json differ"
    );
    let mut failures = Vec::new();
    for case in cases {
        let name = case.file_stem().unwrap().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&case).unwrap();
        let got = outcome(&text);
        if Some(&got) != expected.get(&name) {
            failures.push(format!(
                "{name}:\n  python: {}\n  rust:   {}",
                expected
                    .get(&name)
                    .map_or("(none)".into(), |v| v.to_string()),
                got
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} differ:\n{}",
        failures.len(),
        expected.len(),
        failures.join("\n")
    );
}
