//! The plan dump against Python's. Each graph of `v2/parity/plans/fixtures/graphs.json` is
//! built here on test nodes from the same specs Python builds it from (`tools/parity/plans.py`,
//! which writes the expected dumps beside it; `--check` fails when one is stale), and its
//! `plan_dump` must equal Python's. The shipped configs are compared once the config layer
//! builds plans (`v2/parity/plans/*.json`).

mod common;

use common::fixtures::{build, fixtures_dir, graphs, read_json};
use rasl_graph::{python_comparable, PLAN_DUMP_FORMAT};

#[test]
fn test_plan_dumps_match_python_for_every_fixture_graph() {
    let dir = fixtures_dir();
    let graphs = graphs();
    assert!(graphs.len() >= 8, "fixture graphs missing");
    let mut mismatched = Vec::new();
    for (name, graph) in &graphs {
        let expected = read_json(&dir.join(format!("{name}.json")));
        assert_eq!(expected["format"], PLAN_DUMP_FORMAT);
        let dump = build(graph).plan_dump(name);
        assert!(
            dump["describe"]["time"].is_object(),
            "{name}: no describe.time"
        );
        let got = python_comparable(&dump);
        if got != expected {
            mismatched.push(format!(
                "{name}:\n  rust   {}\n  python {}",
                serde_json::to_string(&got).unwrap(),
                serde_json::to_string(&expected).unwrap()
            ));
        }
    }
    assert!(mismatched.is_empty(), "{}", mismatched.join("\n"));
}
