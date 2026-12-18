//! A config file as a runtime ready to run: load and build it (`rasl-config`) and turn the
//! plan into the runtime's (`rasl-runtime`), with every node type linked (`rasl-nodes`,
//! `rasl-devices`).
//!
//! Python's `ConfigSession(path)` followed by `Runtime(plan, ...)` in `rasl.app.cli`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rasl_config::settings::{runtime_settings, ui_settings, RuntimeSettings, UiSettings};
use rasl_config::LoadError;

use crate::session::{GraphView, Running};
use rasl_graph::Node;
use rasl_runtime::{
    find_rate_drivers, find_undriven, Clock, NamedNode, NodeSet, RateError, Rates, RunPlan,
    Runtime, RuntimeError, RuntimeOptions, ShowMode,
};

// The node crates register their types through `inventory`, which only links a crate that is
// named; without these the registry is empty.
use rasl_devices as _;
use rasl_nodes as _;

/// A loaded config: its plan as the runtime runs it, the node objects, and its settings.
pub struct Engine {
    /// The config file.
    pub path: PathBuf,
    /// The plan.
    pub plan: RunPlan,
    /// The node objects, in the order the config adds them.
    pub nodes: Vec<NamedNode>,
    /// The `ui` block.
    pub ui: UiSettings,
    /// The `runtime` block.
    pub runtime: RuntimeSettings,
    /// The graph as `--describe` prints it (Python's `ExecutionPlan.describe()`).
    pub description: serde_json::Value,
    /// The same graph's nodes, edges and order, as the web server reports them.
    pub graph: GraphView,
    /// Every file the config was read from, in load order (a shipped file's `rasl:` name
    /// too, which no file on disk has).
    pub documents: Vec<PathBuf>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("path", &self.path)
            .field("plan", &self.plan)
            .field("ui", &self.ui)
            .field("runtime", &self.runtime)
            .finish_non_exhaustive()
    }
}

impl Engine {
    /// Load `path`: read it through knobly, build its graph, read its settings.
    ///
    /// # Errors
    /// [`LoadError`] if the file does not exist, does not load, or is invalid.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, LoadError> {
        let path = path.as_ref();
        let tree = rasl_config::load_document(path)?;
        let ui = ui_settings(&tree)?;
        let runtime = runtime_settings(&tree)?;
        let plan = rasl_config::build_plan(&tree)?;
        let documents = tree
            .documents()
            .iter()
            .map(|d| PathBuf::from(&d.path))
            .collect();
        let description = plan.describe();
        let graph = GraphView::of(&plan);
        let (plan, nodes) = RunPlan::from_execution_plan(plan);
        Ok(Self {
            path: path.to_path_buf(),
            plan,
            nodes,
            ui,
            runtime,
            description,
            graph,
            documents,
        })
    }

    /// The nodes in the order they run, sources first.
    pub fn order(&self) -> Vec<String> {
        self.plan
            .topological_order
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    /// The nodes nothing pulls, in plan order (Python's `find_undriven(plan)`), worked out
    /// without building a runtime.
    ///
    /// # Errors
    /// If a node declares a rate that is not a positive, finite number.
    pub fn undriven(&self) -> Result<Vec<String>, RateError> {
        let nodes = Nodes(&self.nodes);
        let drivers = find_rate_drivers(&self.plan, &nodes)?;
        Ok(find_undriven(&self.plan, &nodes, &drivers))
    }

    /// The nodes that drive ticks and each one's rate in Hz, in plan order, as the runtime
    /// works them out (Python's `Runtime.rate_drivers`), without building a runtime. Call it
    /// before the node objects are taken.
    ///
    /// # Errors
    /// If a node declares a rate that is not a positive, finite number.
    pub fn rate_drivers(&self) -> Result<Rates, RateError> {
        find_rate_drivers(&self.plan, &Nodes(&self.nodes))
    }

    /// What the web server reports of this config's graph while it runs: its structure and
    /// its rate drivers. Call it before the node objects are taken.
    ///
    /// # Errors
    /// If a node declares a rate that is not a positive, finite number.
    pub fn running(&self) -> Result<Running, RateError> {
        Ok(Running {
            graph: self.graph.clone(),
            rates: self.rate_drivers()?,
        })
    }

    /// A runtime for this config, on `clock` (the system's when `None`), its show run as
    /// `show` says, with the config's `max_consecutive_errors` (0 never disables a node).
    ///
    /// # Errors
    /// [`RuntimeError`] if a node declares a rate that is not a positive, finite number, or a
    /// show thread is asked for on a clock that is not real time.
    pub fn into_runtime(
        self,
        clock: Option<Arc<dyn Clock>>,
        show: ShowMode,
    ) -> Result<Runtime, RuntimeError> {
        let max = u32::try_from(self.runtime.max_consecutive_errors).unwrap_or(u32::MAX);
        if self.runtime.debug_frames {
            tracing::warn!(
                "debug_frames is not ported to the Rust runtime yet; running without it"
            );
        }
        let options = RuntimeOptions {
            max_consecutive_errors: (max > 0).then_some(max),
            clock,
            show,
            transition: self.runtime.transition.seconds(),
        };
        Runtime::new(self.plan, self.nodes, options)
    }
}

/// An engine's node objects, looked up by id.
struct Nodes<'a>(&'a [NamedNode]);

impl NodeSet for Nodes<'_> {
    fn node(&self, id: &str) -> Option<&dyn Node> {
        self.0
            .iter()
            .find(|(n, _)| &**n == id)
            .map(|(_, node)| node.as_ref())
    }
}
