//! Python's `tests/nodes/test_literal_node.py`, by name. The config-parsing tests
//! (`TestLiteralNodeConfig`) run through the config layer (S8) and are listed there.

#![allow(clippy::approx_constant, clippy::type_complexity)]

use super::*;
use LiteralValue::{Bool, Float, Int, List, Str};

fn ints(values: &[i64]) -> LiteralValue {
    List(values.iter().map(|v| Int(*v)).collect())
}

#[test]
fn test_parse_nested_list() {
    let result = parse_literal("[[1, 0, 0], [0.5, 0, 0], [0.3, 0, 0]]").unwrap();
    assert_eq!(
        result,
        List(vec![
            ints(&[1, 0, 0]),
            List(vec![Float(0.5), Int(0), Int(0)]),
            List(vec![Float(0.3), Int(0), Int(0)]),
        ])
    );
}

#[test]
fn test_parse_flat_list() {
    assert_eq!(
        parse_literal("[1.0, 0.9, 0.8]").unwrap(),
        List(vec![Float(1.0), Float(0.9), Float(0.8)])
    );
}

#[test]
fn test_parse_string() {
    assert_eq!(parse_literal("\"hello\"").unwrap(), Str("hello".into()));
    assert_eq!(parse_literal("'world'").unwrap(), Str("world".into()));
}

#[test]
fn test_parse_number() {
    assert_eq!(parse_literal("42").unwrap(), Int(42));
    assert_eq!(parse_literal("3.14").unwrap(), Float(3.14));
    assert_eq!(parse_literal("-0.5").unwrap(), Float(-0.5));
    assert_eq!(parse_literal("1e3").unwrap(), Float(1000.0));
}

#[test]
fn test_parse_boolean() {
    assert_eq!(parse_literal("true").unwrap(), Bool(true));
    assert_eq!(parse_literal("True").unwrap(), Bool(true));
    assert_eq!(parse_literal("false").unwrap(), Bool(false));
    assert_eq!(parse_literal("off").unwrap(), Bool(false));
}

#[test]
fn test_parse_none() {
    for text in ["none", "null", "None"] {
        assert_eq!(parse_literal(text).unwrap(), LiteralValue::None);
    }
}

#[test]
fn test_parse_invalid() {
    let error = parse_literal("not a valid literal").unwrap_err();
    assert_eq!(error, "Cannot parse literal: 'not a valid literal'");
    assert!(parse_literal("[1, 2").is_err());
    assert!(parse_literal("[1 2]").is_err());
}

#[test]
fn test_parse_tuples_and_trailing_commas() {
    assert_eq!(parse_literal("(1, 2,)").unwrap(), ints(&[1, 2]));
    assert_eq!(parse_literal("[ [1] , ]").unwrap(), List(vec![ints(&[1])]));
}

#[test]
fn test_build_matrix_payload() {
    let payload = build_payload(
        "matrix",
        None,
        &parse_literal("[1.0, 0.9, 0.8, 0.7]").unwrap(),
    )
    .unwrap();
    let m = payload.as_matrix().unwrap();
    assert!(std::ptr::eq(m.payload_type(), &rasl_signal::MATRIX));
    assert_eq!(m.data().dim(), (4, 1));
    assert_eq!(m.flatten(), vec![1.0, 0.9, 0.8, 0.7]);
}

#[test]
fn test_build_unknown_kind() {
    let error = build_payload("unknown", None, &ints(&[1, 2, 3])).unwrap_err();
    assert!(error.starts_with("Unknown literal payload kind"), "{error}");
}

#[test]
fn test_build_payload_shapes() {
    let cases: [(&str, Option<&str>, &str, (usize, usize)); 3] = [
        ("color", Some("rgbw"), "[[1, 0, 0, 0.5]]", (1, 4)),
        (
            "color",
            Some("hsbk"),
            "[[0.1, 1, 1, 0.5], [0.2, 1, 1, 0.5]]",
            (2, 4),
        ),
        ("matrix", None, "0.5", (1, 1)),
    ];
    for (kind, subtype, value, shape) in cases {
        let payload = build_payload(kind, subtype, &parse_literal(value).unwrap()).unwrap();
        assert_eq!(
            payload.as_matrix().unwrap().data().dim(),
            shape,
            "{kind} {value}"
        );
    }
}

#[test]
fn test_build_ragged_matrix_is_refused() {
    assert!(build_payload("matrix", None, &parse_literal("[[1, 2], [3]]").unwrap()).is_err());
    assert!(build_payload("matrix", None, &parse_literal("['a']").unwrap()).is_err());
}

#[test]
fn test_from_positional() {
    let words = [
        "color:hsl".to_string(),
        "[[1,".to_string(),
        "0]]".to_string(),
    ];
    let written = words.clone();
    let settings = from_positional(&words, &written).unwrap();
    assert_eq!(settings["payload_kind"], "color");
    assert_eq!(settings["payload_subtype"], "hsl");
    assert_eq!(settings["literal_value"], "[[1, 0]]");

    let settings = from_positional(
        &["matrix".into(), "1".into()],
        &["matrix".into(), "1".into()],
    )
    .unwrap();
    assert_eq!(settings["payload_subtype"], ConfigValue::Null);

    let error = from_positional(&["color:hsl".into()], &["color:hsl".into()]).unwrap_err();
    assert!(error.contains("literal node requires"));
}

#[tokio::test]
async fn test_matrix_literal_node_writes_its_payload_every_pull() {
    use rasl_graph::testing::TestIo;
    let ty = rasl_graph::get_node_type("literal").unwrap();
    let mut node = (ty.build)(&serde_json::json!({
        "id": "gains", "payload_kind": "matrix", "literal_value": "[[1.0, 0.9, 0.8, 0.7]]",
        "metadata": {"room": "den"},
    }))
    .unwrap();
    let out = node.outputs().get("out").unwrap();
    assert_eq!(out.count, CountSpec::Fixed(1));
    assert_eq!(out.components, Some(4));
    let mut io = TestIo::for_node(node.as_ref());
    for tick in 0..2 {
        let t = TickContext {
            tick,
            t: 0.0,
            dt: 0.0,
            wall_time: 5.0,
        };
        node.pull(&t, &mut io).unwrap();
    }
    assert_eq!(io.written("out").len(), 2);
    let frame = io.last("out").unwrap();
    assert_eq!(frame.topic(), "literal.gains");
    assert_eq!(frame.timestamp(), 5.0);
    assert_eq!(frame.metadata().len(), 1);
    assert_eq!(
        frame.payload().as_matrix().unwrap().flatten(),
        vec![1.0, 0.9, 0.8, 0.7]
    );
}

#[test]
fn test_bad_literal_names_the_node() {
    let ty = rasl_graph::get_node_type("Literal").unwrap();
    let error = (ty.build)(&serde_json::json!({
        "id": "x", "payload_kind": "matrix", "literal_value": "[1,"
    }))
    .err()
    .unwrap();
    assert!(
        error
            .message
            .starts_with("Invalid literal in node 'x': Cannot parse literal"),
        "{}",
        error.message
    );
    let error = (ty.build)(&serde_json::json!({
        "id": "x", "payload_kind": "vector", "literal_value": "1"
    }))
    .err()
    .unwrap();
    assert_eq!(
        error.message,
        "Cannot create vector payload in node 'x': Unknown literal payload kind: 'vector'"
    );
}
