//! The watch thread's step and the reload task.

use std::path::PathBuf;
use std::sync::Arc;

use rasl_graph::handoff::{HandoffReader, HandoffWriter};
use rasl_graph::GraphView;
use rasl_runtime::{find_rate_drivers, RunPlan, RuntimeHandle};

use crate::build::{build, Built};
use crate::error::ConfigError;
use crate::load::{FilesVersion, Load};
use crate::reload::diff::{plan_update, NextPlan};
use crate::reload::event::{ReloadProblem, RunningGraph, UpdateSummary};
use crate::reload::publisher::{FilesWriter, RunningWriter};
use crate::settings::{needs_restart, RuntimeSettings, UiSettings};

/// What the running config started as. Built by the composition root from the load it
/// started from (knobly's first watch event, [`crate::reload::watch_files`]).
#[derive(Clone)]
pub struct Started {
    /// The root file.
    pub root: PathBuf,
    /// The version the show started with.
    pub version: FilesVersion,
    /// The plan the runtime started with (a copy: the reload task diffs against it).
    pub plan: RunPlan,
    /// The graph and rates it started with.
    pub graph: Arc<RunningGraph>,
    /// Its `ui` block.
    pub ui: UiSettings,
    /// Its `runtime` block.
    pub runtime: RuntimeSettings,
}

/// What the watch thread does with each load: the one place that rule lives
/// ([`crate::reload::ConfigWatch::feed`] calls it with each of knobly's events). Not `Clone`.
pub struct WatchThread {
    files: FilesWriter,
    slot: HandoffWriter<Load>,
}

impl WatchThread {
    /// The watch side over `files` and the slot the reload task takes from.
    pub fn new(files: FilesWriter, slot: HandoffWriter<Load>) -> Self {
        Self { files, slot }
    }

    /// Hand `load` over: into the slot, then SUPERSEDED for the load it pushed out when
    /// that had a version (an unreadable one had no SAVED and gets none), then `load`'s own
    /// event: SAVED when it has a version (`FilesWriter::saved`), STATUS with `files`
    /// cleared when it is unreadable (`FilesWriter::unreadable`). All under the publisher's
    /// lock, so the reload task reports nothing of `load` before them. Synchronous and
    /// quick, never waits (the watch thread calls it between knobly's looks). Once the reload task has
    /// ended, the slot gives `load` straight back, and it is SUPERSEDED too: never applied.
    pub fn hand_over(&self, load: Load) {
        let files = match &load {
            Load::Loaded { version, .. } => Some(version.clone()),
            Load::Unreadable { .. } => None,
        };
        self.files.hand_over(files, || match self.slot.put(load) {
            Some(Load::Loaded { version, .. }) => Some(version),
            Some(Load::Unreadable { .. }) | None => None,
        });
    }

    /// The config's watch stopped on a fault (a panic in knobly's watch): no later save will
    /// be seen. STATUS `watching` becomes `None` and is sent ([`FilesWriter::stopped`]).
    pub fn stopped(&self) {
        self.files.stopped();
    }
}

/// The reload task: owns the plan it diffs against and the start-time settings, and is the
/// only writer of the running version (through `events`). No file I/O, no timer, no node
/// type, no node object beyond handing it on.
pub struct ReloadTask {
    /// The plan the show runs, as last sent.
    plan: RunPlan,
    /// The start-time settings each load is compared with (the last load that ran, so each
    /// such change is reported once, and a failed load reports none).
    ui: UiSettings,
    runtime: RuntimeSettings,
    handle: RuntimeHandle,
    events: RunningWriter,
}

impl ReloadTask {
    /// A reload task for a config that started as `started`, sending updates through
    /// `handle` and reporting on `events`. 3b: `handle` becomes the runtime's `Updater`; 3c
    /// adds its settle replies.
    pub fn new(started: Started, handle: RuntimeHandle, events: RunningWriter) -> Self {
        Self {
            plan: started.plan,
            ui: started.ui,
            runtime: started.runtime,
            handle,
            events,
        }
    }

