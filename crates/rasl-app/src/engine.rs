//! A config file as a runtime ready to run: load and build it (`rasl-config`) and turn the
//! plan into the runtime's (`rasl-runtime`), with every node type linked (`rasl-nodes`,
//! `rasl-devices`).
//!
//! Python's `ConfigSession(path)` followed by `Runtime(plan, ...)` in `rasl.app.cli`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rasl_config::reload::{NextPlan, RunningGraph, Started};
use rasl_config::settings::{RuntimeSettings, UiSettings};
use rasl_config::{FilesVersion, Load, LoadError};
use rasl_graph::GraphView;
use rasl_runtime::{
    find_rate_drivers, find_undriven, find_unheard, Clock, NamedNode, RateError, Rates, RunPlan,
    Runtime, RuntimeError, RuntimeOptions, ShowMode, Unheard, Updater,
};

// The node crates register their types through `inventory`, which only links a crate that is
// named; without these the registry is empty.
use rasl_devices as _;
use rasl_nodes as _;

/// A loaded config: its plan as the runtime runs it, the node objects, and its settings.
pub struct Engine {
    /// The config file.
    pub path: PathBuf,
    /// The version of the files it was loaded from.
    pub version: FilesVersion,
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
    /// Load `path`: read it through knobly ([`rasl_config::load_files`]), build its graph
    /// and read its settings ([`rasl_config::build()`]).
    ///
    /// # Errors
    /// [`LoadError`] if the file does not exist, does not load, or is invalid.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, LoadError> {
        let path = path.as_ref();
        Self::of_load(path, rasl_config::load_files(path))
    }

    /// The config at `path` from `load`, one load of its files (a watched config's first,
    /// [`rasl_config::reload::watch_files`]): build its graph and read its settings.
    ///
    /// # Errors
    /// [`LoadError`] if the file could not be read, or does not load, or is invalid.
    pub fn of_load(path: &Path, load: Load) -> Result<Self, LoadError> {
        let (version, tree) = match load {
            Load::Loaded { version, tree } => (version, tree?),
            Load::Unreadable { error } => return Err(error.into()),
        };
        let rasl_config::Built { plan, ui, runtime } = rasl_config::build(&tree)?;
        let description = plan.describe();
        let graph = GraphView::of(&plan);
        let (plan, nodes) = RunPlan::from_execution_plan(plan);
        Ok(Self {
            path: path.to_path_buf(),
            version,
            plan,
            nodes,
            ui,
            runtime,
            description,
            graph,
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
        let drivers = find_rate_drivers(&self.plan, &self.nodes)?;
        Ok(find_undriven(&self.plan, &self.nodes, &drivers))
    }

    /// The connections into listeners whose source is one of `undriven`'s nodes
    /// ([`Engine::undriven`]): those inputs will never hold a frame.
    pub fn unheard(&self, undriven: &[String]) -> Vec<Unheard> {
        find_unheard(&self.plan, undriven)
    }

    /// The nodes that drive ticks and each one's rate in Hz, in plan order, as the runtime
    /// works them out (Python's `Runtime.rate_drivers`), without building a runtime. Call it
    /// before the node objects are taken.
    ///
    /// # Errors
    /// If a node declares a rate that is not a positive, finite number.
    pub fn rate_drivers(&self) -> Result<Rates, RateError> {
        find_rate_drivers(&self.plan, &self.nodes)
    }

    /// What the web server reports of this config's graph while it runs: its structure and
    /// its rate drivers. Call it before the node objects are taken.
    ///
    /// # Errors
    /// If a node declares a rate that is not a positive, finite number.
    pub fn running(&self) -> Result<RunningGraph, RateError> {
        Ok(RunningGraph {
            graph: self.graph.clone(),
            rates: self.rate_drivers()?,
        })
    }

    /// What the config reload needs of this config as it starts: its file, version, plan
    /// and settings, and `graph` (its [`Engine::running`]).
    pub fn started(&self, graph: Arc<RunningGraph>) -> Started {
        Started {
            root: self.path.clone(),
            version: self.version.clone(),
            plan: self.plan.clone(),
            graph,
            ui: self.ui.clone(),
            runtime: self.runtime.clone(),
        }
    }

    /// This config as the next plan of a reload ([`rasl_config::reload::plan_update`]): a
    /// copy of its plan, its transition, and its node objects, which this takes.
    pub fn next_plan(&mut self) -> NextPlan {
        NextPlan {
            plan: self.plan.clone(),
            nodes: std::mem::take(&mut self.nodes),
            transition: self.runtime.transition.seconds(),
        }
    }

    /// A runtime for this config, on `clock` (the system's when `None`), its show run as
    /// `show` says, with the config's `max_consecutive_errors` (0 never disables a node),
    /// and the runtime's one updater.
    ///
    /// # Errors
    /// [`RuntimeError`] if a node declares a rate that is not a positive, finite number, or a
    /// show thread is asked for on a clock that is not real time.
    pub fn into_runtime(
        self,
        clock: Option<Arc<dyn Clock>>,
        show: ShowMode,
    ) -> Result<(Runtime, Updater), RuntimeError> {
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
