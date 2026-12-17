//! The [`Node`] trait and what a node is given. A port of `graph/node/`.

pub mod base;
pub mod config;
pub mod context;
pub mod error;
pub mod io;
pub mod registry;
pub mod tick;
pub mod wiring;

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;

use rasl_signal::Metadata;

use crate::edge::Edge;
use crate::ports::group::PortSpecs;
use crate::ports::spec::{InputPortSpec, OutputPortSpec};

pub use self::base::NodeBase;
use self::config::{ConfigValue, NodeConfigError};
use self::context::NodeContext;
use self::error::NodeError;
use self::io::PortIo;
use self::tick::TickContext;
use self::wiring::Wiring;

/// An input port's size, as [`Node::output_counts`] is given it (Python's `InputSize`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InputSize {
    /// Elements, or `None` when unknown or not connected.
    pub count: Option<usize>,
    /// Values per element, or `None` when unknown.
    pub components: Option<usize>,
}

/// An output's size from [`Node::output_counts`]: a count, and the components when known.
pub type OutputSize = InputSize;

/// [`Node::output_counts`] refusing its inputs' counts (Python's `InputCountError`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct InputCountError {
    /// The input port the problem is placed on.
    pub port: String,
    /// What is wrong.
    pub message: String,
}

/// One warning from a node type's plan check, logged on its node's line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanWarning {
    /// The node it is about.
    pub node_id: String,
    /// rasl's code, `rasl/<name>`.
    pub code: String,
    /// The problem.
    pub message: String,
}

/// What a node will do with changed settings, decided before anything changes
/// ([`Node::prepare_update`]).
pub enum UpdatePlan {
    /// The node cannot take them in place: the runtime rebuilds and restarts it (also
    /// Python's `restart_on_change`).
    Restart,
    /// The node takes them in place: [`Node::apply_update`] gets this value, which only the
    /// node reads (its parsed settings, typically).
    InPlace(Box<dyn Any + Send>),
}

impl fmt::Debug for UpdatePlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Restart => f.write_str("Restart"),
            Self::InPlace(_) => f.write_str("InPlace(..)"),
        }
    }
}

/// A processing node: reads input ports, computes, writes output ports.
///
/// The lifecycle is Python's: [`Node::start`] once before any pull, [`Node::pull`] each
/// time the scheduler needs the node's outputs, [`Node::stop`] at shutdown. Sources have no
/// inputs, sinks no outputs; a sink drives the scheduler through [`Node::pull_rate`].
///
/// One difference from Python: `pull` is synchronous. Compute never awaits, and device
/// sinks send without blocking; I/O that waits belongs in a background task
/// ([`NodeContext::start_background`]). `start` and `stop` stay async.
///
/// Every hook after `pull` has a default that does what Python's `BaseNode` does when a
/// node does not define it. A hook the graph builder or runtime needs later is added here
/// with a default, so existing nodes keep compiling.
#[async_trait::async_trait]
pub trait Node: Send + 'static {
    /// The settings every node has ([`NodeBase`], built from the config's
    /// [`config::BaseNodeConfig`]).
    fn base(&self) -> &NodeBase;

    /// The same, for [`base::update_node`] to re-apply on a reload.
    fn base_mut(&mut self) -> &mut NodeBase;

    /// The node's id, unique in its graph.
    fn id(&self) -> &str {
        self.base().id()
    }

    /// The node's input ports (empty for a source).
    fn inputs(&self) -> &PortSpecs<InputPortSpec>;

    /// The node's output ports (empty for a sink).
    fn outputs(&self) -> &PortSpecs<OutputPortSpec>;

    /// Metadata the node attaches to the frames it makes (the config's `metadata`).
    fn metadata(&self) -> &Metadata {
        self.base().metadata()
    }

    /// Failed pulls in a row after which the runtime disables the node, or `None` for the
    /// runtime's default (the config's `max_consecutive_errors`).
    fn max_consecutive_errors(&self) -> Option<u32> {
        self.base().max_consecutive_errors()
    }

    /// The rate, in hertz, at which this node drives the scheduler, given which of its
    /// ports the plan connects; `None` if it does not drive (Python's `@pull_rate`).
    fn pull_rate(&self, wiring: &Wiring) -> Option<f64> {
        let _ = wiring;
        None
    }

    /// Whether the node does work when pulled. `false` for a pure push source, all of whose
    /// outputs are pushed (Python's `has_own_pull`).
    fn has_pull(&self) -> bool {
        true
    }

    /// Set up: open connections, acquire resources, start background tasks.
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        let _ = ctx;
        Ok(())
    }

    /// Compute: read inputs from `io` and write outputs to it.
    ///
    /// Runs on the show thread, which is real-time: in the steady state a pull does not
    /// block, make a system call (no I/O, no sleeping, no lock that can wait) or allocate.
    /// Fill outputs through [`PortIo::acquire`] and [`PortIo::commit`], keep working memory
    /// in the node, and hand anything for the network to an I/O task through
    /// [`crate::mailbox`]. A pull may allocate when a shape changes.
    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let _ = (tick, io);
        Ok(())
    }

    /// Clean up: close connections, flush, release resources.
    async fn stop(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        let _ = ctx;
        Ok(())
    }

    /// Output sizes computed from input sizes, for outputs whose count the spec cannot say
    /// (Python's `output_counts`). Ports left out fall back to the spec's rules.
    fn output_counts(
        &self,
        inputs: &BTreeMap<String, InputSize>,
    ) -> Result<BTreeMap<String, OutputSize>, InputCountError> {
        let _ = inputs;
        Ok(BTreeMap::new())
    }

    /// Check this node's connection requirements once every edge is known (Python's
    /// `validate_connections`); the message becomes a config error on the node.
    fn validate_connections(&self, incoming: &[Edge]) -> Result<(), String> {
        let _ = incoming;
        Ok(())
    }

    /// Decide what to do with changed settings on a config reload, changing nothing: parse
    /// and check them, and say whether they can be taken in place. A reload prepares every
    /// node first and applies only if all are ready, so a refused reload leaves every node
    /// as it was (as Python's does). Return [`UpdatePlan::Restart`] when a setting the node
    /// cannot take in place changed, compared after parsing (Python's `restart_on_change`:
    /// `"1000ms"` and `"1s"` are equal). The default restarts.
    ///
    /// The runtime calls this through [`base::prepare_update`], which also checks the base
    /// settings; `config` holds every setting, and the node reads its own with
    /// [`config::parse_node_config`].
    ///
    /// # Errors
    /// [`NodeConfigError`] if the settings are refused.
    fn prepare_update(&self, config: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
        let _ = config;
        Ok(UpdatePlan::Restart)
    }

    /// Take the settings [`Node::prepare_update`] accepted, keeping state. Cannot fail; the
    /// runtime calls it through [`base::commit_update`], which then applies the base
    /// settings.
    fn apply_update(&mut self, update: Box<dyn Any + Send>) {
        let _ = update;
    }

    /// Whether a change in which ports the plan connects needs a restart.
    fn restart_on_wiring_change(&self) -> bool {
        false
    }

    /// The node type's name as `describe()` shows it (Python's class name): by default the
    /// Rust type's name without its path.
    fn type_name(&self) -> &'static str {
        let full = std::any::type_name::<Self>();
        let base = full.split('<').next().unwrap_or(full);
        base.rsplit("::").next().unwrap_or(base)
    }

    /// The node as `Any`, for tests and diagnostics that need its concrete type.
    fn as_any(&self) -> &dyn Any;
}
