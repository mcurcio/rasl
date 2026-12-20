//! [`NodeBase`]: the settings every node has, held for the node (Python's
//! `BaseNode._apply_base_config`).

use std::sync::Arc;

use rasl_signal::{MetaValue, Metadata};

use std::any::Any;

use super::config::{parse_node_config, BaseNodeConfig, ConfigValue, NodeConfigError};
use super::registry::NodeType;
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
        self.apply_update(&BaseUpdate::new(config));
    }

    /// Take base settings prepared on the control side, allocating nothing: the metadata
    /// `Arc` is replaced only if the metadata changed, so a node that keeps it in a
    /// [`crate::FrameHeader`] keeps sharing it.
    pub fn apply_update(&mut self, update: &BaseUpdate) {
        if *self.metadata != *update.metadata {
            self.metadata = Arc::clone(&update.metadata);
        }
        self.max_consecutive_errors = update.max_consecutive_errors;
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

/// A node's base settings, built from a [`BaseNodeConfig`] on the control side so that
/// applying them on the show thread allocates nothing ([`NodeBase::apply_update`]).
#[derive(Debug, Clone, PartialEq)]
pub struct BaseUpdate {
    /// The metadata frames carry.
    pub metadata: Arc<Metadata>,
    /// The error limit, or `None` for the runtime's default.
    pub max_consecutive_errors: Option<u32>,
}

impl BaseUpdate {
    /// From the parsed base settings.
    pub fn new(config: &BaseNodeConfig) -> Self {
        Self {
            metadata: Arc::new(
                config
                    .metadata
                    .iter()
                    .map(|(k, v)| (Arc::from(k.as_str()), MetaValue::Str(Arc::from(v.as_str()))))
                    .collect(),
            ),
            max_consecutive_errors: config.max_consecutive_errors,
        }
    }
}

/// A node's changed settings, checked and ready to apply ([`prepare_update`]).
pub enum PreparedUpdate {
    /// Replace the node with this one, already built from the new settings: at commit the
    /// runtime stops the old node and starts this one. Built while preparing, on the control
    /// side, so settings the node type refuses fail the reload before anything changes.
    Restart(Box<dyn Node>),
    /// Apply in place with [`commit_update`].
    InPlace {
        /// The base settings, ready to apply.
        base: BaseUpdate,
        /// The node's own, as its type's reload check returned them.
        own: Box<dyn Any + Send>,
    },
}

impl std::fmt::Debug for PreparedUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Restart(node) => f.debug_tuple("Restart").field(&node.id()).finish(),
            Self::InPlace { base, .. } => f
                .debug_struct("InPlace")
                .field("base", base)
                .finish_non_exhaustive(),
        }
    }
}

/// Check a running node's changed settings on the control side, changing nothing and never
/// touching the node: the base settings, then the node type's reload check
/// ([`NodeType::update`]) on the settings the node runs with (`old`, of type `old_type`)
/// and the new ones (`new`, of `new_type`). A node whose id or type changes, or whose check
/// says so, restarts, and is built anew from `new` here, so every refusal comes before any
/// commit. The runtime prepares every node of a reload before it commits any; on the show
/// thread it then only commits ([`commit_update`]) or swaps nodes.
///
/// # Errors
/// [`NodeConfigError`] if the base settings, the check or the node type refuse them.
pub fn prepare_update(
    old_type: &NodeType,
    old: &ConfigValue,
    new_type: &NodeType,
    new: &ConfigValue,
) -> Result<PreparedUpdate, NodeConfigError> {
    let base: BaseNodeConfig = parse_node_config::<serde::de::IgnoredAny>(new)?.0;
    let old_id = parse_node_config::<serde::de::IgnoredAny>(old)
        .ok()
        .map(|(old_base, _)| old_base.id);
    let plan = if old_type.name == new_type.name && old_id.as_deref() == Some(&*base.id) {
        (new_type.update)(old, new)?
    } else {
        UpdatePlan::Restart
    };
    Ok(match plan {
        UpdatePlan::Restart => PreparedUpdate::Restart((new_type.build)(new)?),
        UpdatePlan::InPlace(own) => PreparedUpdate::InPlace {
            base: BaseUpdate::new(&base),
            own,
        },
    })
}

/// Check a prepared update against the running node's state ([`Node::check_update`]), on
/// the show thread, before any node of the reload commits: a restart needs no check.
///
/// # Errors
/// The node's refusal.
pub fn check_update(node: &dyn Node, prepared: &PreparedUpdate) -> Result<(), NodeConfigError> {
    match prepared {
        PreparedUpdate::InPlace { own, .. } => node.check_update(own.as_ref()),
        PreparedUpdate::Restart(_) => Ok(()),
    }
}

/// Apply settings [`prepare_update`] accepted in place: the node's own, then the base ones
/// (Python's `_apply_base_config` in `update_config`). Runs on the show thread between
/// ticks and allocates nothing; the values it replaces are dropped there, a free at a
/// reload's tick boundary (whether that is acceptable or the replaced values must go back
/// to the control side is the owner's call, pending: bead rasl-v22e). A node that keeps the metadata in a [`crate::FrameHeader`] refreshes it on its
/// next pull when [`NodeBase::metadata_arc`] changed (an `Arc::ptr_eq` check).
///
/// `seconds` is the reload's transition time ([`Node::apply_update_eased`]); 0 applies the
/// settings at once, as before transitions existed.
pub fn commit_update(
    node: &mut dyn Node,
    base: &BaseUpdate,
    own: Box<dyn Any + Send>,
    seconds: f64,
) {
    node.apply_update_eased(own, seconds);
    node.base_mut().apply_update(base);
}
