//! Node types by name. A port of `graph/node/registry.py`.
//!
//! A node type registers with [`register_node!`] in the crate that defines it; the
//! registry collects every crate linked into the binary, so the server needs no list.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use super::config::{ConfigValue, NodeConfigError};
use super::Node;

/// A node's role (Python's config `kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    /// No inputs; makes frames.
    Source,
    /// Inputs and outputs.
    Transform,
    /// No outputs; consumes frames.
    Sink,
}

/// Builds a node from its settings.
pub type BuildFn = fn(&ConfigValue) -> Result<Box<dyn Node>, NodeConfigError>;
/// The JSON schema of a node type's settings, as the editor shows them.
pub type SchemaFn = fn() -> serde_json::Value;

/// A registered node type.
pub struct NodeType {
    /// The name configs use (`Twinkle`).
    pub name: &'static str,
    /// Other names configs may use.
    pub aliases: &'static [&'static str],
    /// The node's role.
    pub kind: NodeKind,
    /// Builds a node.
    pub build: BuildFn,
    /// Its settings' schema (Python's `Config.model_json_schema()`).
    pub schema: SchemaFn,
}

inventory::collect!(NodeType);

/// Register a node type: `register_node!(NodeType { name: "Twinkle", .. });`
#[macro_export]
macro_rules! register_node {
    ($node_type:expr) => {
        $crate::__inventory::submit! { $node_type }
    };
}

/// Every node type by name and alias.
///
/// # Panics
/// If two types claim one name (a programming error, caught the first time the registry is read).
pub fn node_registry() -> &'static BTreeMap<&'static str, &'static NodeType> {
    static REGISTRY: OnceLock<BTreeMap<&'static str, &'static NodeType>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut map: BTreeMap<&'static str, &'static NodeType> = BTreeMap::new();
        for ty in inventory::iter::<NodeType> {
            for name in std::iter::once(&ty.name).chain(ty.aliases.iter()) {
                if let Some(previous) = map.insert(name, ty) {
                    panic!(
                        "node type name {name:?} registered twice ({} and {})",
                        previous.name, ty.name
                    );
                }
            }
        }
        map
    })
}

/// The node type of a name or alias.
pub fn get_node_type(name: &str) -> Option<&'static NodeType> {
    node_registry().get(name).copied()
}

/// Every name and alias, sorted.
pub fn list_node_types() -> Vec<&'static str> {
    node_registry().keys().copied().collect()
}
