//! What the app knows of the config while it runs, for the web server: the graph now
//! running and how the last reload went (Python's `ConfigSession.plan` and
//! `ConfigSession.last_reload`).
//!
//! [`crate::cli`] makes one [`Session`] from the config it starts; the watcher
//! ([`crate::reload::watch`]) replaces [`Session::running`] when the runtime has swapped in a
//! reloaded plan, and records each reload's outcome. The web server only reads it, and can
//! wait for the next outcome ([`Session::reloads`]).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use rasl_graph::ExecutionPlan;
use rasl_runtime::Rates;
use tokio::sync::watch;

/// One node as the graph lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphNode {
    /// Its id.
    pub id: String,
    /// The name of the type that implements it (Python's `type(node).__name__`).
    pub type_name: String,
    /// Its input ports' names.
    pub inputs: Vec<String>,
    /// Its output ports' names.
    pub outputs: Vec<String>,
}

/// One connection, from an output port to an input port (slices and repeats left out).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphEdge {
    /// The node that emits frames.
    pub source: String,
    /// Its output port.
    pub source_port: String,
    /// The node that receives them.
    pub target: String,
    /// Its input port.
    pub target_port: String,
}

/// A plan's structure, as `--describe` prints it (Python's `ExecutionPlan.describe()`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphView {
    /// Every node, in execution order.
    pub nodes: Vec<GraphNode>,
    /// Every edge, by source in node order (each node's outgoing edges together).
    pub edges: Vec<GraphEdge>,
    /// Node ids in execution order: sources first, sinks last.
    pub topological_order: Vec<String>,
}

impl GraphView {
    /// The structure of `plan`.
    pub fn of(plan: &ExecutionPlan) -> Self {
        let nodes = plan
            .topological_order
            .iter()
            .filter_map(|id| plan.shape(id).map(|shape| (id, shape)))
            .map(|(id, shape)| GraphNode {
                id: id.to_string(),
                type_name: shape.class_name.to_owned(),
                inputs: shape.inputs.names().map(str::to_owned).collect(),
                outputs: shape.outputs.names().map(str::to_owned).collect(),
            })
            .collect();
        let edges = plan
            .edges()
            .map(|e| GraphEdge {
                source: e.source.to_string(),
                source_port: e.source_port.to_string(),
                target: e.target.to_string(),
                target_port: e.target_port.to_string(),
            })
            .collect();
        Self {
            nodes,
            edges,
            topological_order: plan
                .topological_order
                .iter()
                .map(ToString::to_string)
                .collect(),
        }
    }

    /// The node with this id, if the graph has one.
    pub fn node(&self, id: &str) -> Option<&GraphNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// The edges that leave node `id`, in order.
    pub fn edges_from<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a GraphEdge> + 'a {
        self.edges.iter().filter(move |e| e.source == id)
    }
}

/// The graph the runtime is running.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Running {
    /// Its structure.
    pub graph: GraphView,
    /// Its rate drivers and their rates in Hz (Python's `Runtime.rate_drivers`).
    pub rates: Rates,
}

/// How the last attempt to reload the config ended (Python's `ReloadOutcome`).
#[derive(Debug, Clone, PartialEq)]
pub struct ReloadOutcome {
    /// Whether it succeeded: the new graph runs, or nothing in the graph changed.
    pub ok: bool,
    /// When it ended, in Unix seconds.
    pub at: f64,
    /// Why it failed; `None` unless it did.
    pub error: Option<String>,
}

impl ReloadOutcome {
    /// A reload that succeeded, now.
    pub fn succeeded() -> Self {
        Self {
            ok: true,
            at: unix_now(),
            error: None,
        }
    }

    /// A reload that failed for `error`, now.
    pub fn failed(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            at: unix_now(),
            error: Some(error.into()),
        }
    }
}

/// Seconds since the Unix epoch now.
pub fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// The config's state while it runs. Shared: clone the `Arc`.
#[derive(Debug)]
pub struct Session {
    running: Mutex<Arc<Running>>,
    watched: Option<PathBuf>,
    last_reload: watch::Sender<Option<ReloadOutcome>>,
}

impl Session {
    /// A session whose graph is `running`, with no reload attempted yet. `watched` is the
    /// config file the watcher reloads; `None` when the config is not watched (Python's
    /// server then has no session).
    pub fn new(running: Running, watched: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            running: Mutex::new(Arc::new(running)),
            watched,
            last_reload: watch::Sender::new(None),
        })
    }

    /// The config file the watcher reloads; `None` when the config is not watched.
    pub fn watched(&self) -> Option<&Path> {
        self.watched.as_deref()
    }

    /// The graph running now.
    pub fn running(&self) -> Arc<Running> {
        Arc::clone(&self.running.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// How the last reload ended; `None` before one is attempted (and always when the config
    /// is not watched).
    pub fn last_reload(&self) -> Option<ReloadOutcome> {
        self.last_reload.borrow().clone()
    }

    /// How the last reload ended now, and each time a reload ends from now on: the
    /// receiver sees a change at every [`Session::set_last_reload`].
    pub fn reloads(&self) -> watch::Receiver<Option<ReloadOutcome>> {
        self.last_reload.subscribe()
    }

    /// The runtime now runs `running`.
    pub fn set_running(&self, running: Running) {
        *self.running.lock().unwrap_or_else(PoisonError::into_inner) = Arc::new(running);
    }

    /// Record how a reload ended.
    pub fn set_last_reload(&self, outcome: ReloadOutcome) {
        self.last_reload.send_replace(Some(outcome));
    }
}
