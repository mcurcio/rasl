//! [`NodeBase`]: the settings every node has, held for the node (Python's
//! `BaseNode._apply_base_config`).

use std::sync::Arc;

use rasl_signal::{MetaValue, Metadata};

use super::config::{parse_config, BaseNodeConfig, ConfigValue};
use super::{Node, UpdateOutcome};

/// The settings every node has: its id, the metadata it puts on the frames it makes, and
/// its own error limit. Every node embeds one, built from its config's
/// [`BaseNodeConfig`], and returns it from [`Node::base`]; [`update_node`] re-applies it on
/// a reload, so a node cannot drop these settings.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeBase {
    id: Arc<str>,
    metadata: Arc<Metadata>,
    max_consecutive_errors: Option<u32>,
}

impl NodeBase {
    /// The base settings of `config`.
    pub fn new(config: &BaseNodeConfig) -> Self {
        let mut base = Self {
            id: Arc::from(config.id.as_str()),
            metadata: Arc::default(),
            max_consecutive_errors: None,
        };
        base.apply(config);
        base
    }

    /// Take new metadata and error limit (the id never changes in place).
    pub fn apply(&mut self, config: &BaseNodeConfig) {
        self.metadata = Arc::new(
            config
                .metadata
                .iter()
                .map(|(k, v)| (Arc::from(k.as_str()), MetaValue::Str(Arc::from(v.as_str()))))
                .collect(),
        );
        self.max_consecutive_errors = config.max_consecutive_errors;
    }

    /// The node's id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The metadata the node puts on the frames it makes.
    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    /// The metadata, shared, for [`rasl_signal::Frame::with_all`].
    pub fn metadata_arc(&self) -> &Arc<Metadata> {
        &self.metadata
    }

    /// The node's own error limit, or `None` for the runtime's default.
    pub fn max_consecutive_errors(&self) -> Option<u32> {
        self.max_consecutive_errors
    }
}

/// Give a running node changed settings: the runtime calls this, never
/// [`Node::update_config`] directly. It checks the base settings, asks the node, and when the
/// node took the rest, applies the base settings too (Python's `_apply_base_config` in
/// `update_config`).
pub fn update_node(node: &mut dyn Node, config: &ConfigValue) -> UpdateOutcome {
    let base: BaseNodeConfig = match parse_config(config) {
        Ok(base) => base,
        Err(error) => return UpdateOutcome::Invalid(error),
    };
    let outcome = node.update_config(config);
    if matches!(outcome, UpdateOutcome::Applied) {
        node.base_mut().apply(&base);
    }
    outcome
}
