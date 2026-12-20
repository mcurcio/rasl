//! The watch thread's step and the reload task.

use std::future::Future;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use rasl_graph::handoff::{HandoffReader, HandoffWriter};
use rasl_graph::GraphView;
use rasl_runtime::{find_rate_drivers, Generation, RunPlan, Updater};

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
    /// The start-time settings rasl started with: the restart set is each load that runs
    /// compared with them.
    ui: UiSettings,
    runtime: RuntimeSettings,
    /// The start-time settings of the last load that ran: each change against them is
    /// logged once (`config_change_needs_restart`, as Python's reload logs it).
    last: (UiSettings, RuntimeSettings),
    /// The restart set as last published: the changes against `ui` and `runtime` of the
    /// last load that ran.
    restart: Vec<String>,
    /// The runtime's one sender of plan updates.
    updater: Updater,
    events: RunningWriter,
    /// The update generation the show runs, as last reported.
    sent: Generation,
    /// The last RELOADED's version, while its SETTLED is still to be sent.
    unsettled: Option<FilesVersion>,
    /// The updater said the runtime is gone (`Updater::settled` gave `None`): no settled
    /// reply will come, and the reload task stops asking for one.
    runtime_gone: bool,
}

impl ReloadTask {
    /// A reload task for a config that started as `started`, sending updates through
    /// `updater` (so the only sender) and reporting on `events`.
    pub fn new(started: Started, updater: Updater, events: RunningWriter) -> Self {
        Self {
            plan: started.plan,
            last: (started.ui.clone(), started.runtime.clone()),
            ui: started.ui,
            runtime: started.runtime,
            restart: Vec::new(),
            updater,
            events,
            sent: Generation::START,
            unsettled: None,
            runtime_gone: false,
        }
    }

    /// Until the slot closes, wait for whichever comes first (both cancel-safe), never for
    /// anything else:
    ///
    /// - a load: build, diff, send through the updater, wait for its report; then RELOADED
    ///   with the report's generation (or, when nothing changed and no update is sent, the
    ///   generation already running, unless the runtime is gone), or RELOAD_FAILED. After a RELOADED, SETTLED at once
    ///   when `Updater::last_settled` has reached the generation the show runs; else it
    ///   waits for the reply. The next load is taken without waiting. A build runs on a
    ///   blocking thread.
    /// - while the runtime is there, a settled reply for generation `g`: SETTLED for the
    ///   last RELOADED's version when `g` is the generation the show runs and that SETTLED
    ///   is still to be sent; a reply for an older generation is ignored. Once the updater
    ///   says the runtime is gone, it is not asked again.
    ///
    /// So SETTLED always names the newest running version, once per RELOADED. Once the
    /// runtime is dropped, loads fail as RuntimeStopped and no SETTLED is sent.
    pub async fn run(mut self, mut loads: HandoffReader<Load>) {
        loop {
            tokio::select! {
                load = loads.take() => match load {
                    Some(load) => {
                        if !self.load(load).await {
                            return;
                        }
                    }
                    None => return,
                },
                settled = self.updater.settled(), if !self.runtime_gone => match settled {
                    Some(generation) => self.settled(generation),
                    None => self.runtime_gone = true,
                },
            }
        }
    }

    /// Apply one load. False when the tokio runtime is shutting down.
    async fn load(&mut self, load: Load) -> bool {
        let (version, tree) = match load {
            Load::Unreadable { error, .. } => {
                self.failed(None, ReloadProblem::Unreadable(error));
                return true;
            }
            Load::Loaded { version, tree, .. } => (version, tree),
        };
        let tree = match tree {
            Ok(tree) => tree,
            Err(error) => {
                self.failed(Some(version), ReloadProblem::Config(error));
                return true;
            }
        };
        let built = match tokio::task::spawn_blocking(move || build(&tree)).await {
            Ok(built) => built,
            Err(join) if join.is_panic() => std::panic::resume_unwind(join.into_panic()),
            // The tokio runtime is shutting down
            Err(_) => return false,
        };
        match built {
            Ok(built) => self.apply(version, built).await,
            Err(error) => self.failed(Some(version), ReloadProblem::Config(error)),
        }
        true
    }

    /// The show reported `generation` settled: SETTLED for the last RELOADED, if it is the
    /// generation the show runs and that SETTLED is still to be sent.
    fn settled(&mut self, generation: Generation) {
        if generation < self.sent {
            return;
        }
        if let Some(running) = self.unsettled.take() {
            self.events.settled(running);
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
            // As an update sent would: once the runtime is gone nothing runs it, and no
            // SETTLED could follow a RELOADED
            if self.runtime_is_gone() {
                self.failed(Some(version), ReloadProblem::RuntimeStopped);
                return;
            }
            tracing::info!(changes = 0, "config_reloaded");
            self.reloaded(version, UpdateSummary::default(), graph, (ui, runtime));
            return;
        };
        let changes = update.changes.clone();
        let plan = update.plan.clone();
        let transition = update.transition;
        match self.updater.update(update).await {
            Ok(report) => {
                tracing::info!(changes = changes.len(), detail = ?changes, transition, generation = report.generation.0, "config_reloaded");
                self.plan = plan;
                self.sent = report.generation;
                self.reloaded(version, report.summary, graph, (ui, runtime));
            }
            Err(error) => self.failed(Some(version), error.into()),
        }
    }

    /// Whether the runtime is gone, as of now, without waiting: a settled reply already in
    /// is taken first (SETTLED for the RELOADED before), then the updater is asked once.
    fn runtime_is_gone(&mut self) -> bool {
        let mut cx = Context::from_waker(Waker::noop());
        while !self.runtime_gone {
            // `settled` is cancel-safe: dropping it unfinished loses no reply
            let polled = pin!(self.updater.settled()).poll(&mut cx);
            match polled {
                Poll::Ready(Some(generation)) => self.settled(generation),
                Poll::Ready(None) => self.runtime_gone = true,
                Poll::Pending => break,
            }
        }
        self.runtime_gone
    }

    /// The show runs `version` now: report it, log each start-time setting it changes against
    /// the last load that ran, then NEEDS_RESTART when the restart set (its start-time
    /// settings against those rasl started with) differs from the last load's, so a revert
    /// empties it again. A failed load moves neither.
    fn reloaded(
        &mut self,
        version: FilesVersion,
        summary: UpdateSummary,
        graph: Arc<RunningGraph>,
        (ui, runtime): (UiSettings, RuntimeSettings),
    ) {
        self.events
            .reloaded(version.clone(), summary, self.sent, graph);
        for change in needs_restart((&self.last.0, &self.last.1), (&ui, &runtime)) {
            tracing::warn!(change, "config_change_needs_restart");
        }
        let restart = needs_restart((&self.ui, &self.runtime), (&ui, &runtime));
        self.last = (ui, runtime);
        if restart != self.restart {
            self.restart.clone_from(&restart);
            self.events.needs_restart(version.clone(), restart);
        }
        self.unsettled = Some(version);
        if !self.runtime_gone && self.updater.last_settled() >= self.sent {
            self.settled(self.sent);
        }
    }

    /// The load of `files` changed nothing: log it, print it, report it.
    fn failed(&self, files: Option<FilesVersion>, problem: ReloadProblem) {
        let error = problem.to_string();
        tracing::error!(error, "config_reload_failed");
        eprintln!("Config reload failed; the graph keeps running as it was.\n{error}");
        self.events.reload_failed(files, problem);
    }
}
