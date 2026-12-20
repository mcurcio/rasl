//! `TestRegistryErrors::test_two_classes_cannot_share_a_name` of
//! `tests/graph/test_registry.py`. In its own test binary: two types claiming one name make
//! the node registry panic the first time it is read (Python raises at the second
//! registration), which would fail every other test that reads it.

use rasl_graph::{
    node_registry, register_node, ConfigValue, Node, NodeConfigError, NodeKind, NodeType,
};

fn build(_: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    Err(NodeConfigError::node("not built in this test"))
}

fn schema() -> serde_json::Value {
    serde_json::json!({})
}

fn other_build(_: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    Err(NodeConfigError::node("not built in this test"))
}

register_node!(NodeType::new("TestClash", NodeKind::Source, build, schema));
register_node!(
    NodeType::new("TestClashToo", NodeKind::Source, other_build, schema)
        .with_aliases(&["TestClash"])
);

#[test]
#[should_panic(expected = "node type name \"TestClash\" registered twice")]
fn test_two_classes_cannot_share_a_name() {
    let _ = node_registry();
}
