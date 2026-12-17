//! Python's `tests/nodes/test_compose_node.py`, by name. `TestExtractBlockDictAccumulation`
//! tests the config layer's directive reading (S8); `TestComposeNodeIntegration` runs
//! through the graph builder (S4) and is ported there.

use rasl_graph::testing::TestIo;
use serde_json::json;

use super::*;
use crate::support::testing::{col, frame, tick};

fn config(value: serde_json::Value) -> Result<ComposeConfig, NodeConfigError> {
    ComposeConfig::parse(&value)
}

fn node(value: serde_json::Value) -> ComposeNode {
    ComposeNode::new(&config(value).unwrap()).unwrap()
}

fn edge(source: &str, target_port: &str) -> Edge {
    Edge::new(source, "out", "compose", target_port)
}

#[test]
fn test_config_with_ports_dict() {
    let c = config(
        json!({"id": "test", "ports": {"hue": true, "saturation": true, "lightness": true}}),
    )
    .unwrap();
    assert_eq!(c.ports, ["hue", "saturation", "lightness"]);
}

#[test]
fn test_config_with_ports_list() {
    let c = config(json!({"id": "test", "ports": ["hue", "saturation", "lightness"]})).unwrap();
    assert_eq!(c.ports, ["hue", "saturation", "lightness"]);
}

#[test]
fn test_config_fill_from_list_of_lists() {
    let c = config(json!({
        "id": "test", "ports": ["hue", "saturation", "lightness"],
        "fill": [["saturation", 1.0], ["lightness", 0.5]],
    }))
    .unwrap();
    assert_eq!(
        c.fill,
        BTreeMap::from([("lightness".into(), 0.5), ("saturation".into(), 1.0)])
    );
}

#[test]
fn test_config_fill_from_single_list() {
    let c =
        config(json!({"id": "test", "ports": ["hue", "saturation"], "fill": ["saturation", 1.0]}))
            .unwrap();
    assert_eq!(c.fill, BTreeMap::from([("saturation".into(), 1.0)]));
}

#[test]
fn test_config_fill_from_dict() {
    let c =
        config(json!({"id": "test", "ports": ["hue", "saturation"], "fill": {"saturation": 1}}))
            .unwrap();
    assert_eq!(c.fill, BTreeMap::from([("saturation".into(), 1.0)]));
}

#[test]
fn test_config_requires_at_least_one_port() {
    let error = config(json!({"id": "test", "ports": []})).unwrap_err();
    assert_eq!(error.field.as_deref(), Some("ports"));
}

#[test]
fn test_creates_input_ports_from_config() {
    let n = node(json!({"id": "test", "ports": ["hue", "saturation", "lightness"]}));
    assert_eq!(
        n.inputs().names().collect::<Vec<_>>(),
        ["hue", "saturation", "lightness"]
    );
}

#[test]
fn test_input_ports_are_variable_length() {
    let n = node(json!({"id": "test", "ports": ["a", "b"]}));
    for (_, spec) in n.inputs().iter() {
        assert!(spec.count.is_variable());
        assert_eq!(spec.count.fixed_count(), None);
    }
}

#[test]
fn test_has_single_output_port() {
    let n = node(json!({"id": "test", "ports": ["a"]}));
    assert_eq!(n.outputs().names().collect::<Vec<_>>(), ["out"]);
}

#[test]
fn test_validates_all_ports_connected_or_filled() {
    let n = node(json!({
        "id": "compose", "ports": ["hue", "saturation", "lightness"],
        "fill": {"saturation": 1.0, "lightness": 0.5},
    }));
    n.validate_connections(&[edge("sine", "hue")]).unwrap();
}

#[test]
fn test_fails_when_port_missing_connection_and_fill() {
    let n = node(json!({
        "id": "compose", "ports": ["hue", "saturation", "lightness"], "fill": {"lightness": 0.5},
    }));
    let error = n.validate_connections(&[edge("sine", "hue")]).unwrap_err();
    assert_eq!(
        error,
        "Port 'saturation' has no connection and no fill value"
    );
}

