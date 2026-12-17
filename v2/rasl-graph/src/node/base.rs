//! [`NodeBase`]: the settings every node has, held for the node (Python's
//! `BaseNode._apply_base_config`).

use std::sync::Arc;

use rasl_signal::{MetaValue, Metadata};

use std::any::Any;

use super::config::{parse_node_config, BaseNodeConfig, ConfigValue, NodeConfigError};
use super::{Node, UpdatePlan};

/// The settings every node has: its id, the metadata it puts on the frames it makes, and
/// its own error limit. Every node embeds one, built from its config's
/// [`BaseNodeConfig`], and returns it from [`Node::base`]; [`commit_update`] re-applies it on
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

/// A node's changed settings, checked and ready to apply ([`prepare_update`]).
pub enum PreparedUpdate {
    /// Rebuild and restart the node.
    Restart,
    /// Apply in place with [`commit_update`].
    InPlace {
        /// The base settings.
        base: BaseNodeConfig,
        /// The node's own, as its [`Node::prepare_update`] returned them.
        own: Box<dyn Any + Send>,
    },
}

impl std::fmt::Debug for PreparedUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Restart => f.write_str("Restart"),
            Self::InPlace { base, .. } => f
                .debug_struct("InPlace")
                .field("base", base)
                .finish_non_exhaustive(),
        }
    }
}

/// Check a running node's changed settings, changing nothing: the base settings, then the
/// node's ([`Node::prepare_update`]). The runtime prepares every node of a reload before it
/// commits any, and never calls the node's methods directly.
///
/// # Errors
/// [`NodeConfigError`] if the base settings or the node refuse them.
pub fn prepare_update(
    node: &dyn Node,
    config: &ConfigValue,
) -> Result<PreparedUpdate, NodeConfigError> {
    let base: BaseNodeConfig = parse_node_config::<serde::de::IgnoredAny>(config)?.0;
    if base.id != node.id() {
        return Ok(PreparedUpdate::Restart);
    }
    Ok(match node.prepare_update(config)? {
        UpdatePlan::Restart => PreparedUpdate::Restart,
        UpdatePlan::InPlace(own) => PreparedUpdate::InPlace { base, own },
    })
}

/// Apply settings [`prepare_update`] accepted in place: the node's own, then the base ones
/// (Python's `_apply_base_config` in `update_config`).
pub fn commit_update(node: &mut dyn Node, base: &BaseNodeConfig, own: Box<dyn Any + Send>) {
    node.apply_update(own);
    node.base_mut().apply(base);
}
