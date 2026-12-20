//! Ports of `tests/graph/test_node.py` (`TestBaseNodeConfig`) and `tests/graph/test_registry.py`
//! (`TestNodeDecorator`, `TestNodeRegistry`) that apply to the Rust contract. Python's checks on
//! the class shape (a missing `Config`, a frozen config) are the compiler's in Rust; unknown
//! settings are refused by the config layer from the type's schema.

mod common;

use rasl_graph::{
    get_node_type, list_node_types, node_registry, BaseNodeConfig, ConfigValue, Node,
    NodeConfigError, NodeKind, NodeType,
};
use serde_json::json;

fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    let base: BaseNodeConfig = rasl_graph::node::config::parse_config(value)?;
    Ok(common::Mock::ported(&base.id, None, None).boxed())
}

fn schema() -> serde_json::Value {
    json!({"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]})
}

rasl_graph::register_node!(NodeType::new(
    "TestRegNode",
    NodeKind::Transform,
    build,
    schema
));
rasl_graph::register_node!(
    NodeType::new("TestRegNodeFull", NodeKind::Source, build, schema)
        .with_aliases(&["TestRegAlias", "TRN"])
);

mod base_node_config {
    use super::*;

    #[test]
    fn test_base_node_config_requires_id() {
        let err = rasl_graph::node::config::parse_config::<BaseNodeConfig>(&json!({})).unwrap_err();
        assert!(err.message.contains("id"), "{}", err.message);
        assert_eq!(err.field, None);
    }

    #[test]
    fn test_base_node_config_with_id() {
        let config: BaseNodeConfig =
            rasl_graph::node::config::parse_config(&json!({"id": "test-node"})).unwrap();
        assert_eq!(config.id, "test-node");
        assert!(config.metadata.is_empty());
        assert_eq!(config.max_consecutive_errors, None);
    }

    #[test]
    fn test_base_node_config_with_metadata() {
        let config: BaseNodeConfig = rasl_graph::node::config::parse_config(
            &json!({"id": "test", "metadata": {"key": "value"}}),
        )
        .unwrap();
        assert_eq!(
            config.metadata.get("key").map(String::as_str),
            Some("value")
        );
    }
}

mod base_node_config_extra {
    use super::*;
    use rasl_graph::node::config::parse_node_config;

    #[derive(Debug, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct NoSettings {}

    #[test]
    fn test_base_node_config_rejects_extra_fields() {
        let err = parse_node_config::<NoSettings>(&json!({"id": "test", "unknown_field": "value"}))
            .unwrap_err();
        assert_eq!(err.field.as_deref(), Some("unknown_field"));
        let (base, _) = parse_node_config::<NoSettings>(&json!({"id": "test"})).unwrap();
        assert_eq!(base.id, "test");
    }
}

mod registry {
    use super::*;

    #[test]
    fn test_node_registers_class() {
        let ty = get_node_type("TestRegNode").expect("registered");
        assert_eq!(ty.name, "TestRegNode");
        assert_eq!(ty.kind, NodeKind::Transform);
        let node = (ty.build)(&json!({"id": "n"})).unwrap();
        assert_eq!(node.id(), "n");
    }

    #[test]
    fn test_node_registers_aliases() {
        let full = get_node_type("TestRegNodeFull").expect("registered");
        for alias in ["TestRegAlias", "TRN"] {
            let ty = get_node_type(alias).expect("alias registered");
            assert!(std::ptr::eq(ty, full), "{alias} names the same type");
        }
    }

    #[test]
    fn test_get_node_class_returns_none_for_unknown() {
        assert!(get_node_type("NonExistentNodeType").is_none());
    }

    #[test]
    fn test_list_node_types() {
        let names = list_node_types();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
        for name in ["TestRegNode", "TestRegNodeFull", "TestRegAlias", "TRN"] {
            assert!(names.contains(&name), "{name} listed");
        }
        assert_eq!(names.len(), node_registry().len());
    }

    #[test]
    fn test_build_error_is_reported() {
        let ty = get_node_type("TestRegNode").unwrap();
        let err = (ty.build)(&json!({"metadata": {}})).err().expect("refused");
        assert!(err.message.contains("id"), "{}", err.message);
    }
}

mod registry_map {
    use super::*;

    #[test]
    fn test_get_node_registry() {
        let registry = node_registry();
        assert!(std::ptr::eq(registry["TRN"], registry["TestRegNodeFull"]));
        assert_eq!(registry["TestRegNode"].name, "TestRegNode");
    }
}

mod graph_input {
    use super::*;

    /// Python's `test_graph_input.py`: the builder adds a graph's input nodes itself.
    #[test]
    fn test_it_is_not_registered_so_no_config_can_name_it() {
        assert!(get_node_type("GraphInputNode").is_none());
        assert!(!list_node_types().contains(&"GraphInputNode"));
    }
}
