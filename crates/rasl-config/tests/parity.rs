//! Config outcomes: each `parity/*.conf` runs through the config stages short of building nodes
//! (load, graph lines, expansion, `ui` and `runtime` settings), and the outcome must equal the
//! one in `parity/expected.json`: the plan ids, or the error exactly as it prints. The entries
//! were recorded from the retired Python runtime; a new case adds its entry by hand.
//!
//! A case may hold several files: a line `#--- <path>` starts the next one (the text before the
//! first is the root, `config`). A case named `<name>.xfail.conf` is a known difference, filed
//! where it is fixed: it must differ from Python until then, so the fix shows here.

mod common;

use std::path::Path;

use rasl_config::expand::expand;
use rasl_config::load::load_texts;
use rasl_config::settings::{runtime_settings, ui_settings};
use rasl_config::structure::read_graph_lines;
use rasl_config::ConfigError;
use rasl_config::LoadError;
use serde_json::{json, Value};

/// A case's files: the root `config`, then each `#--- <path>` section.
fn files_of(text: &str) -> Vec<(String, String)> {
    let mut files = Vec::new();
    let (mut path, mut lines) = ("config".to_string(), String::new());
    for line in text.split_inclusive('\n') {
        if let Some(next) = line.strip_prefix("#--- ") {
            files.push((path, std::mem::take(&mut lines)));
            path = next.trim().to_string();
        } else {
            lines.push_str(line);
        }
    }
    files.push((path, lines));
    files
}

fn outcome(text: &str) -> Value {
    let files = files_of(text);
    let borrowed: Vec<(&str, &str)> = files
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    let run = || -> Result<Value, ConfigError> {
        let tree = match load_texts(&borrowed, "config") {
            Ok(tree) => tree,
            Err(LoadError::Config(error)) => return Err(error),
            Err(other) => panic!("{other}"),
        };
        let lines = read_graph_lines(&tree)?;
        let expansion = expand(&lines)?;
        let ui = ui_settings(&tree)?;
        let runtime = runtime_settings(&tree)?;
        let nodes: Vec<&str> = expansion.nodes.iter().map(|n| n.path_id.as_str()).collect();
        Ok(json!({
            "nodes": nodes,
            "ui": [ui.enabled, ui.host, ui.port],
            "runtime": [runtime.max_consecutive_errors, runtime.debug_frames, runtime.transition.to_string()],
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
        "every case needs its entry in parity/expected.json, and every entry its case"
    );
    let mut failures = Vec::new();
    for case in cases {
        let name = case.file_stem().unwrap().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&case).unwrap();
        let got = outcome(&text);
        if name.ends_with(".xfail") {
            if Some(&got) == expected.get(&name) {
                failures.push(format!(
                    "{name}: now matches Python; drop .xfail from its name"
                ));
            }
            continue;
        }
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
