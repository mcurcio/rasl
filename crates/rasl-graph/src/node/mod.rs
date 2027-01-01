//! The [`Node`] trait and what a node is given. A port of `graph/node/`.

pub mod base;
pub mod config;
pub mod context;
pub mod count;
pub mod error;
pub mod io;
pub mod registry;
pub mod tick;
pub mod time;
pub mod wiring;

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;

use rasl_signal::Metadata;

use crate::edge::Edge;
use crate::ports::group::PortSpecs;
use crate::ports::spec::{InputPortSpec, OutputPortSpec};

pub use self::base::NodeBase;
use self::context::NodeContext;
use self::error::NodeError;
use self::io::PortIo;
use self::tick::TickContext;
use self::time::TimeModel;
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

/// What a node will do with changed settings, decided before anything changes, on the
/// control side ([`NodeType::with_update`](crate::NodeType::with_update)).
pub enum UpdatePlan {
    /// The node cannot take them in place: the runtime rebuilds and restarts it (also
    /// Python's `restart_on_change`).
    Restart,
    /// The node takes them in place: [`Node::apply_update`] gets this value, which only the
    /// node reads (its parsed settings, typically), built on the control side so the show
    /// thread only moves it in.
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

    /// The same, for [`base::commit_update`] to re-apply on a reload.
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

    /// Whether this node listens: it observes what other nodes publish and has no say in
    /// what runs (a recorder). `false` by default; the same for the node's whole life, since
    /// the plan reads it once, when it is built.
    ///
    /// The runtime pulls a listener once in every tick, whichever sinks are due, after every
    /// other node of the tick has run. It fills the inputs with the newest frame each source
    /// has published and runs no source for it, so connecting a listener changes nothing
    /// about when a node runs or what it computes. An input whose source nothing else runs
    /// stays empty (the runtime names it in a warning).
    /// [`PortIo::updated`] says which inputs are new in this tick. Copy what must last past the
    /// pull: a frame kept longer makes its producer allocate another buffer.
    ///
    /// A listener has no outputs and no [`Node::pull_rate`]; the runtime refuses one that
    /// has. It needs something else to drive the ticks.
    fn listens(&self) -> bool {
        false
    }

    /// Set up: open connections, acquire resources, start background tasks.
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        let _ = ctx;
        Ok(())
    }

    /// Compute: read inputs from `io` and write outputs to it.
    ///
    /// Runs on the show thread, which is real-time: in the steady state a pull does not
    /// block, lock, make a system call (no I/O, no sleeping) or allocate or free. Fill
    /// outputs through [`PortIo::acquire`] and [`PortIo::commit`] with a [`io::FrameHeader`]
    /// built once, keep working memory in the node (sized in `start` or on a shape change),
    /// and hand anything for the network to an I/O task through a [`crate::mailbox`] made
    /// in `start`. A pull may allocate when a shape changes; [`PortIo::write`] allocates a
    /// frame per pull. Check a node with [`crate::testing::alloc`].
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

    /// Check settings the node type's update check accepted in place against what only the
    /// running node knows (Python checks some reloads against node state: a SlotPicker's
    /// width against the hue table it has seen). The runtime calls it, through
    /// [`base::check_update`], for every node of a reload before it commits any, so a
    /// refusal still changes nothing. It runs on the show thread between ticks: compare and
    /// return, nothing more (no parsing, building, I/O or allocation unless refusing). The
    /// default accepts.
    ///
    /// # Errors
    /// [`NodeConfigError`] if the node refuses the settings.
    fn check_update(&self, update: &(dyn Any + Send)) -> Result<(), config::NodeConfigError> {
        let _ = update;
        Ok(())
    }

    /// Take the settings the node type's update check ([`crate::NodeType::with_update`]) accepted,
    /// keeping state. Cannot fail. Runs on the show thread between two ticks: only move the
    /// prepared values in (no parsing, building or I/O; those belong in the check, which
    /// runs on the control side). The runtime calls it through [`base::commit_update`],
    /// which then applies the base
    /// settings.
    fn apply_update(&mut self, update: Box<dyn Any + Send>) {
        let _ = update;
    }

    /// [`Node::apply_update`] with the reload's transition time, `seconds` (0 or more,
    /// finite): a node that eases a setting moves from what it shows now to the new value
    /// over that time, measured against [`TickContext::t`] from its next pull, instead of
    /// stepping (fade-on-set). The runtime calls this one, through [`base::commit_update`];
    /// the same show-thread rules as `apply_update` hold. At 0 s a node must do exactly what
    /// `apply_update` does, so implement `apply_update` as this at 0 s. The default ignores
    /// the time.
    fn apply_update_eased(&mut self, update: Box<dyn Any + Send>, seconds: f64) {
        let _ = seconds;
        self.apply_update(update);
    }

    /// Whether the node is still easing settings a plan update gave it in place
    /// ([`Node::apply_update_eased`] with `seconds > 0`): true from that call until the end
    /// of the first pull at a [`TickContext::t`] at or past the start of the ease plus
    /// `seconds` (the ease starts at the node's first read of the setting after the
    /// update), then false. False at once after an update at 0 s. Never true for any other
    /// reason: smoothing the node always does, a live input, a setting that acts only
    /// through time (a smoothing period) are not reload eases.
    ///
    /// The runtime asks it on the show thread, after a tick, only of nodes pulled in that
    /// tick and only while a plan update has not settled; it counts a `true` for at most
    /// `seconds` from the first tick it saw one, so a node that is true but not reading the
    /// setting delays the update's settling by at most its transition, never forever. Read
    /// a field, nothing more (no allocation, lock or system call). A panic counts as false.
    /// A node that eases and leaves this false makes the update settle early; the
    /// conformance check is [`crate::testing::assert_fades`]. The default, never fading, is
    /// right for every node whose `apply_update_eased` is the default.
    fn fading(&self) -> bool {
        false
    }

    /// How this node's payloads depend on time ([`TimeModel`]), given which of its ports the
    /// plan connects (`wiring`): Stateful by default, which promises nothing. Pure is
    /// relative to the node's own show clock (`tick.show.t`). A node that declares
    /// [`TimeModel::Pure`] proves it in its tests with [`crate::testing::assert_pure`]. The
    /// graph builder reads it once, at build, for the plan's
    /// [`seekability`](crate::ExecutionPlan::seekability); the show thread never calls it.
    fn time_model(&self, wiring: &crate::Wiring) -> TimeModel {
        let _ = wiring;
        TimeModel::Stateful
    }

    /// A jitter buffer for this node's pushed outputs, or `None` (the default): their
    /// stamped batches are then published at the next tick start, latest wins. Read once,
    /// when the runtime makes the node's push slots; a change needs a restart.
    fn push_jitter(&self) -> Option<crate::JitterSpec> {
        None
    }

    /// Whether a change in which ports the plan connects needs a restart. A listener
    /// ([`Node::listens`]) reading an output counts only while no other node reads any of this
    /// node's outputs. So a recorder connected to outputs in use never restarts their node, and
    /// one connected to a receiver whose outputs nobody read does, so that it starts
    /// receiving; also when that node is at work in another way, such as by sending.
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
