//! The plan dump against Python's. Each graph of `v2/parity/plans/fixtures/graphs.json` is
//! built here on test nodes from the same specs Python builds it from (`tools/parity/plans.py`,
//! which writes the expected dumps beside it; `--check` fails when one is stale), and its
//! `plan_dump` must equal Python's. The shipped configs are compared once the config layer
//! builds plans (`v2/parity/plans/*.json`).

mod common;

use std::path::PathBuf;

use common::{Mock, COLOR, HSBK, HSL, RGB};
use rasl_graph::{
    CountSpec, GraphBuilder, GraphInputNode, InputPortSpec, OutputPortSpec, Slice, PLAN_DUMP_FORMAT,
};
use rasl_signal::{PayloadType, MATRIX};
use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../parity/plans/fixtures")
}

fn read_json(path: &PathBuf) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap()
}

fn payload_type(name: &str) -> &'static PayloadType {
    match name {
        "MatrixPayload" => &MATRIX,
        "ColorPayload" => &COLOR,
        "RgbColorPayload" => &RGB,
        "HslColorPayload" => &HSL,
        "HsbkColorPayload" => &HSBK,
        other => panic!("fixture names a payload class the test does not know: {other}"),
    }
}

fn leak(s: &str) -> &'static str {
    Box::leak(s.to_string().into_boxed_str())
}

fn count(spec: &Value) -> CountSpec {
    match &spec["count"] {
        Value::Null => CountSpec::Any,
        Value::Number(n) => CountSpec::Fixed(n.as_u64().unwrap() as usize),
        Value::Array(range) => CountSpec::range(
            range[0].as_u64().unwrap() as usize,
            range.get(1).and_then(Value::as_u64).map(|m| m as usize),
        )
        .unwrap(),
        other => panic!("bad count {other}"),
    }
}

fn input_spec(spec: &Value) -> InputPortSpec {
    let mut out =
        InputPortSpec::new(payload_type(spec["type"].as_str().unwrap())).count(count(spec));
    if spec["feedback"].as_bool() == Some(true) {
        out = out.feedback();
    }
    if let Some(n) = spec["components"].as_u64() {
        out = out.components(n as usize);
    }
    if let Some(model) = spec["device_model"].as_str() {
        out.device_model = Some(payload_type(model));
    }
    out
}

fn output_spec(spec: &Value) -> OutputPortSpec {
    let mut out =
        OutputPortSpec::new(payload_type(spec["type"].as_str().unwrap())).count(count(spec));
    if let Some(names) = spec["same_as"].as_array() {
        let names: Vec<&'static str> = names.iter().map(|n| leak(n.as_str().unwrap())).collect();
        out = out.same_as(&names);
    }
    if spec["pushed"].as_bool() == Some(true) {
        out = out.pushed();
    }
    out
}

fn ports<S>(specs: &Value, make: fn(&Value) -> S) -> Vec<(&'static str, S)> {
    specs
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(name, spec)| (leak(name), make(spec)))
                .collect()
        })
        .unwrap_or_default()
}

fn slice(value: &Value) -> Option<Slice> {
    value.as_array().map(|s| Slice {
        start: s[0].as_u64().unwrap() as usize,
        end: s[1].as_u64().map(|e| e as usize),
    })
}

fn build(graph: &Value) -> rasl_graph::ExecutionPlan {
    let mut b = GraphBuilder::new();
    for node in graph["nodes"].as_array().unwrap() {
        let id = node["id"].as_str().unwrap();
        if node["class"].as_str() == Some("GraphInputNode") {
            b.add_node(Box::new(GraphInputNode::new(id))).unwrap();
        } else {
            let mock = Mock::new(
                id,
                ports(&node["inputs"], input_spec),
                ports(&node["outputs"], output_spec),
            );
            b.add_node(mock.boxed()).unwrap();
        }
    }
    for edge in graph["edges"].as_array().unwrap() {
        let e = edge.as_array().unwrap();
        let s = |i: usize| e[i].as_str().unwrap();
        b.connect(
            s(0),
            s(1),
            s(2),
            s(3),
            slice(&e[4]),
            slice(&e[5]),
            e[6].as_u64().unwrap() as usize,
            e[7].as_u64().map(|u| u as usize),
        )
        .unwrap_or_else(|err| panic!("connect {edge}: {err}"));
    }
    b.build(graph["allow_cycles"].as_bool().unwrap_or(false))
        .unwrap()
}

#[test]
fn test_plan_dumps_match_python_for_every_fixture_graph() {
    let dir = fixtures_dir();
    let fixtures = read_json(&dir.join("graphs.json"));
    let graphs = fixtures["graphs"].as_object().unwrap();
    assert!(graphs.len() >= 7, "fixture graphs missing");
    let mut mismatched = Vec::new();
    for (name, graph) in graphs {
        let expected = read_json(&dir.join(format!("{name}.json")));
        assert_eq!(expected["format"], PLAN_DUMP_FORMAT);
        let got = build(graph).plan_dump(name);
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
