//! The runtime: runs a plan. A port of `runtime/runtime.py`.
//!
//! [`Runtime`] is what an application holds. It owns the node objects and the pieces that
//! run them: the scheduler's state (when ticks happen), the [`Executor`] (what a tick does),
//! the node lifecycle, the [`ResourceRegistry`], and the [`NodeMonitor`] and
//! [`TimingStats`]. It is the one place a new plan is swapped in, at a tick boundary
//! ([`RuntimeHandle::request_update`]).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use rasl_graph::{
    commit_update, prepare_update, BaseNodeConfig, Node, NodeError, PreparedUpdate, TickContext,
};
use tokio::sync::{oneshot, Notify};

use crate::clock::{Clock, SystemClock};
use crate::diagnostics::{push_sample, TimingStats};
use crate::executor::{panicked, Executor};
use crate::lifecycle::{bind_ports, start_node, stop_all, stop_node, NodeMap, NodeRuntime};
use crate::monitor::NodeMonitor;
use crate::panic::catch;
use crate::plan::{NodeObjectsError, PlanUpdate, RunPlan};
use crate::resources::ResourceRegistry;
use crate::scheduler::{sleep_until, Scheduler};
use crate::timing::{find_rate_drivers, find_undriven, DueTimes, NodeSet, RateError, Rates};

/// A node a plan update could not start is retried after this many seconds, doubling after
/// each failure up to [`START_RETRY_MAX_SECONDS`] (owner, 2026-11-21, rasl-blc).
pub const START_RETRY_FIRST_SECONDS: f64 = 1.0;
/// The longest wait between start attempts.
pub const START_RETRY_MAX_SECONDS: f64 = 60.0;

/// Seconds before the next start attempt after `failures` failed ones (1 or more): 1, 2, 4,
/// ... capped at [`START_RETRY_MAX_SECONDS`].
pub fn start_retry_delay(failures: u32) -> f64 {
    let exp = failures.saturating_sub(1).min(30) as i32;
    START_RETRY_MAX_SECONDS.min(START_RETRY_FIRST_SECONDS * 2f64.powi(exp))
}

/// When to try again to start a node a plan update could not start.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StartRetry {
    /// Failed starts so far.
    pub failures: u32,
    /// When the next attempt is due, on the runtime's clock.
    pub due_at: f64,
}

impl StartRetry {
    fn failed(&mut self, now: f64) {
        self.failures += 1;
        self.due_at = now + start_retry_delay(self.failures);
    }
}

/// Why a runtime could not be set up, or a run could not start.
#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    /// A node declares a rate that is not a positive, finite number.
    #[error(transparent)]
    Rate(#[from] RateError),
    /// The node objects do not match the plan.
    #[error(transparent)]
    Nodes(#[from] NodeObjectsError),
    /// A node failed to start when the run began.
    #[error("node '{node}' failed to start: {source}")]
    Start {
        /// The node.
        node: String,
        /// Its error.
        #[source]
        source: NodeError,
    },
}

/// A plan update is already waiting to be applied.
#[derive(Debug, thiserror::Error)]
#[error("a plan update is already waiting to be applied")]
pub struct UpdatePending(
    /// The update that was refused.
    pub Box<PlanUpdate>,
);

/// The runtime refused a plan update; the old plan goes on running untouched.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("plan update refused: {0}")]
pub struct UpdateRefused(
    /// Why: node objects that do not match the plan, or a rate that is not valid.
    pub String,
);

/// Why [`Runtime::apply_update`] did not apply an update.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// An earlier update is still waiting or being applied.
    #[error(transparent)]
    Pending(#[from] UpdatePending),
    /// The update was refused.
    #[error(transparent)]
    Refused(#[from] UpdateRefused),
}

/// Settings for a [`Runtime`].
#[derive(Clone, Default)]
pub struct RuntimeOptions {
    /// Disable a node whose pull fails this many times in a row, unless the node sets its
    /// own limit. `None` (the default) never disables a node.
    pub max_consecutive_errors: Option<u32>,
    /// The clock ticks are timed on. Defaults to [`SystemClock`].
    pub clock: Option<Arc<dyn Clock>>,
}

impl std::fmt::Debug for RuntimeOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeOptions")
            .field("max_consecutive_errors", &self.max_consecutive_errors)
            .field("clock", &self.clock.is_some())
            .finish()
    }
}

