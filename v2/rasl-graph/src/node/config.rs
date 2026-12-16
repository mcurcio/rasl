//! Node settings as a config gives them. A port of `graph/node/config.py`.
//!
//! The config layer (S8) turns each `node` directive into a [`ConfigValue`]: a JSON-like
//! tree of the directive's settings, `id` included, values as knobly renders them. A node
//! type reads it into its own `serde` struct, which embeds [`BaseNodeConfig`] with
//! `#[serde(flatten)]` and names every field as the Python `Config` class does, so the
//! same `.conf` files load.

use std::collections::BTreeMap;

use serde::Deserialize;

/// A node's settings as the config gives them.
pub type ConfigValue = serde_json::Value;

/// A node's settings refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct NodeConfigError {
    /// The setting it is about (`fps`), or `None` for the node as a whole.
    pub field: Option<String>,
    /// What is wrong, as Python's validation says it where the parity tests compare it.
    pub message: String,
}

impl NodeConfigError {
    /// An error on a field.
    pub fn field(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: Some(field.into()),
            message: message.into(),
        }
    }

    /// An error on the whole node.
    pub fn node(message: impl Into<String>) -> Self {
        Self {
            field: None,
            message: message.into(),
        }
    }
}

/// Settings every node has (Python's `BaseNodeConfig`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
pub struct BaseNodeConfig {
    /// The node's id, unique in its graph.
    #[schemars(description = "Unique node identifier")]
    pub id: String,
    /// Key-value metadata attached to the frames the node makes.
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    /// Failed pulls in a row after which the node is disabled, or `None` for the default.
    #[serde(default)]
    pub max_consecutive_errors: Option<u32>,
}

/// Read a node type's config struct from a [`ConfigValue`], mapping serde's error to a
/// [`NodeConfigError`].
///
/// # Errors
/// [`NodeConfigError`] if the value does not fit `T`.
pub fn parse_config<T: serde::de::DeserializeOwned>(
    value: &ConfigValue,
) -> Result<T, NodeConfigError> {
    T::deserialize(value).map_err(|e| NodeConfigError::node(e.to_string()))
}
