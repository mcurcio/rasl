//! The S5b nodes' settings schemas against Python's `export_node_schemas()`: each setting's
//! description, default and bounds, and the required settings, which the web UI reads.
//! The base settings (`kind`, `metadata`, `max_consecutive_errors`) are rasl-graph's.
//!
//! `python_schemas.json` is Python's output, cut to those keys. Regenerate it from the
//! repository root with:
//!
//! ```text
//! uv run python -c "import json; from rasl.graph.node.registry import export_node_schemas as e; \
//!   json.dump(e(), open('/tmp/py.json', 'w'))"
//! ```
//!
//! then keep, for each node named in the file, `required` and each property's
//! `description`, `default`, `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`
//! and `minItems`.

use serde_json::Value;

const KEYS: [&str; 7] = [
    "description",
    "default",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "minItems",
];

/// A number as f64, so 1 and 1.0 compare equal (pydantic writes ints, schemars floats).
fn norm(v: &Value) -> Value {
    match v.as_f64() {
        Some(f) if v.is_number() => serde_json::json!(f),
        _ => v.clone(),
    }
}

#[test]
fn every_s5b_nodes_settings_schema_says_what_pythons_says() {
    let golden: Value = serde_json::from_str(include_str!("python_schemas.json")).unwrap();
    for (node, want) in golden.as_object().unwrap() {
        let ty = rasl_graph::get_node_type(node).unwrap_or_else(|| panic!("{node} registered"));
        let got = (ty.schema)();
        let mut required: Vec<&str> = got["required"]
            .as_array()
            .map(|r| r.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        required.sort_unstable();
        let want_required: Vec<&str> = want["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(required, want_required, "{node} required");
        for (name, want_prop) in want["properties"].as_object().unwrap() {
            let prop = &got["properties"][name];
            assert!(prop.is_object(), "{node}.{name} missing");
            for key in KEYS {
                // A default Python leaves out (None) may be written by schemars; any other
                // key must agree both ways
                if key == "default" && want_prop.get(key).is_none() {
                    continue;
                }
                assert_eq!(
                    prop.get(key).map(norm),
                    want_prop.get(key).map(norm),
                    "{node}.{name}.{key}"
                );
            }
        }
    }
}