/// Settings a running node takes in place: its id, base settings and own settings.
type Commit = (Arc<str>, BaseNodeConfig, Box<dyn std::any::Any + Send>);

type Pending = Option<(PlanUpdate, oneshot::Sender<Result<(), UpdateRefused>>)>;

#[derive(Default)]
struct Shared {
    pending: Mutex<Pending>,
    /// Set while an update is being applied: another is refused until it is done.
    applying: AtomicBool,
    stop: AtomicBool,
    wake: Notify,
}

impl Shared {
    fn update_pending(&self) -> bool {
        self.pending.lock().expect("pending lock").is_some()
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}

/// What another task holds to steer a running [`Runtime`] and read its statistics.
#[derive(Clone)]
pub struct RuntimeHandle {
    shared: Arc<Shared>,
    monitor: Arc<Mutex<NodeMonitor>>,
    timing: Arc<Mutex<TimingStats>>,
}

impl std::fmt::Debug for RuntimeHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeHandle").finish_non_exhaustive()
    }
}

impl RuntimeHandle {
    /// Ask for a new plan to replace the running one at the next tick boundary. Nodes it
    /// removes or replaces are stopped, nodes it adds are started, nodes that take new
    /// settings in place get them, and every other node keeps running untouched while the
    /// routing and the rates are rebuilt around it.
    ///
    /// Returns a receiver that completes once the update has been applied (`Ok`) or
    /// refused (`Err`, and the old plan runs on). It fails (its sender dropped) when the run
    /// stops before the update is applied.
    ///
    /// # Errors
    /// If an earlier update is still waiting or being applied.
    pub fn request_update(
        &self,
        update: PlanUpdate,
    ) -> Result<oneshot::Receiver<Result<(), UpdateRefused>>, UpdatePending> {
        let mut pending = self.shared.pending.lock().expect("pending lock");
        if pending.is_some() || self.shared.applying.load(Ordering::SeqCst) {
            return Err(UpdatePending(Box::new(update)));
        }
        let (tx, rx) = oneshot::channel();
        *pending = Some((update, tx));
        drop(pending);
        self.shared.wake.notify_one();
        Ok(rx)
    }

    /// Stop the run at the next tick boundary: every node is stopped and every resource closed.
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake.notify_one();
    }

    /// A copy of the per-node pull counts and errors now. A copy, so a reader never holds
    /// the lock the tick path takes on every pull.
    pub fn monitor(&self) -> NodeMonitor {
        self.monitor.lock().expect("monitor lock").clone()
    }

    /// A copy of the tick latency, pull durations and dropped ticks now.
    pub fn timing(&self) -> TimingStats {
        self.timing.lock().expect("timing lock").clone()
    }
}

/// Runs a plan until stopped.
///
/// Sinks declare their rates ([`Node::pull_rate`]). The scheduler works out when each is
/// due; at each tick the due sinks and what feeds them are pulled. Push sources write frames
/// from their own background tasks; what a pushed output produced is published at the start
/// of the next tick.
pub struct Runtime {
    plan: RunPlan,
    nodes: NodeMap,
    /// The pull machinery and the frames between nodes.
    pub executor: Executor,
    /// When the scheduler started and last ticked.
    pub scheduler: Scheduler,
    monitor: Arc<Mutex<NodeMonitor>>,
    timing: Arc<Mutex<TimingStats>>,
    resources: Arc<ResourceRegistry>,
    clock: Arc<dyn Clock>,
    shared: Arc<Shared>,
    /// Nodes a plan update could not start, and when to try each again.
    pub start_retries: BTreeMap<String, StartRetry>,
    rate_drivers: Rates,
    undriven: Vec<String>,
    stop_after: Option<f64>,
    stop_at: Option<f64>,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("plan", &self.plan)
            .field("rate_drivers", &self.rate_drivers)
            .field("executor", &self.executor)
            .finish_non_exhaustive()
    }
}