#[test]
fn test_accepts_all_filled_no_connections() {
    let n = node(
        json!({"id": "compose", "ports": ["a", "b", "c"], "fill": {"a": 0.1, "b": 0.2, "c": 0.3}}),
    );
    n.validate_connections(&[]).unwrap();
}

#[test]
fn test_accepts_all_connected_no_fills() {
    let n = node(json!({"id": "compose", "ports": ["a", "b"]}));
    n.validate_connections(&[edge("src1", "a"), edge("src2", "b")])
        .unwrap();
}

#[test]
fn test_interleaves_inputs_and_fills_in_port_order() {
    let mut n = node(json!({
        "id": "c", "ports": ["hue", "saturation", "lightness"],
        "fill": [["saturation", 1], ["lightness", 0.5]],
    }));
    let mut io = TestIo::for_node(&n);
    io.set("hue", frame(2.0, col(&[0.1, 0.2])));
    rasl_graph::testing::pull(&mut n, &tick(0, 0.0, 0.0), &mut io).unwrap();
    let out = io.last("out").unwrap();
    assert_eq!(out.timestamp(), 2.0);
    assert_eq!(out.topic(), "t");
    assert_eq!(out.payload().as_matrix().unwrap().data().dim(), (2, 3));
    assert_eq!(
        out.payload().as_matrix().unwrap().flatten(),
        vec![0.1, 1.0, 0.5, 0.2, 1.0, 0.5]
    );
}

#[test]
fn test_length_is_kept_and_inputs_cut_or_padded() {
    let mut n = node(json!({"id": "c", "ports": ["a", "b"]}));
    let mut io = TestIo::for_node(&n);
    io.set("a", frame(1.0, col(&[1.0, 2.0])));
    rasl_graph::testing::pull(&mut n, &tick(0, 0.0, 0.0), &mut io).unwrap();
    // Later frames: a longer `a` is cut to 2, a shorter `b` leaves 0 below it.
    io.set("a", frame(2.0, col(&[3.0, 4.0, 5.0])));
    io.set("b", frame(3.0, col(&[9.0])));
    rasl_graph::testing::pull(&mut n, &tick(1, 0.0, 0.0), &mut io).unwrap();
    let out = io.last("out").unwrap();
    assert_eq!(out.timestamp(), 3.0, "the last frame read is b's");
    assert_eq!(
        out.payload().as_matrix().unwrap().flatten(),
        vec![3.0, 9.0, 4.0, 0.0]
    );
}

#[test]
fn test_all_filled_uses_output_channels_and_own_frame() {
    let mut n = node(json!({
        "id": "c", "ports": ["a", "b"], "fill": {"a": 0.25, "b": 0.75}, "output_channels": 2,
    }));
    let mut io = TestIo::for_node(&n);
    let t = TickContext {
        tick: 0,
        t: 0.0,
        dt: 0.0,
        wall_time: 7.5,
    };
    rasl_graph::testing::pull(&mut n, &t, &mut io).unwrap();
    let out = io.last("out").unwrap();
    assert_eq!(out.topic(), "compose.c");
    assert_eq!(out.timestamp(), 7.5);
    assert_eq!(
        out.payload().as_matrix().unwrap().flatten(),
        vec![0.25, 0.75, 0.25, 0.75]
    );
}

#[test]
fn test_nothing_is_written_before_a_length_is_known() {
    let mut n = node(json!({"id": "c", "ports": ["a"]}));
    let mut io = TestIo::for_node(&n);
    rasl_graph::testing::pull(&mut n, &tick(0, 0.0, 0.0), &mut io).unwrap();
    assert!(io.written("out").is_empty());
}

#[test]
fn test_output_counts_agree_or_refuse() {
    let n = node(json!({"id": "c", "ports": ["a", "b"]}));
    let size = |count| InputSize {
        count: Some(count),
        components: Some(1),
    };
    let counts = n
        .output_counts(&BTreeMap::from([
            ("a".into(), size(4)),
            ("b".into(), size(4)),
        ]))
        .unwrap();
    assert_eq!(counts["out"].count, Some(4));
    let error = n
        .output_counts(&BTreeMap::from([
            ("a".into(), size(4)),
            ("b".into(), size(5)),
        ]))
        .unwrap_err();
    assert_eq!(error.port, "b");
    assert_eq!(
        error.message,
        "Compose inputs must have one element count: 'b' has 5, but 'a' has 4"
    );

    let n = node(json!({"id": "c", "ports": ["a"], "fill": {"a": 1}, "output_channels": 3}));
    let error = n
        .output_counts(&BTreeMap::from([("a".into(), size(4))]))
        .unwrap_err();
    assert_eq!(
        error.message,
        "Compose inputs must have one element count: 'a' has 4, but output_channels has 3"
    );
}