    /// Take each load from `loads` and apply it, one at a time, until the slot closes:
    /// build, diff, send, then RELOADED or RELOAD_FAILED. Never waits for anything but the
    /// next load and the runtime's answer to the update in flight; a build runs on a
    /// blocking thread.
    pub async fn run(mut self, mut loads: HandoffReader<Load>) {
        while let Some(load) = loads.take().await {
            let (version, tree) = match load {
                Load::Unreadable { error, .. } => {
                    self.failed(None, ReloadProblem::Unreadable(error));
                    continue;
                }
                Load::Loaded { version, tree, .. } => (version, tree),
            };
            let tree = match tree {
                Ok(tree) => tree,
                Err(error) => {
                    self.failed(Some(version), ReloadProblem::Config(error));
                    continue;
                }
            };
            let built = match tokio::task::spawn_blocking(move || build(&tree)).await {
                Ok(built) => built,
                Err(join) if join.is_panic() => std::panic::resume_unwind(join.into_panic()),
                // The tokio runtime is shutting down
                Err(_) => return,
            };
            match built {
                Ok(built) => self.apply(version, built).await,
                Err(error) => self.failed(Some(version), ReloadProblem::Config(error)),
            }
        }
    }

    /// Send the update that turns the running plan into `built`, then report how it ended.
    async fn apply(&mut self, version: FilesVersion, built: Built) {
        let Built { plan, ui, runtime } = built;
        let view = GraphView::of(&plan);
        let (plan, nodes) = RunPlan::from_execution_plan(plan);
        // Worked out before the update takes the node objects
        let rates = match find_rate_drivers(&plan, &nodes) {
            Ok(rates) => rates,
            Err(error) => {
                let error = ConfigError::new(error.to_string(), 0, None);
                self.failed(Some(version), ReloadProblem::Config(error));
                return;
            }
        };
        let graph = Arc::new(RunningGraph { graph: view, rates });
        let next = NextPlan {
            plan,
            nodes,
            transition: runtime.transition.seconds(),
        };
        let Some(update) = plan_update(&self.plan, next) else {
            tracing::info!(changes = 0, "config_reloaded");
            self.reloaded(version, UpdateSummary::default(), graph, (ui, runtime));
            return;
        };
        let summary = UpdateSummary::of(&update);
        let changes = update.changes.clone();
        let plan = update.plan.clone();
        let transition = update.transition;
        let answer = match self.handle.request_update(update) {
            Ok(answer) => answer,
            Err(_) => {
                self.failed(Some(version), ReloadProblem::Busy);
                return;
            }
        };
        match answer.await {
            Ok(Ok(())) => {
                tracing::info!(changes = changes.len(), detail = ?changes, transition, "config_reloaded");
                self.plan = plan;
                self.reloaded(version, summary, graph, (ui, runtime));
            }
            Ok(Err(refused)) => self.failed(Some(version), ReloadProblem::Refused(refused)),
            Err(_) => self.failed(Some(version), ReloadProblem::RuntimeStopped),
        }
    }

    /// The show runs `version` now: report it, then each start-time setting it changes
    /// (3d: NEEDS_RESTART), against the last load that ran, which this one becomes. Only a
    /// load that ran moves that baseline: after a failed one, the next is still compared
    /// with what runs.
    fn reloaded(
        &mut self,
        version: FilesVersion,
        summary: UpdateSummary,
        graph: Arc<RunningGraph>,
        (ui, runtime): (UiSettings, RuntimeSettings),
    ) {
        self.events.reloaded(version, summary, graph);
        for change in needs_restart((&self.ui, &self.runtime), (&ui, &runtime)) {
            tracing::warn!(change, "config_change_needs_restart");
        }
        self.ui = ui;
        self.runtime = runtime;
    }

    /// The load of `files` changed nothing: log it, print it, report it.
    fn failed(&self, files: Option<FilesVersion>, problem: ReloadProblem) {
        let error = problem.to_string();
        tracing::error!(error, "config_reload_failed");
        eprintln!("Config reload failed; the graph keeps running as it was.\n{error}");
        self.events.reload_failed(files, problem);
    }
}