/// The running nodes, with a plan update's new objects in front of them.
struct Overlay<'a> {
    incoming: &'a NodeMap,
    nodes: &'a NodeMap,
}

impl NodeSet for Overlay<'_> {
    fn node(&self, id: &str) -> Option<&dyn Node> {
        self.incoming.node(id).or_else(|| self.nodes.node(id))
    }
}

impl Runtime {
    /// Set up to run `plan` with its node objects, exactly one for each node of the plan.
    ///
    /// # Errors
    /// [`RuntimeError::Nodes`] if a node of the plan has no object, an object names no node
    /// of the plan, or a node has two; [`RuntimeError::Rate`] if a node declares a rate that
    /// is not a positive, finite number.
    pub fn new(
        plan: RunPlan,
        nodes: impl IntoIterator<Item = (impl Into<Arc<str>>, Box<dyn Node>)>,
        options: RuntimeOptions,
    ) -> Result<Self, RuntimeError> {
        let clock = options
            .clock
            .unwrap_or_else(|| Arc::new(SystemClock::new()));
        let monitor = Arc::new(Mutex::new(NodeMonitor::new()));
        let timing = Arc::new(Mutex::new(TimingStats::default()));
        let nodes: Vec<(Arc<str>, Box<dyn Node>)> =
            nodes.into_iter().map(|(id, n)| (id.into(), n)).collect();
        NodeObjectsError::check(
            plan.node_order().iter().map(|id| &**id),
            nodes.iter().map(|(id, _)| &**id),
        )?;
        let mut map = NodeMap::new();
        for (id, node) in nodes {
            let runtime = NodeRuntime::new(&id, node);
            map.insert(id, runtime);
        }
        let mut runtime = Self {
            plan,
            nodes: map,
            executor: Executor::new(
                Arc::clone(&monitor),
                Arc::clone(&timing),
                options.max_consecutive_errors,
            ),
            scheduler: Scheduler::default(),
            monitor,
            timing,
            resources: Arc::new(ResourceRegistry::with_clock(Arc::clone(&clock))),
            clock,
            shared: Arc::default(),
            start_retries: BTreeMap::new(),
            rate_drivers: Vec::new(),
            undriven: Vec::new(),
            stop_after: None,
            stop_at: None,
        };
        runtime.derive_from_plan(None)?;
        Ok(runtime)
    }

    /// Work out the rate drivers and routing tables from the running plan, with a plan
    /// update's incoming node objects if any. Changes nothing if it fails.
    fn derive_from_plan(&mut self, incoming: Option<&NodeMap>) -> Result<(), RateError> {
        let empty = NodeMap::new();
        let lookup = Overlay {
            incoming: incoming.unwrap_or(&empty),
            nodes: &self.nodes,
        };
        let drivers = find_rate_drivers(&self.plan, &lookup)?;
        self.undriven = find_undriven(&self.plan, &lookup, &drivers);
        self.rate_drivers = drivers;
        self.executor.set_plan(&self.plan, &lookup);
        self.timing
            .lock()
            .expect("timing lock")
            .set_rates(&self.rate_drivers);
        Ok(())
    }

    /// A handle for other tasks: plan updates, stopping, statistics.
    pub fn handle(&self) -> RuntimeHandle {
        RuntimeHandle {
            shared: Arc::clone(&self.shared),
            monitor: Arc::clone(&self.monitor),
            timing: Arc::clone(&self.timing),
        }
    }