/// tests/graph/test_counts.py `TestNodeRules`: a filled port takes no count, so the out count
/// is the one wired input's; two wired inputs of different counts are refused on the later port.
#[test]
fn test_compose_inputs_share_one_count() {
    let size = |count| InputSize {
        count: Some(count),
        components: Some(1),
    };
    let n = node(json!({
        "id": "c", "ports": ["hue", "saturation"], "output_type": "array",
        "fill": {"saturation": 1},
    }));
    let counts = n
        .output_counts(&BTreeMap::from([("hue".into(), size(5))]))
        .unwrap();
    assert_eq!(counts["out"].count, Some(5));

    let n = node(json!({"id": "c", "ports": ["hue", "saturation"], "output_type": "array"}));
    let error = n
        .output_counts(&BTreeMap::from([
            ("hue".into(), size(5)),
            ("saturation".into(), size(3)),
        ]))
        .unwrap_err();
    assert_eq!(error.port, "saturation");
    assert!(error
        .message
        .contains("'saturation' has 3, but 'hue' has 5"));
}

#[test]
fn test_output_type_resolves_names() {
    assert!(std::ptr::eq(
        resolve_payload_type("array").unwrap(),
        &MATRIX
    ));
    assert!(std::ptr::eq(
        resolve_payload_type(" Matrix ").unwrap(),
        &MATRIX
    ));
    assert!(std::ptr::eq(
        resolve_payload_type("levels").unwrap(),
        &rasl_signal::LEVELS
    ));
    let error = resolve_payload_type("nope").unwrap_err();
    assert!(error.starts_with("ComposeNode output_type 'nope' is not a registered payload type."));
    let error = ComposeNode::new(
        &config(json!({"id": "c", "ports": ["a"], "output_type": "nope"})).unwrap(),
    )
    .err()
    .unwrap();
    assert_eq!(error.field.as_deref(), Some("output_type"));
}

#[test]
fn a_negative_output_channels_is_refused_when_the_config_loads() {
    // Python takes it and fails on every pull (numpy's "negative dimensions are not allowed")
    let error = config(json!({"id": "c", "ports": ["a"], "output_channels": -3}))
        .err()
        .unwrap();
    assert!(
        error.message.contains("greater than or equal to 0"),
        "{}",
        error.message
    );
    assert!(config(json!({"id": "c", "ports": ["a"], "output_channels": 0})).is_ok());
}

#[test]
fn fill_keys_must_be_strings_and_values_read_as_float_does() {
    // pydantic's dict[str, float] refuses a key that is not a string
    for key in [json!(1), json!(true)] {
        assert!(config(json!({"id": "c", "ports": ["a"], "fill": [[key, 0.5]]})).is_err());
    }
    let c = config(json!({"id": "c", "ports": ["a"], "fill": [["a", " 1_0 "]]})).unwrap();
    assert_eq!(c.fill["a"], 10.0);
}

#[test]
fn a_payload_the_output_type_refuses_surfaces_its_own_error() {
    // Python wraps only a TypeError; the type's ValueError (here a width hsl does not take)
    // surfaces as it is
    let mut n = node(json!({"id": "c", "ports": ["a", "b"], "output_type": "hsl"}));
    let mut io = TestIo::for_node(&n);
    io.set("a", frame(1.0, col(&[1.0])));
    io.set("b", frame(1.0, col(&[1.0])));
    let error = rasl_graph::testing::pull(&mut n, &tick(0, 0.0, 0.0), &mut io).unwrap_err();
    assert!(
        !error.to_string().contains("Failed to instantiate"),
        "{error}"
    );
}