    /// The plan now running. A plan update replaces it at a tick boundary.
    pub fn plan(&self) -> &RunPlan {
        &self.plan
    }

    /// The nodes that drive ticks, and each one's rate in Hz, in plan order.
    pub fn rate_drivers(&self) -> &Rates {
        &self.rate_drivers
    }

    /// The nodes nothing pulls (see [`find_undriven`]).
    pub fn undriven(&self) -> &[String] {
        &self.undriven
    }

    /// Nodes a plan update added or restarted whose start failed, sorted. They are not
    /// pulled, and are retried at tick boundaries after 1, 2, 4 ... seconds (at most a
    /// minute apart) until one succeeds or a later update removes or replaces them.
    pub fn unstarted(&self) -> Vec<String> {
        self.executor.unstarted.iter().cloned().collect()
    }

    /// A node object, by id.
    pub fn node(&self, id: &str) -> Option<&dyn Node> {
        self.nodes.node(id)
    }

    /// A node's runtime state, by id.
    pub fn node_runtime(&self, id: &str) -> Option<&NodeRuntime> {
        self.nodes.get(id)
    }

    /// Per-node pull counts and errors.
    pub fn monitor(&self) -> MutexGuard<'_, NodeMonitor> {
        self.monitor.lock().expect("monitor lock")
    }

    /// Tick latency, pull durations and dropped ticks.
    pub fn timing(&self) -> MutexGuard<'_, TimingStats> {
        self.timing.lock().expect("timing lock")
    }

    /// The resources nodes share; closed when the runtime stops.
    pub fn resources(&self) -> &Arc<ResourceRegistry> {
        &self.resources
    }

    /// The clock ticks are timed on.
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// Stop by itself at the first tick due `seconds` or more after the run starts.
    pub fn stop_after(&mut self, seconds: f64) -> &mut Self {
        self.stop_after = Some(seconds);
        self
    }

    fn should_stop(&self) -> bool {
        self.shared.update_pending() || self.shared.stopping()
    }

    fn reached(&self, at: f64) -> bool {
        self.stop_at.is_some_and(|stop| at >= stop)
    }

    /// Start every node, in plan order. A node whose start fails ends the run before it
    /// begins (and every node is stopped again).
    ///
    /// # Errors
    /// The first node that failed to start.
    pub async fn start_nodes(&mut self) -> Result<(), RuntimeError> {
        self.scheduler.start(self.clock.now());
        bind_ports(&self.plan, &mut self.nodes);
        let resources = Arc::clone(&self.resources);
        for id in self.plan.topological_order.clone() {
            if let Err(source) =
                start_node(&self.plan, &mut self.nodes, &id, &resources, &self.clock).await
            {
                self.stop_nodes().await;
                return Err(RuntimeError::Start {
                    node: id.to_string(),
                    source,
                });
            }
        }
        Ok(())
    }

    /// Stop every node, downstream first, then close every resource.
    pub async fn stop_nodes(&mut self) {
        stop_all(&self.plan, &mut self.nodes).await;
        self.resources.close_all().await;
    }

    /// Start every node and run ticks until stopped ([`RuntimeHandle::stop`] or
    /// [`Runtime::stop_after`]), applying plan updates between ticks; then stop every node
    /// and close every resource.
    ///
    /// # Errors
    /// If a node fails to start when the run begins.
    pub async fn run(&mut self) -> Result<(), RuntimeError> {
        self.start_nodes().await?;
        self.stop_at = self.stop_after.map(|s| self.scheduler.t0 + s);
        let mut resume = false;
        loop {
            self.warn_undriven();
            if self.shared.stopping() {
                break;
            }
            if self.rate_drivers.is_empty() {
                self.idle().await;
            } else {
                self.run_ticks(resume).await;
            }
            if self.shared.stopping() {
                break;
            }
            if self.shared.update_pending() {
                self.apply_pending_update().await;
            }
            resume = true;
        }
        // An update that was still waiting is dropped: its receiver fails
        drop(self.shared.pending.lock().expect("pending lock").take());
        self.stop_nodes().await;
        // A run stops once; a later run starts afresh
        self.shared.stop.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn warn_undriven(&self) {
        if self.undriven.is_empty() {
            return;
        }
        let reason = if self.rate_drivers.is_empty() {
            "no node drives the graph at a rate"
        } else {
            "not upstream of any node that drives the graph at a rate"
        };
        tracing::warn!(nodes = ?self.undriven, reason, "nodes_never_pulled");
    }

    /// Run ticks until a stop or a plan update is asked for, at a tick boundary.
    async fn run_ticks(&mut self, resume: bool) {
        self.scheduler.run_started_at = self.clock.now();
        let mut due = DueTimes::new(
            &self.rate_drivers,
            self.scheduler.t0,
            resume.then_some(self.scheduler.run_started_at),
        );
        tracing::info!(rates = ?self.rate_drivers, "scheduler_started");
        loop {
            // A tick boundary: the one place what runs may change
            if self.should_stop() {
                return;
            }
            let Some((target, sinks)) = due.next() else {
                return;
            };
            if self.reached(target) {
                self.shared.stop.store(true, Ordering::SeqCst);
                return;
            }
            let shared = Arc::clone(&self.shared);
            let slept = sleep_until(&self.clock, &shared.wake, target, || {
                shared.update_pending() || shared.stopping()
            })
            .await;
            if !slept {
                // Running late: still let everything else run (node tasks, the web server)
                tokio::task::yield_now().await;
            }
            if self.should_stop() {
                continue;
            }

            let now = self.clock.now();
            let latency_ms = (now - target) * 1000.0;
            {
                let mut timing = self.timing.lock().expect("timing lock");
                timing.total_ticks += 1;
                push_sample(&mut timing.latency_samples, latency_ms);
                if latency_ms > timing.max_latency_ms {
                    timing.max_latency_ms = latency_ms;
                }
                if latency_ms > timing.jitter_threshold_ms {
                    timing.late_ticks += 1;
                    tracing::warn!(tick = self.scheduler.tick_count, latency_ms, sinks = ?sinks, "tick_late");
                }
            }

            // The tick is the moment it was due, not the moment it was reached: nodes see
            // evenly spaced times however the wake-up jitters
            let tick = TickContext {
                tick: self.scheduler.tick_count,
                t: target - self.scheduler.t0,
                dt: 0.0,
                wall_time: target,
            };
            self.tick(&tick, &sinks).await;
            self.scheduler.tick_count += 1;

            let now = self.clock.now();
            self.scheduler.last_tick_at = Some(now);
            let dropped = due.advance(&sinks, now);
            let mut timing = self.timing.lock().expect("timing lock");
            if !dropped.is_empty() {
                timing.record_dropped(&dropped, now);
            }
            if now - timing.last_report_time >= timing.report_interval {
                timing.report();
                timing.last_report_time = now;
            }
        }
    }

    /// One tick: retry starts that are due, pull each due sink and what feeds it, then let
    /// the nodes that ran and the shared resources finish the tick.
    pub async fn tick<S: AsRef<str>>(&mut self, tick: &TickContext, sinks: &[S]) {
        if !self.start_retries.is_empty() {
            self.retry_starts().await;
        }
        self.executor.begin_tick(&mut self.nodes);
        for sink in sinks {
            let now = self.clock.now();
            self.executor
                .pull_sink(&mut self.nodes, sink.as_ref(), tick, now);
        }
        self.executor.ran_this_tick.clear();
        self.resources.end_tick(tick);
    }

    /// With no rate driver nothing ticks: wait for a plan update or a stop, retrying the
    /// starts that fall due meanwhile.
    async fn idle(&mut self) {
        loop {
            if self.should_stop() {
                return;
            }
            let retry_at = self
                .start_retries
                .values()
                .map(|r| r.due_at)
                .fold(f64::INFINITY, f64::min);
            let wake_at = retry_at.min(self.stop_at.unwrap_or(f64::INFINITY));
            if wake_at.is_finite() {
                let sleep = self.clock.sleep_until(wake_at);
                tokio::select! {
                    () = sleep => {}
                    () = self.shared.wake.notified() => {}
                }
            } else {
                self.shared.wake.notified().await;
            }
            if self.should_stop() {
                return;
            }
            if self.reached(self.clock.now()) {
                self.shared.stop.store(true, Ordering::SeqCst);
                return;
            }
            if !self.start_retries.is_empty() {
                self.retry_starts().await;
            }
        }
    }

    /// Swap in the waiting plan. Runs between ticks, never during one.
    pub(crate) async fn apply_pending_update(&mut self) {
        let Some((update, done)) = ({
            let mut pending = self.shared.pending.lock().expect("pending lock");
            let taken = pending.take();
            if taken.is_some() {
                self.shared.applying.store(true, Ordering::SeqCst);
            }
            taken
        }) else {
            return;
        };
        let outcome = self.apply(update).await;
        self.shared.applying.store(false, Ordering::SeqCst);
        let _ = done.send(outcome);
    }

    async fn apply(&mut self, mut update: PlanUpdate) -> Result<(), UpdateRefused> {
        let started = std::time::Instant::now();
        // The plan and the objects travel apart: refuse an update where they disagree
        // before anything is touched
        if let Err(e) = self.check_update_objects(&update) {
            tracing::error!(error = %e, "plan_update_failed");
            return Err(UpdateRefused(e.to_string()));
        }
        // Every changed setting is checked before anything changes: one refusal refuses
        // the whole update. A node that cannot take its settings in place is rebuilt and
        // restarted, never left on its old settings
        let commits = match self.prepare_settings(&mut update) {
            Ok(commits) => commits,
            Err(e) => {
                tracing::error!(error = %e, "plan_update_failed");
                return Err(e);
            }
        };
        let mut incoming = NodeMap::new();
        for (id, node) in std::mem::take(&mut update.nodes) {
            let runtime = NodeRuntime::new(&id, node);
            incoming.insert(id, runtime);
        }
        // Work out the new rates and routing before anything is stopped: if that fails,
        // the old plan goes on running and nothing was touched
        let old_plan = std::mem::replace(&mut self.plan, std::mem::take(&mut update.plan));
        if let Err(e) = self.derive_from_plan(Some(&incoming)) {
            self.plan = old_plan;
            self.derive_from_plan(None)
                .expect("the running plan derived before");
            tracing::error!(error = %e, "plan_update_failed");
            return Err(UpdateRefused(e.to_string()));
        }
        // A resource the stopped nodes release and the started ones take up again stays
        // open across the swap
        self.resources.begin_deferring();
        self.swap_nodes(&update, &old_plan, incoming, commits).await;
        self.resources.end_deferring().await;
        tracing::info!(
            added = ?update.added,
            removed = ?update.removed,
            restarted = ?update.restarted,
            updated = ?update.updated.iter().map(|(id, _)| id).collect::<Vec<_>>(),
            rerouted = ?update.rerouted,
            duration_ms = started.elapsed().as_secs_f64() * 1000.0,
            "plan_updated"
        );
        Ok(())
    }

    /// Check every changed setting of `update` with its running node, changing nothing on
    /// the nodes. One the node takes in place becomes a [`Commit`]; one it cannot is a
    /// restart, its new object built with `update.rebuild` and the node moved to
    /// `update.restarted`.
    fn prepare_settings(&self, update: &mut PlanUpdate) -> Result<Vec<Commit>, UpdateRefused> {
        let mut commits = Vec::new();
        let mut rebuilt = Vec::new();
        for (id, config) in &update.updated {
            let replaced = update
                .removed
                .iter()
                .chain(&update.restarted)
                .any(|r| r == id);
            let Some(runtime) = self.nodes.get(id).filter(|_| !replaced) else {
                return Err(UpdateRefused(format!(
                    "node {id} has new settings but is not a running node the update keeps"
                )));
            };
            let prepared = catch(|| prepare_update(runtime.node.as_ref(), config))
                .map_err(|m| UpdateRefused(format!("node {id}: {}", panicked(&m))))?
                .map_err(|e| UpdateRefused(format!("node {id}: {}", e.message)))?;
            match prepared {
                PreparedUpdate::InPlace { base, own } => commits.push((Arc::clone(id), base, own)),
                PreparedUpdate::Restart => {
                    let Some(rebuild) = &update.rebuild else {
                        return Err(UpdateRefused(format!(
                            "node {id} needs a restart for its new settings, and the update gives no way to rebuild it"
                        )));
                    };
                    let node = catch(|| rebuild(id, config))
                        .map_err(|m| UpdateRefused(format!("node {id}: {}", panicked(&m))))?
                        .map_err(|e| UpdateRefused(format!("node {id}: {e}")))?;
                    rebuilt.push((Arc::clone(id), node));
                }
            }
        }
        for (id, node) in rebuilt {
            update.updated.retain(|(u, _)| *u != id);
            update.restarted.push(Arc::clone(&id));
            update.nodes.push((id, node));
        }
        Ok(commits)
    }

    /// An update brings exactly one object for each node it adds or restarts, and none for
    /// any other; every other node of its plan must be one already running that it keeps.
    fn check_update_objects(&self, update: &PlanUpdate) -> Result<(), NodeObjectsError> {
        let fresh: Vec<&str> = update
            .added
            .iter()
            .chain(&update.restarted)
            .map(|id| &**id)
            .collect();
        NodeObjectsError::check(
            fresh.iter().copied(),
            update.nodes.iter().map(|(id, _)| &**id),
        )?;
        let gone = |id: &str| {
            update.removed.iter().any(|r| &**r == id) || update.restarted.iter().any(|r| &**r == id)
        };
        let mut missing: Vec<String> = update
            .plan
            .node_order()
            .iter()
            .filter(|id| !fresh.contains(&&***id) && (gone(id) || !self.nodes.contains_key(&***id)))
            .map(|id| id.to_string())
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        missing.sort();
        Err(NodeObjectsError {
            missing,
            ..NodeObjectsError::default()
        })
    }

    /// Stop the nodes `update` removes or restarts, apply new settings, and start the nodes
    /// the new plan adds. The new plan is already `self.plan`.
    async fn swap_nodes(
        &mut self,
        update: &PlanUpdate,
        old_plan: &RunPlan,
        incoming: NodeMap,
        commits: Vec<Commit>,
    ) {
        let stopping: Vec<Arc<str>> = update
            .removed
            .iter()
            .chain(&update.restarted)
            .cloned()
            .collect();
        for id in old_plan.topological_order.iter().rev() {
            if stopping.contains(id) {
                stop_node(&mut self.nodes, id).await;
                self.nodes.remove(id);
            }
        }
        // A node that goes away, or is replaced, stops being retried
        let plan = &self.plan;
        self.start_retries
            .retain(|id, _| !stopping.iter().any(|s| &**s == id) && plan.contains(id));

        // Nothing computed or measured for the old plan may leak into the new one
        let ids: Vec<&str> = stopping.iter().map(|s| &**s).collect();
        self.executor.forget(ids.iter().copied());
        {
            let mut timing = self.timing.lock().expect("timing lock");
            timing.forget(ids.iter().copied());
            timing.set_rates(&self.rate_drivers);
        }
        self.monitor
            .lock()
            .expect("monitor lock")
            .forget(ids.iter().copied());
        self.nodes.extend(incoming);

        // Nodes that take new settings without a restart; one disabled for failing gets
        // another chance with them
        for (id, _, _) in &commits {
            self.executor.disabled.remove(&**id);
        }
        self.monitor
            .lock()
            .expect("monitor lock")
            .end_streak(commits.iter().map(|(id, _, _)| &**id));
        for (id, base, own) in commits {
            if let Some(runtime) = self.nodes.get_mut(&id) {
                // Applying cannot fail; a panic is logged and the node runs on
                if let Err(message) = catch(|| commit_update(runtime.node.as_mut(), &base, own)) {
                    tracing::error!(node_id = %id, error = %panicked(&message), "node_update_failed");
                }
            }
            if let Some(retry) = self.start_retries.get_mut(&*id) {
                retry.due_at = 0.0; // new settings: try again at the next tick
            }
        }

        bind_ports(&self.plan, &mut self.nodes);
        let now = self.clock.now();
        for id in self.plan.topological_order.clone() {
            let fresh = self.nodes.get(&id).is_some_and(|r| r.ctx.is_none());
            if fresh && !self.try_start(&id, true).await {
                self.executor.unstarted.insert(id.to_string());
                self.start_retries.insert(
                    id.to_string(),
                    StartRetry {
                        failures: 1,
                        due_at: now + start_retry_delay(1),
                    },
                );
            }
        }
    }

    /// Start a node of the running plan; on failure stop what it started and log it.
    async fn try_start(&mut self, id: &Arc<str>, first: bool) -> bool {
        let resources = Arc::clone(&self.resources);
        match start_node(&self.plan, &mut self.nodes, id, &resources, &self.clock).await {
            Ok(()) => true,
            Err(e) => {
                // Release what the half-started node acquired before the next attempt
                stop_node(&mut self.nodes, id).await;
                if first {
                    tracing::error!(node_id = %id, error = %e, retry_in_seconds = start_retry_delay(1), "node_start_failed");
                } else {
                    let failures = self.start_retries.get(&**id).map_or(0, |r| r.failures) + 1;
                    tracing::warn!(node_id = %id, error = %e, failures, retry_in_seconds = start_retry_delay(failures), "node_start_retry_failed");
                }
                false
            }
        }
    }

    /// At a tick boundary: try again to start each node whose retry is due.
    async fn retry_starts(&mut self) {
        let now = self.clock.now();
        let due: Vec<(String, StartRetry)> = self
            .start_retries
            .iter()
            .filter(|(_, r)| now >= r.due_at)
            .map(|(id, r)| (id.clone(), *r))
            .collect();
        for (id, retry) in due {
            let arc: Arc<str> = id.as_str().into();
            if self.try_start(&arc, false).await {
                self.start_retries.remove(&id);
                self.executor.unstarted.remove(&id);
                tracing::info!(node_id = %id, failures = retry.failures, "node_started_after_retry");
            } else if let Some(r) = self.start_retries.get_mut(&id) {
                r.failed(now);
            }
        }
    }

    /// Apply a plan update now, as the run loop does between ticks. For tests and tools
    /// that drive ticks themselves ([`crate::Ticker`]).
    ///
    /// # Errors
    /// If an earlier update is still waiting, or this one is refused.
    pub async fn apply_update(&mut self, update: PlanUpdate) -> Result<(), UpdateError> {
        let done = self.handle().request_update(update)?;
        self.apply_pending_update().await;
        done.await.expect("applied above")?;
        Ok(())
    }

    /// Start a tick by hand: publish what pushed outputs produced since the last tick. For
    /// tests and tools that drive ticks themselves; [`Runtime::tick`] does it too.
    pub fn begin_tick(&mut self) {
        self.executor.begin_tick(&mut self.nodes);
    }

    pub(crate) fn nodes_mut(&mut self) -> &mut NodeMap {
        &mut self.nodes
    }
}
