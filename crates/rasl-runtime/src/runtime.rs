//! The runtime: runs a plan. A port of `runtime/runtime.py`.
//!
//! [`Runtime`] is what an application holds. It is the control side: the node lifecycle
//! (start, stop, retries), the [`ResourceRegistry`], plan updates and the
//! [`RuntimeHandle`] other tasks steer it with. What a tick touches (the node objects, the
//! [`Executor`], the scheduler's state and the running plan) is the show's
//! ([`crate::show`]), which runs on its own thread or inline ([`ShowMode`]). A new plan
//! goes in at a tick boundary, made before it is broken, sent through the runtime's one
//! [`Updater`].

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rasl_graph::mailbox::{mailbox, Bell, BellRelay, MailboxReader};
use rasl_graph::{commit_update, Node, NodeError, TickContext};
use tokio::sync::{oneshot, Notify};

use crate::clock::{Clock, SystemClock};
use crate::clocks::{check_clocks, ClockCommand, ClockControl, ClockError, ClockHub, ClockReads};
use crate::diagnostics::TimingStats;
use crate::events::event_rings;
use crate::executor::{panicked, Executor};
use crate::fade::Fades;
use crate::ledger::{Ledger, NodeEvent, NodeEventKind};
use crate::lifecycle::{bind_ports, start_node, stop_all, stop_node, NodeMap, NodeRuntime};
use crate::measure::NodeMeasures;
use crate::monitor::NodeMonitor;
use crate::panic::catch;
use crate::plan::{NodeObjectsError, PlanUpdate, RunPlan};
use crate::push::{PushHub, PushIntake};
use crate::resources::ResourceRegistry;
use crate::scheduler::{sleep_until, Scheduler};
use crate::show::{
    derive, Cmd, Lookup, PrepareOutcome, Prepared, Ret, Retired, Show, ShowExit, ShowMode,
    ShowThreadOptions, Stats, Swap,
};
use crate::timing::{DueTimes, RateError, Rates};
use crate::trash::{trash, TrashBin};
use crate::update::{Generation, UpdateReport, UpdateSummary, Updater};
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
    /// The show thread was asked for with a clock that is not the system's
    /// ([`ShowMode::Thread`] needs [`Clock::realtime`]).
    #[error(
        "a show thread needs a real-time clock (SystemClock); use ShowMode::Inline with this one"
    )]
    Clock,
    /// An [`Executor::observer`](crate::Executor::observer) is set and the show was asked to
    /// run on its own thread: observers lock and allocate inside the tick, so they are for
    /// [`ShowMode::Inline`] runs only.
    #[error("an executor observer is set; observers run only with ShowMode::Inline")]
    Observer,
    /// The plan's show clocks are refused.
    #[error(transparent)]
    Clocks(#[from] ClockError),
    /// The show thread could not be started, or panicked.
    #[error("show thread: {0}")]
    ShowThread(String),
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

/// The runtime refused a plan update; the old plan goes on running untouched.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpdateRefused {
    /// The update does not hold together: node objects that do not match its plan, a
    /// transition or clock that is not valid, or new settings a node refuses.
    #[error("plan update refused: {0}")]
    Invalid(String),
    /// A node the update keeps (same id, neither removed nor restarted) runs on another
    /// clock in the new plan. A node runs on its graph's clock, so config never makes such
    /// an update; a plan built by hand restarts the node, or gives it another id.
    #[error(
        "plan update refused: node {node} would move from {} to {} while it keeps running; \
         a node runs on its graph's clock, so restart it or give it another id",
        clock_label(from),
        clock_label(to)
    )]
    ClockMoved {
        /// The node.
        node: Arc<str>,
        /// The clock it runs on now, by path (`""` is the show's).
        from: Arc<str>,
        /// The clock the update puts it on.
        to: Arc<str>,
    },
    /// A clock the update keeps (same path) sits inside another clock in the new plan. A
    /// graph's clock sits inside its outer graph's, so config never makes such an update.
    #[error(
        "plan update refused: {} would move from inside {} to inside {}; a graph's clock \
         sits inside its outer graph's",
        clock_label(clock),
        clock_label(from),
        clock_label(to)
    )]
    ClockReparented {
        /// The clock, by path.
        clock: Arc<str>,
        /// The clock it sits inside now, by path (`""` is the show's; the root's is shown
        /// as such).
        from: Arc<str>,
        /// The clock the update puts it inside.
        to: Arc<str>,
    },
}

/// A clock's path as an error shows it: `""` is the show's clock.
fn clock_label(path: &str) -> String {
    if path.is_empty() {
        "the show's clock".to_owned()
    } else {
        format!("clock '{path}'")
    }
}

/// Settings for a [`Runtime`].
#[derive(Clone, Default)]
pub struct RuntimeOptions {
    /// Disable a node whose pull fails this many times in a row, unless the node sets its
    /// own limit. `None` (the default) never disables a node.
    pub max_consecutive_errors: Option<u32>,
    /// The clock ticks are timed on. Defaults to [`SystemClock`].
    pub clock: Option<Arc<dyn Clock>>,
    /// Where the show runs: its own thread (the default) or inline.
    pub show: ShowMode,
    /// The config's `transition`, in wall seconds (0, the default, steps): how long a
    /// clock eases back to its own rate when its live rate input goes absent. A plan
    /// update's [`PlanUpdate::transition`] replaces it.
    pub transition: f64,
}

impl std::fmt::Debug for RuntimeOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeOptions")
            .field("max_consecutive_errors", &self.max_consecutive_errors)
            .field("clock", &self.clock.is_some())
            .field("show", &self.show)
            .field("transition", &self.transition)
            .finish()
    }
}

/// The runtime's answer to an update, as the [`Updater`] waits for it.
pub(crate) type Answer = Result<UpdateReport, UpdateRefused>;

type Pending = Option<(PlanUpdate, oneshot::Sender<Answer>)>;

/// What the control side shares with its [`RuntimeHandle`]s and its [`Updater`].
#[derive(Default)]
pub(crate) struct Shared {
    /// The update the updater handed over, until the control side takes it.
    pub(crate) pending: Mutex<Pending>,
    /// Set, under `pending`'s lock, when the runtime is dropped: an update handed over
    /// later would wait for nobody, so it is answered `Stopped` at once.
    pub(crate) closed: AtomicBool,
    stop: AtomicBool,
    pub(crate) wake: Notify,
    /// Clock rate commands waiting for the control side, in order.
    clock_commands: Mutex<Vec<(String, ClockCommand)>>,
    /// When the scheduler last began running ticks, on the runtime's clock, as `f64` bits:
    /// 0.0 before the first run. Written by the control side ([`Shared::mark_run_started`]).
    run_started_at: AtomicU64,
    /// Settled replies the control side took after its backstop wait ran out
    /// ([`CONTROL_POLL`]) rather than being woken by them: a test hook (R2).
    #[cfg(test)]
    pub(crate) settled_by_backstop: AtomicU64,
    /// When not 0, the control side's backstop wait in milliseconds instead of
    /// [`CONTROL_POLL`]: a test hook that shows what an event, not the poll, drives (R2).
    #[cfg(test)]
    pub(crate) control_poll_ms: AtomicU64,
}

impl Shared {
    fn update_pending(&self) -> bool {
        self.pending.lock().expect("pending lock").is_some()
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// How long the control side waits, at most, for an event on the show thread.
    fn control_poll(&self) -> Duration {
        #[cfg(test)]
        {
            let ms = self.control_poll_ms.load(Ordering::SeqCst);
            if ms > 0 {
                return Duration::from_millis(ms);
            }
        }
        CONTROL_POLL
    }

    /// Note that ticks are due from `now` on: the run began, or a swap installed a new plan
    /// (whose due times count from the swap).
    fn mark_run_started(&self, now: f64) {
        self.run_started_at.store(now.to_bits(), Ordering::SeqCst);
    }
}

/// What another task holds to steer a running [`Runtime`] (clock commands, stop) and read
/// its statistics. It never sends plan updates: the runtime's one [`Updater`] does.
#[derive(Clone)]
pub struct RuntimeHandle {
    shared: Arc<Shared>,
    stats: Arc<Mutex<MailboxReader<Stats>>>,
    ledger: Arc<Ledger>,
    clock: Arc<dyn Clock>,
    clocks: Arc<ClockHub>,
}

impl std::fmt::Debug for RuntimeHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeHandle").finish_non_exhaustive()
    }
}

impl RuntimeHandle {
    /// Move the clock of the graph at path `clock` ([`ClockCommand`]; `""` is the show's,
    /// a nested graph's is its path id, `left` or `left/inner`): set its rate, start it or
    /// stop it, each eased over wall seconds; every graph inside it follows. Applied by the
    /// control side at its next turn (while a plan update is in flight, once the show has
    /// taken it), from a moment just ahead of now (20 ms on the show thread), so show time
    /// stays continuous unless the control side is late by more than that lead: then a
    /// stepped `SetRate` or `Stop` jumps show time by the rate change times the lateness
    /// (eased commands start at the rate showing, so their error is tiny). A command holds
    /// until a plan update edits that clock's config rate (decision 9). On a clock that
    /// follows a live rate input it is accepted and takes effect once the input goes absent.
    ///
    /// # Errors
    /// Checked at once against the clocks the control side holds now:
    /// [`ClockError::NoSuchClock`] when there is no clock at path `clock` (while a plan update
    /// is in flight, its clocks); [`ClockError::Command`] when the rate or seconds is not a
    /// finite number. An accepted command can still be dropped, and logged
    /// (`clock_command_refused`, `clock_command_dropped`), when an update in flight removes
    /// the clock or is rolled back.
    pub fn clock(&self, clock: &str, command: ClockCommand) -> Result<(), ClockError> {
        self.clocks.check(clock, &command)?;
        self.shared
            .clock_commands
            .lock()
            .expect("clock commands lock")
            .push((clock.to_owned(), command));
        self.shared.wake.notify_one();
        Ok(())
    }

    /// Every clock of the running plan, as the show last published them (at most
    /// [`Show::STATS_INTERVAL`] seconds old while ticks run, and fresh after a plan update
    /// that changes the clocks), joined with the names, rates and commands the control side
    /// keeps for those clocks. The show never waits for a reader.
    pub fn clocks(&self) -> ClockReads {
        self.clocks.reads()
    }

    /// A watch that changes whenever [`RuntimeHandle::clocks`] has news: a command applied
    /// or held, an update's clocks taken or dropped, and every table the show publishes
    /// while a clock eases (up to the first table after the ease ends) or follows a live
    /// rate input. Its value is a counter; only that it changed means anything. It closes
    /// when the [`Runtime`] is dropped (a handle does not keep it open).
    pub fn clock_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.clocks.subscribe()
    }

    /// What this handle reads the clocks through.
    #[cfg(test)]
    pub(crate) fn clock_hub(&self) -> &Arc<ClockHub> {
        &self.clocks
    }

    /// Stop the run at the next tick boundary: every node is stopped and every resource closed.
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake.notify_one();
    }

    /// A copy of the per-node pull counts and errors, as the show last published them
    /// (at most [`Show::STATS_INTERVAL`] seconds old while ticks run). The show never waits
    /// for a reader: it publishes through a triple buffer.
    pub fn monitor(&self) -> NodeMonitor {
        self.stats().monitor
    }

    /// A copy of the tick latency, pull durations and dropped ticks, as for
    /// [`RuntimeHandle::monitor`].
    pub fn timing(&self) -> TimingStats {
        self.stats().timing
    }

    /// Both statistics, from the same moment.
    pub fn stats(&self) -> Stats {
        self.stats.lock().expect("stats lock").latest().0.clone()
    }

    /// Subscribe to what happens to the nodes from now on ([`NodeEvent`]: each node's state,
    /// its latest transition and its counts). Coalesced: every [`Runtime::EVENT_INTERVAL`]
    /// the control side sends one event for each node that changed, so a node failing every
    /// tick costs one message per interval. A receiver that falls more than 1024 events
    /// behind loses the oldest and is told how many (`RecvError::Lagged`); it can then read
    /// [`RuntimeHandle::node_states`] again. Subscribe first, then read the states, to miss
    /// nothing.
    pub fn events(&self) -> tokio::sync::broadcast::Receiver<NodeEvent> {
        self.ledger.subscribe()
    }

    /// Every node object's state now (those not yet freed that have started or tried to),
    /// as events with `coalesced` 0: what a client draws before the events that follow.
    pub fn node_states(&self) -> Vec<NodeEvent> {
        self.ledger.snapshot()
    }

    /// What each node of the running plan has cost and how it has failed ([`NodeMeasures`]),
    /// by id, as of now: read where it is measured, so nothing is copied until this is
    /// called. Every node is listed from the moment it is in the plan, at 0 if it was never
    /// pulled, and one whose start failed too.
    pub fn node_measures(&self) -> BTreeMap<Arc<str>, NodeMeasures> {
        self.ledger.measures()
    }

    /// The runtime's clock now: the clock [`RuntimeHandle::run_started_at`] and the
    /// statistics' times ([`TimingStats::sink_last_pull`]) are on.
    pub fn now(&self) -> f64 {
        self.clock.now()
    }

    /// When the scheduler last began running ticks, on the runtime's clock: once every node
    /// has started at the beginning of a run, and again when a plan update is swapped in
    /// (the new plan's ticks are due from then). 0.0 before the first run begins. Recorded
    /// by the control side when it hands the show the run or sees the swap done, so it may
    /// lead the show's own start by the time the show takes to begin.
    pub fn run_started_at(&self) -> f64 {
        f64::from_bits(self.shared.run_started_at.load(Ordering::SeqCst))
    }
}

/// Runs a plan until stopped.
///
/// Sinks declare their rates ([`Node::pull_rate`]). The scheduler works out when each is
/// due; at each tick the due sinks and what feeds them are pulled. Push sources write frames
/// from their own tasks; what a pushed output produced is published at the start of the
/// next tick.
pub struct Runtime {
    /// The show, here whenever it is not running on its own thread (always, outside
    /// [`Runtime::run`]).
    pub(crate) show: Option<Box<Show>>,
    /// The running plan, as the control side knows it (the show holds the same).
    plan: Arc<RunPlan>,
    /// Nodes a plan update added or restarted whose start failed: kept here, not pulled,
    /// and retried ([`Runtime::unstarted`]).
    pub(crate) unstarted: NodeMap,
    /// Nodes a plan update could not start, and when to try each again.
    pub start_retries: BTreeMap<String, StartRetry>,
    pub(crate) resources: Arc<ResourceRegistry>,
    clock: Arc<dyn Clock>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) hub: Arc<PushHub>,
    /// The show's bell, which nodes' mailboxes and queues mark ([`rasl_graph::mailbox`]).
    bell: Bell,
    /// Its relay, while no relay thread runs it: inline, it is called after each tick.
    relay: Option<Arc<BellRelay>>,
    /// The generation the show runs: [`Generation::START`], then each applied update's.
    generation: Generation,
    /// The newest generation the show reported settled, which the [`Updater`] reads.
    settled: tokio::sync::watch::Sender<Generation>,
    /// The thread running the relay while the show runs on its own thread.
    relay_thread: Option<std::thread::JoinHandle<()>>,
    stats: Arc<Mutex<MailboxReader<Stats>>>,
    /// Frames the show let go of, freed here ([`crate::trash`]).
    trash: TrashBin,
    mode: ShowMode,
    stop_after: Option<f64>,
    stop_at: Option<f64>,
    /// How many fades the show held after the last swap ([`crate::fade`]).
    fades_live: usize,
    /// The show clocks' rate curves and published schedules ([`crate::clocks`]).
    clocks: ClockControl,
    /// The monotonic time the run's tick time counts from (the scheduler's `t0`).
    t0: f64,
    /// Every node object made for this runtime, with its latest event and live tasks.
    pub(crate) ledger: Arc<Ledger>,
    /// When the ledger's events were last sent, on the runtime's clock.
    events_at: f64,
    /// Every bell this runtime gave its nodes, one per run (a run on the show thread closes
    /// its bell and makes the next), for the leak check to count the mailboxes left on them.
    /// The first also carries the trash's mailbox, which lives as long as the runtime.
    pub(crate) bells: Vec<Bell>,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("plan", &self.plan)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

/// An update between its steps, on the control side.
/// What the control side has asked of the show thread and not yet seen done.
#[derive(Default)]
struct Flight {
    update: Option<InFlight>,
    stop_sent: bool,
    /// Whether this side's last wait ended by running out, not by a wake-up.
    by_backstop: bool,
}

struct InFlight {
    done: oneshot::Sender<Answer>,
    started: std::time::Instant,
    /// What it changes and the generation it runs as, once its new nodes have started.
    report: Option<UpdateReport>,
}

impl Runtime {
    /// Set up to run `plan` with its node objects, exactly one for each node of the plan,
    /// and the one [`Updater`] that sends it plan updates.
    ///
    /// # Errors
    /// [`RuntimeError::Nodes`] if a node of the plan has no object, an object names no node
    /// of the plan, or a node has two; [`RuntimeError::Rate`] if a node declares a rate that
    /// is not a positive, finite number; [`RuntimeError::Clock`] if a show thread is asked
    /// for with a clock that is not real time.
    pub fn new(
        plan: RunPlan,
        nodes: impl IntoIterator<Item = (impl Into<Arc<str>>, Box<dyn Node>)>,
        options: RuntimeOptions,
    ) -> Result<(Self, Updater), RuntimeError> {
        let clock = options
            .clock
            .unwrap_or_else(|| Arc::new(SystemClock::new()));
        if matches!(options.show, ShowMode::Thread(_)) && !clock.realtime() {
            return Err(RuntimeError::Clock);
        }
        let nodes: Vec<(Arc<str>, Box<dyn Node>)> =
            nodes.into_iter().map(|(id, n)| (id.into(), n)).collect();
        NodeObjectsError::check(
            plan.node_order().iter().map(|id| &**id),
            nodes.iter().map(|(id, _)| &**id),
        )?;
        check_clocks(&plan.clocks, &plan.node_clocks)?;
        crate::clocks::check_clock_inputs(&plan.clocks, &plan.clock_inputs)?;
        for input in &plan.clock_inputs {
            if !plan.node_order().contains(&input.node) {
                let clock = &plan.clocks[input.clock.index() - 1].name;
                return Err(ClockError::InputNode {
                    clock: clock.to_string(),
                    node: input.node.to_string(),
                }
                .into());
            }
        }
        // The show's mailboxes (its clock table included) only mark their readers: the relay,
        // not the show, wakes them
        let (bell, relay) = Bell::relayed();
        let (clocks, show_clocks) =
            ClockControl::new(&bell, &plan.clocks, &plan.clock_inputs, options.transition);
        let hub = PushHub::new();
        let ledger = Ledger::with_clock(Arc::clone(&clock));
        let mut map = NodeMap::new();
        for (id, node) in nodes {
            let mut runtime = NodeRuntime::new(&id, node, &hub, &ledger);
            // Its clock's slot in the show's table, resolved once
            runtime.show_clock = plan.clock_of(&id);
            runtime.cell.set_in_show(true);
            map.insert(id, runtime);
        }
        let empty = NodeMap::new();
        let derived = derive(
            &plan,
            &Lookup {
                incoming: &[],
                nodes: &map,
                unstarted: &empty,
            },
        )?;
        let plan = Arc::new(plan);
        let mut pushes = PushIntake::new(Arc::clone(&hub));
        pushes.add(hub.take_new());
        let (trash, trash_bin) = trash(&bell);
        let mut executor = Executor::new(options.max_consecutive_errors, pushes, trash);
        // Every node has its statistics entry from the start, and so does every slot of the
        // statistics buffer (cloned from these below): a slot the control side frees late
        // never makes the show thread allocate to fill it
        executor
            .monitor
            .seed(plan.node_order().iter().map(|id| &**id));
        let resources = Arc::new(ResourceRegistry::with_clock(Arc::clone(&clock)));
        // Nobody waits on the statistics (they are read when asked for): an immediate bell
        // with no waiter costs the show one atomic operation
        let initial = Stats {
            monitor: executor.monitor.clone(),
            ..Stats::default()
        };
        let (stats_tx, stats_rx) = mailbox(initial, &Bell::immediate());
        let show = Show::new(
            Arc::clone(&plan),
            map,
            executor,
            derived,
            Arc::clone(&resources),
            Arc::clone(&clock),
            stats_tx,
            bell.clone(),
        );
        let mut show = show;
        show.executor.clocks = show_clocks;
        show.executor.clock_inputs = plan.clock_inputs.clone();
        let shared: Arc<Shared> = Arc::default();
        let (settled, settled_rx) = tokio::sync::watch::channel(Generation::START);
        let updater = Updater::new(Arc::clone(&shared), settled_rx);
        let runtime = Self {
            show: Some(Box::new(show)),
            plan,
            unstarted: NodeMap::new(),
            start_retries: BTreeMap::new(),
            resources,
            clock,
            shared,
            hub,
            bell: bell.clone(),
            relay: Some(Arc::new(relay)),
            relay_thread: None,
            generation: Generation::START,
            settled,
            stats: Arc::new(Mutex::new(stats_rx)),
            trash: trash_bin,
            mode: options.show,
            stop_after: None,
            stop_at: None,
            fades_live: 0,
            clocks,
            t0: 0.0,
            ledger,
            events_at: f64::NEG_INFINITY,
            bells: vec![bell],
        };
        Ok((runtime, updater))
    }

    /// Whether `shared` is this runtime's: its updater's check.
    pub(crate) fn is_updated_by(&self, shared: &Arc<Shared>) -> bool {
        Arc::ptr_eq(&self.shared, shared)
    }

    /// Write the timing report from the statistics the show thread publishes, if its
    /// interval has passed since `reported_at`. Returns when it was last written.
    fn report_timing(&self, reported_at: f64) -> f64 {
        let now = self.clock.now();
        let mut stats = self.stats.lock().expect("stats lock");
        let timing = &stats.latest().0.timing;
        if now - reported_at < timing.report_interval {
            return reported_at;
        }
        timing.report();
        now
    }

    /// Free the frames the show let go of. Returns how many.
    pub(crate) fn empty_trash(&mut self) -> usize {
        self.trash.empty()
    }

    fn show(&self) -> &Show {
        self.show.as_deref().expect("the show is here outside run")
    }

    pub(crate) fn show_mut(&mut self) -> &mut Show {
        self.show
            .as_deref_mut()
            .expect("the show is here outside run")
    }

    /// A handle for other tasks: clock commands, stopping, statistics.
    pub fn handle(&self) -> RuntimeHandle {
        RuntimeHandle {
            shared: Arc::clone(&self.shared),
            stats: Arc::clone(&self.stats),
            ledger: Arc::clone(&self.ledger),
            clock: Arc::clone(&self.clock),
            clocks: Arc::clone(self.clocks.hub()),
        }
    }

    /// How often, in clock seconds, the nodes' latest events go out to subscribers
    /// ([`RuntimeHandle::events`]).
    pub const EVENT_INTERVAL: f64 = 0.1;

    /// Subscribe to the nodes' events, as [`RuntimeHandle::events`].
    pub fn events(&self) -> tokio::sync::broadcast::Receiver<NodeEvent> {
        self.ledger.subscribe()
    }

    /// Send every node's latest event since the last time, now, without waiting for
    /// [`Runtime::EVENT_INTERVAL`]. A run does it by itself; this is for tests and tools
    /// that drive ticks themselves. Returns how many events went out.
    pub fn publish_events(&mut self) -> usize {
        self.events_at = self.clock.now();
        self.ledger.drain()
    }

    /// Send the nodes' latest events if [`Runtime::EVENT_INTERVAL`] has passed, and take the
    /// clock watch's turn.
    fn publish_events_due(&mut self) {
        self.apply_clock_commands();
        self.clocks.watch_due();
        if self.clock.now() - self.events_at >= Self::EVENT_INTERVAL {
            self.publish_events();
        }
    }

    /// Apply the clock commands sent through the handle, in order, and free the clock
    /// schedules the show has let go of. Control side.
    pub fn apply_clock_commands(&mut self) {
        let commands = std::mem::take(
            &mut *self
                .shared
                .clock_commands
                .lock()
                .expect("clock commands lock"),
        );
        for (name, command) in commands {
            if let Err(e) = self.clock_command(&name, command) {
                tracing::warn!(error = %e, "clock_command_refused");
            }
        }
        self.clocks.prune();
    }

    /// Apply one clock command now to the clock of the graph at path `name` (`""` the
    /// show's), from the wall time `tick.t` of this moment, as [`RuntimeHandle::clock`] does
    /// at the control side's next turn; for tools and tests that drive the runtime
    /// themselves.
    ///
    /// # Errors
    /// [`ClockError::NoSuchClock`] when the plan has no graph at path `name`;
    /// [`ClockError::Command`] when the command's rate or seconds is not a finite number.
    pub fn clock_command(&mut self, name: &str, command: ClockCommand) -> Result<(), ClockError> {
        let id = self
            .clocks
            .id(name)
            .ok_or_else(|| ClockError::NoSuchClock(name.to_owned()))?;
        if !command.is_valid() {
            return Err(ClockError::Command(name.to_owned()));
        }
        let now = self.wall_now();
        self.clocks.command(id, command, now);
        Ok(())
    }

    /// The wall clock now, as `tick.t` counts it (seconds since the scheduler started).
    fn wall_now(&self) -> f64 {
        (self.clock.now() - self.t0).max(0.0)
    }

    /// The show clocks' schedules the show runs on ([`ClockSet::at`] gives a clock's time):
    /// while a plan update's new clocks wait for the swap, still the ones they replace.
    pub fn clock_set(&self) -> Arc<crate::clocks::ClockSet> {
        Arc::clone(self.clocks.shown())
    }

    /// The plan now running. A plan update replaces it at a tick boundary.
    pub fn plan(&self) -> &RunPlan {
        &self.plan
    }

    /// The nodes that drive ticks, and each one's rate in Hz, in plan order.
    pub fn rate_drivers(&self) -> &Rates {
        &self.show().rate_drivers
    }

    /// The nodes nothing pulls (see [`crate::find_undriven`]).
    pub fn undriven(&self) -> &[String] {
        &self.show().undriven
    }

    /// Nodes a plan update added or restarted whose start failed, sorted. They are not
    /// pulled, and are retried at tick boundaries after 1, 2, 4 ... seconds (at most a
    /// minute apart) until one succeeds or a later update removes or replaces them.
    pub fn unstarted(&self) -> Vec<String> {
        self.show().unstarted().iter().cloned().collect()
    }

    /// A node object, by id, started or not.
    pub fn node(&self, id: &str) -> Option<&dyn Node> {
        self.node_runtime(id).map(|r| r.node.as_ref())
    }

    /// A node's runtime state, by id, started or not.
    pub fn node_runtime(&self, id: &str) -> Option<&NodeRuntime> {
        self.show().nodes.get(id).or_else(|| self.unstarted.get(id))
    }

    /// The pull machinery and the frames between nodes.
    pub fn executor(&self) -> &Executor {
        &self.show().executor
    }

    /// The pull machinery, to change.
    pub fn executor_mut(&mut self) -> &mut Executor {
        &mut self.show_mut().executor
    }

    /// When the scheduler started and last ticked.
    pub fn scheduler(&self) -> &Scheduler {
        &self.show().scheduler
    }

    /// Per-node pull counts and errors.
    pub fn monitor(&self) -> &NodeMonitor {
        &self.show().executor.monitor
    }

    /// Tick latency, pull durations and dropped ticks.
    pub fn timing(&self) -> &TimingStats {
        &self.show().executor.timing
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
        let now = self.clock.now();
        let (plan, resources, clock, hub, bell) = (
            Arc::clone(&self.plan),
            Arc::clone(&self.resources),
            Arc::clone(&self.clock),
            Arc::clone(&self.hub),
            self.bell.clone(),
        );
        let show = self.show_mut();
        show.scheduler.start(now);
        bind_ports(&plan, &mut show.nodes);
        for id in &plan.topological_order {
            if let Err(source) =
                start_node(&plan, &mut show.nodes, id, &resources, &clock, &hub, &bell).await
            {
                self.stop_nodes().await;
                if let Some(runtime) = self.show().nodes.get(id) {
                    runtime.record(NodeEventKind::StartFailed, 0);
                }
                return Err(RuntimeError::Start {
                    node: id.to_string(),
                    source,
                });
            }
        }
        // A node disabled in an earlier run stays disabled (as in Python): its state says so,
        // not the Started it was just given
        let show = self.show();
        for id in &show.executor.disabled {
            if let Some(runtime) = show.nodes.get(id.as_str()) {
                let streak = show
                    .executor
                    .monitor
                    .get_stats(id)
                    .map_or(0, |s| s.consecutive_failures);
                runtime.cell.restate(NodeEventKind::Disabled, streak);
            }
        }
        Ok(())
    }

    /// Stop every node, downstream first, then close every resource.
    ///
    /// No tick rings the bell meanwhile, and the show is here, not running: every write to
    /// a mailbox or queue is the control side's, so each wakes its reader at once
    /// ([`Bell::wake_at_once`]). A node whose stop writes to its I/O task and waits for it is
    /// woken by that write.
    pub async fn stop_nodes(&mut self) {
        let plan = Arc::clone(&self.plan);
        let _at_once = self.bell.wake_at_once();
        stop_all(&plan, &mut self.show_mut().nodes).await;
        self.resources.close_all().await;
        let resources = Arc::clone(&self.resources);
        self.show_mut().release_end_ticks(&resources);
    }

    /// After a run on the show thread: stop the relay thread, and make a fresh bell for the
    /// next run (a closed bell stays closed).
    async fn end_relay_thread(&mut self) {
        let Some(thread) = self.relay_thread.take() else {
            return;
        };
        self.bell.close();
        if tokio::task::spawn_blocking(move || thread.join())
            .await
            .is_err()
        {
            tracing::error!("bell_relay_join_failed");
        }
        let (bell, relay) = Bell::relayed();
        if let Some(show) = self.show.as_mut() {
            show.bell = bell.clone();
        }
        // Keep the first (it carries the trash's mailbox) and any with a mailbox still alive
        // (a leak the check should see); a bell with none can be let go
        let mut first = true;
        self.bells
            .retain(|b| std::mem::take(&mut first) || b.live_mailboxes() > 0);
        self.bells.push(bell.clone());
        self.bell = bell;
        self.relay = Some(Arc::new(relay));
    }

    /// Wake the readers of the mailboxes and queues the last tick's pulls wrote. Inline,
    /// [`Runtime::tick`] does it after each tick; on the show thread a relay thread does.
    pub fn wake_marked(&self) {
        if let Some(relay) = &self.relay {
            relay.wake_marked();
        }
    }

    /// Start every node and run ticks until stopped ([`RuntimeHandle::stop`] or
    /// [`Runtime::stop_after`]), applying plan updates between ticks; then stop every node
    /// and close every resource.
    ///
    /// # Errors
    /// If a node fails to start when the run begins, or the show thread cannot start or
    /// panics (its nodes are then lost unstopped; the resources are still closed);
    /// [`RuntimeError::Observer`], before anything starts, if an executor observer is set
    /// for a show thread.
    pub async fn run(&mut self) -> Result<(), RuntimeError> {
        if matches!(self.mode, ShowMode::Thread(_)) && self.show().executor.observer.is_some() {
            return Err(RuntimeError::Observer);
        }
        if let Err(e) = self.start_nodes().await {
            // The failed start and the stops that undid the others go out all the same
            self.publish_events();
            return Err(e);
        }
        self.stop_at = self.stop_after.map(|s| self.show().scheduler.t0 + s);
        self.t0 = self.show().scheduler.t0;
        self.shared.mark_run_started(self.clock.now());
        self.clocks.lead = match self.mode {
            ShowMode::Inline => 0.0,
            ShowMode::Thread(_) => CLOCK_LEAD,
        };
        let ran = match self.mode.clone() {
            ShowMode::Inline => {
                self.run_inline().await;
                Ok(())
            }
            ShowMode::Thread(options) => self.run_thread(options).await,
        };
        // An update that was still waiting is dropped: its receiver fails
        drop(self.shared.pending.lock().expect("pending lock").take());
        if self.show.is_some() {
            self.stop_nodes().await;
        } else {
            self.resources.close_all().await;
        }
        self.end_relay_thread().await;
        // The nodes' last events (their stops) go out before the run returns
        self.publish_events();
        // A run stops once; a later run starts afresh
        self.shared.stop.store(false, Ordering::SeqCst);
        ran
    }

    /// The show inline: ticks on this task, sleeping on the runtime's clock.
    async fn run_inline(&mut self) {
        let mut resume = false;
        loop {
            self.show().warn_undriven();
            if self.shared.stopping() {
                break;
            }
            if self.rate_drivers().is_empty() {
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
    }

    /// Run ticks inline until a stop or a plan update is asked for, at a tick boundary.
    async fn run_ticks(&mut self, resume: bool) {
        let mut due = self.show_mut().due_times(resume);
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
            if !self.start_retries.is_empty() {
                self.retry_starts().await;
            }
            self.show_mut().tick_due(target, &sinks, &mut due);
            self.forward_settled();
            self.wake_marked();
            self.empty_trash();
            self.publish_events_due();
        }
    }

    /// With no rate driver nothing ticks: wait for a plan update or a stop, retrying the
    /// starts that fall due meanwhile.
    async fn idle(&mut self) {
        loop {
            if self.should_stop() {
                return;
            }
            let wake_at = self
                .next_retry_at()
                .min(self.stop_at.unwrap_or(f64::INFINITY));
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
            self.publish_events_due();
        }
    }

    fn next_retry_at(&self) -> f64 {
        self.start_retries
            .values()
            .map(|r| r.due_at)
            .fold(f64::INFINITY, f64::min)
    }

    /// The show on its own thread; this task is the control side until the show stops.
    async fn run_thread(&mut self, options: ShowThreadOptions) -> Result<(), RuntimeError> {
        let mut show = self.show.take().expect("the show is here before run");
        show.warn_undriven();
        // The timing report allocates: written here, from the statistics
        show.on_own_thread();
        let mut reported_at = self.clock.now();
        // The relay wakes, at normal priority, the readers the show's pulls marked; the show
        // only rings it once a tick
        let relay = self.relay.take().and_then(|r| Arc::try_unwrap(r).ok());
        if let Some(relay) = relay {
            let started = std::thread::Builder::new()
                .name("rasl-bell".into())
                .spawn(move || relay.run());
            match started {
                Ok(thread) => self.relay_thread = Some(thread),
                Err(e) => tracing::error!(error = %e, "bell_relay_not_started"),
            }
        }
        let (mut cmds, cmd_rx) = rtrb::RingBuffer::<Cmd>::new(8);
        let (ret_tx, mut rets) = rtrb::RingBuffer::<Ret>::new(8);
        let stop_at = self.stop_at;
        // A reply wakes this side through the show's bell, so the show takes no lock: the
        // relay thread does the waking
        let (replied, mut replies_seen) = mailbox(0u64, &self.bell);
        // So does each clock table the show publishes: the clock watch's turn follows it
        let (published, mut tables_seen) = mailbox(0u64, &self.bell);
        drop(show.executor.clocks.signal_publishes(Some(published)));
        // The show thread logs into rings the control side drains (crate::events)
        let (subscriber, mut events) = event_rings(tracing::level_filters::LevelFilter::current());
        let thread = std::thread::Builder::new()
            .name(crate::show::SHOW_THREAD_NAME.into())
            .spawn(move || {
                let _logging = tracing::subscriber::set_default(subscriber);
                show.run_thread(cmd_rx, ret_tx, &options, stop_at, replied)
            })
            .map_err(|e| RuntimeError::ShowThread(e.to_string()))?;
        let show_thread = thread.thread().clone();
        // A command the queue has no room for waits here, in order, and goes when the show
        // has taken some: none is ever dropped
        let mut queued: VecDeque<Cmd> = VecDeque::new();
        let mut flight = Flight::default();
        while !thread.is_finished() {
            events.drain();
            self.publish_events_due();
            self.trash.empty();
            reported_at = self.report_timing(reported_at);
            while let Ok(ret) = rets.pop() {
                self.on_return(ret, &mut flight, &mut queued).await;
            }
            if self.shared.stopping() && !flight.stop_sent {
                queued.push_back(Cmd::Stop);
                flight.stop_sent = true;
            }
            if !flight.stop_sent && flight.update.is_none() {
                if let Some((update, done)) = self.take_pending() {
                    let in_flight = InFlight {
                        done,
                        started: std::time::Instant::now(),
                        report: None,
                    };
                    match crate::prepare::check(&self.plan, update) {
                        Ok(checked) => {
                            let unstarted = std::mem::take(&mut self.unstarted);
                            queued.push_back(Cmd::Prepare(Box::new(checked), unstarted));
                            flight.update = Some(in_flight);
                        }
                        Err(why) => self.finish_update(in_flight, Err(why)),
                    }
                } else if self.clock.now() >= self.next_retry_at() {
                    let started = self.retry_due().await;
                    if !started.is_empty() {
                        queued.push_back(Cmd::Attach(started));
                    }
                }
            }
            while let Some(cmd) = queued.pop_front() {
                if let Err(rtrb::PushError::Full(cmd)) = cmds.push(cmd) {
                    queued.push_front(cmd);
                    break;
                }
            }
            // Also lets the show send a reply it held while this side's queue was full
            show_thread.unpark();
            // Woken by a request, a reply, or the next retry; the poll is only a backstop
            let retry_in = (self.next_retry_at() - self.clock.now())
                .clamp(0.0, self.shared.control_poll().as_secs_f64());
            let wait = if queued.is_empty() {
                Duration::from_secs_f64(retry_in)
            } else {
                QUEUED_RETRY
            };
            // Biased, so a reply that is in when the wait runs out counts as waking this side
            flight.by_backstop = false;
            tokio::select! {
                biased;
                () = self.shared.wake.notified() => {}
                _ = replies_seen.next() => {}
                _ = tables_seen.next() => {}
                () = self.trash.half_full() => {}
                () = tokio::time::sleep(wait) => flight.by_backstop = true,
            }
        }
        let joined = tokio::task::spawn_blocking(move || thread.join())
            .await
            .map_err(|e| RuntimeError::ShowThread(e.to_string()))?;
        events.drain();
        self.trash.empty();
        match joined {
            Ok(ShowExit {
                mut show,
                held,
                panic,
            }) => {
                // Its reader goes with this run; the next run on the show thread sets its own
                drop(show.executor.clocks.signal_publishes(None));
                // The show's last replies: a swap it made before the stop still retires
                // the old nodes, and an update it prepared is dropped unapplied
                flight.stop_sent = true;
                while let Ok(ret) = rets.pop() {
                    self.on_return(ret, &mut flight, &mut queued).await;
                }
                for ret in held {
                    self.on_return(ret, &mut flight, &mut queued).await;
                }
                // Commands the show never took: the nodes started for them are stopped
                // here, and the plan is the one the show ran
                for cmd in queued {
                    let nodes = match cmd {
                        Cmd::Attach(nodes) => nodes,
                        Cmd::Swap(swap) => swap.started.into_iter().collect(),
                        Cmd::Prepare(_, unstarted) => {
                            self.unstarted = unstarted;
                            continue;
                        }
                        Cmd::Stop => continue,
                    };
                    self.retire(Retired {
                        nodes,
                        slots: Vec::new(),
                        spent: None,
                        fades_live: None,
                    })
                    .await;
                }
                self.plan = Arc::clone(&show.plan);
                // An update the show never swapped in is over: the clocks are the ones the
                // show stopped on, and commands flow again
                self.clocks.end_run(
                    show.executor.clocks.clock_epoch(),
                    self.wall_now(),
                    self.generation,
                );
                show.reports = true;
                self.show = Some(Box::new(show));
                // A settled reply the show could not send before it stopped
                self.forward_settled();
                match panic {
                    None => Ok(()),
                    Some(message) => Err(RuntimeError::ShowThread(format!("panicked: {message}"))),
                }
            }
            Err(panic) => Err(RuntimeError::ShowThread(format!(
                "panicked: {}",
                crate::panic::panic_message(&*panic)
            ))),
        }
    }

    /// Act on one reply from the show thread.
    async fn on_return(&mut self, ret: Ret, flight: &mut Flight, queued: &mut VecDeque<Cmd>) {
        match ret {
            Ret::Prepared(outcome) => match *outcome {
                PrepareOutcome::Refused {
                    unstarted,
                    checked,
                    why,
                } => {
                    self.unstarted = unstarted;
                    drop(checked);
                    if let Some(update) = flight.update.take() {
                        self.finish_update(update, Err(why));
                    }
                }
                PrepareOutcome::Ready(prepared) if flight.stop_sent => {
                    // The run stops first: the update is dropped unapplied
                    self.unstarted = prepared.unstarted;
                    flight.update = None;
                }
                PrepareOutcome::Ready(prepared) => {
                    let (swap, report) = self.start_incoming(*prepared).await;
                    if let Some(update) = flight.update.as_mut() {
                        update.report = Some(report);
                    }
                    queued.push_back(Cmd::Swap(Box::new(swap)));
                }
            },
            Ret::Retired(retired) => {
                self.shared.mark_run_started(self.clock.now());
                // The show took the swap, and its clocks: the update's rate edits and the
                // commands held for it go now
                let generation = flight
                    .update
                    .as_ref()
                    .and_then(|u| u.report.as_ref())
                    .map_or(self.generation, |r| r.generation);
                self.clocks.commit(self.wall_now(), generation);
                self.apply_clock_commands();
                self.retire(*retired).await;
                if let Some(update) = flight.update.take() {
                    self.finish_update(update, Ok(()));
                }
            }
            Ret::Detached(nodes) => {
                self.retire(Retired {
                    nodes,
                    slots: Vec::new(),
                    spent: None,
                    fades_live: None,
                })
                .await;
            }
            Ret::Reached => self.shared.stop.store(true, Ordering::SeqCst),
            Ret::Settled(generation) => {
                #[cfg(test)]
                if flight.by_backstop {
                    self.shared
                        .settled_by_backstop
                        .fetch_add(1, Ordering::SeqCst);
                }
                self.publish_settled(generation);
            }
        }
    }

    /// Tell the [`Updater`] the show reported `generation` settled (never going back).
    fn publish_settled(&self, generation: Generation) {
        self.settled.send_if_modified(|last| {
            let newer = generation > *last;
            if newer {
                *last = generation;
            }
            newer
        });
    }

    /// Inline, or after the show thread stopped: pass on the settled reply the show has
    /// ready, if any.
    fn forward_settled(&mut self) {
        if let Some(generation) = self.show.as_mut().and_then(|show| show.settle.take_reply()) {
            self.publish_settled(generation);
        }
    }

    fn take_pending(&self) -> Option<(PlanUpdate, oneshot::Sender<Answer>)> {
        self.shared.pending.lock().expect("pending lock").take()
    }

    /// Swap in the waiting plan, inline. Runs between ticks, never during one.
    pub(crate) async fn apply_pending_update(&mut self) {
        let Some((update, done)) = self.take_pending() else {
            return;
        };
        let mut flight = InFlight {
            done,
            started: std::time::Instant::now(),
            report: None,
        };
        let checked = match crate::prepare::check(&self.plan, update) {
            Ok(checked) => checked,
            Err(why) => {
                self.finish_update(flight, Err(why));
                return;
            }
        };
        let unstarted = std::mem::take(&mut self.unstarted);
        let outcome = self.show().prepare(checked, unstarted);
        let result = match outcome {
            PrepareOutcome::Refused { unstarted, why, .. } => {
                self.unstarted = unstarted;
                Err(why)
            }
            PrepareOutcome::Ready(prepared) => {
                let (swap, report) = self.start_incoming(*prepared).await;
                let generation = report.generation;
                flight.report = Some(report);
                let retired = self.show_mut().swap(swap);
                self.shared.mark_run_started(self.clock.now());
                self.clocks.commit(self.wall_now(), generation);
                self.retire(retired).await;
                Ok(())
            }
        };
        self.finish_update(flight, result);
        // A plan with no rate driver settles at the swap
        self.forward_settled();
    }

    /// Answer the update in flight: applied (`Ok`: the show runs its generation now) or
    /// refused.
    fn finish_update(&mut self, flight: InFlight, result: Result<(), UpdateRefused>) {
        let answer = match (result, flight.report) {
            (Err(e), _) => {
                tracing::error!(error = %e, "plan_update_failed");
                Err(e)
            }
            (Ok(()), Some(report)) => {
                let s = &report.summary;
                tracing::info!(
                    added = ?s.added,
                    removed = ?s.removed,
                    restarted = ?s.restarted,
                    updated = ?s.updated_in_place,
                    rerouted = ?s.rerouted,
                    generation = report.generation.0,
                    duration_ms = flight.started.elapsed().as_secs_f64() * 1000.0,
                    "plan_updated"
                );
                self.generation = report.generation;
                Ok(report)
            }
            (Ok(()), None) => {
                debug_assert!(false, "an applied update has its report");
                return;
            }
        };
        let _ = flight.done.send(answer);
    }

    /// Step 3 of a plan update, while the old plan runs on: build and start the new nodes,
    /// and give the unstarted nodes their new settings.
    async fn start_incoming(&mut self, prepared: Prepared) -> (Swap, UpdateReport) {
        let Prepared {
            mut update,
            commits,
            fades,
            derived,
            mut unstarted,
        } = prepared;
        let fades = Fades::new(update.transition, fades, self.fades_live, &update.plan);
        // Updates are one at a time: the next number, which the show runs from the swap on
        let generation = self.generation.next();
        let mut clock_edits = false;
        // New show clocks are worked out now, from the clocks as commands have left them,
        // and published under a new generation that the show takes at the swap; kept clocks
        // change only once it has (their rate edits, and commands meanwhile, wait for the
        // commit), so the swap may come however late
        // A new transition reaches the show with the clocks too: it is how long a live
        // clock's release lasts
        let clocks = (update.plan.clocks != self.plan.clocks
            || update.plan.clock_inputs != self.plan.clock_inputs
            || (!update.plan.clock_inputs.is_empty()
                && update.transition.max(0.0) != self.clocks.release()))
        .then(|| {
            let at = self.wall_now() + self.clocks.lead();
            let next = self.clocks.reconfigure(
                &update.plan.clocks,
                &update.plan.clock_inputs,
                update.transition,
                at,
            );
            clock_edits = next.edits_rates();
            self.clocks
                .install(next, &update.plan.clock_inputs, &self.bell)
        });
        let plan = Arc::new(std::mem::take(&mut update.plan));
        let stopping: Vec<Arc<str>> = update
            .removed
            .iter()
            .chain(&update.restarted)
            .cloned()
            .collect();
        // A node that goes away, or is replaced, stops being retried
        let mut gone_slots = Vec::new();
        unstarted.retain(|id, runtime| {
            let keep = !stopping.contains(id) && plan.contains(id);
            if !keep {
                gone_slots.extend(runtime.push_slots());
                runtime.free_push_slots(&self.hub);
            }
            keep
        });
        self.start_retries
            .retain(|id, _| !stopping.iter().any(|s| &**s == id) && plan.contains(id));

        // Unstarted nodes take their new settings now, at once (they have shown nothing to
        // ease from); running ones at the swap, over the update's transition
        let updated: Vec<Arc<str>> = commits.iter().map(|(id, _, _)| Arc::clone(id)).collect();
        let mut running = Vec::new();
        for (id, base, own) in commits {
            match unstarted.get_mut(&id) {
                Some(runtime) => {
                    match catch(|| commit_update(runtime.node.as_mut(), &base, own, 0.0)) {
                        Ok(()) => runtime.record(NodeEventKind::UpdateApplied, 0),
                        Err(message) => {
                            runtime.record(NodeEventKind::UpdateFailed, 0);
                            tracing::error!(node_id = %id, error = %panicked(&message), "node_update_failed");
                        }
                    }
                    if let Some(retry) = self.start_retries.get_mut(&*id) {
                        retry.due_at = 0.0; // new settings: try again at the next tick
                    }
                }
                None => running.push((id, base, own)),
            }
        }

        // Make before break: the new nodes start while the old ones still run
        let mut incoming = NodeMap::new();
        for (id, node) in std::mem::take(&mut update.nodes) {
            let runtime = NodeRuntime::new(&id, node, &self.hub, &self.ledger);
            incoming.insert(id, runtime);
        }
        bind_ports(&plan, &mut incoming);
        let now = self.clock.now();
        let mut failed = Vec::new();
        for id in &plan.topological_order {
            if incoming.contains_key(id) && !self.try_start(&plan, &mut incoming, id, true).await {
                let runtime = incoming.remove(id).expect("checked");
                unstarted.insert(Arc::clone(id), runtime);
                failed.push(Arc::clone(id));
                self.start_retries.insert(
                    id.to_string(),
                    StartRetry {
                        failures: 1,
                        due_at: now + start_retry_delay(1),
                    },
                );
            }
        }
        self.unstarted = unstarted;
        self.plan = Arc::clone(&plan);
        let summary = UpdateSummary {
            added: update.added,
            removed: update.removed,
            restarted: update.restarted,
            updated_in_place: update.updated.into_iter().map(|u| u.id).collect(),
            rerouted: update.rerouted,
            fade_seconds: update.transition,
        };
        let report = UpdateReport {
            generation,
            summary,
        };
        let swap = Swap {
            plan,
            started: incoming,
            failed,
            stopping,
            commits: running,
            transition: update.transition,
            updated,
            derived,
            gone_slots,
            // Taken after the new nodes started: pushes from their start on are kept
            new_slots: self.hub.take_new(),
            fades,
            clocks,
            generation,
            clock_edits,
        };
        (swap, report)
    }

    /// After a swap: stop the nodes it took out, downstream first, and free them here.
    async fn retire(&mut self, retired: Retired) {
        if let Some(live) = retired.fades_live {
            self.fades_live = live;
        }
        drop(retired.slots);
        drop(retired.spent);
        for (id, runtime) in retired.nodes {
            let mut one = NodeMap::new();
            runtime.free_push_slots(&self.hub);
            if runtime.started() {
                one.insert(Arc::clone(&id), runtime);
                stop_node(&mut one, &id).await;
            }
            drop(one);
        }
    }

    /// Start a node of `nodes`; on failure stop what it started and log it.
    async fn try_start(
        &self,
        plan: &RunPlan,
        nodes: &mut NodeMap,
        id: &Arc<str>,
        first: bool,
    ) -> bool {
        let started = start_node(
            plan,
            nodes,
            id,
            &self.resources,
            &self.clock,
            &self.hub,
            &self.bell,
        )
        .await;
        match started {
            Ok(()) => true,
            Err(e) => {
                // Release what the half-started node acquired before the next attempt
                stop_node(nodes, id).await;
                if let Some(runtime) = nodes.get(&**id) {
                    runtime.record(NodeEventKind::StartFailed, 0);
                }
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

    /// Try again to start each node whose retry is due; return the ones that started, to
    /// join the show.
    async fn retry_due(&mut self) -> Vec<(Arc<str>, NodeRuntime)> {
        let now = self.clock.now();
        let due: Vec<(String, StartRetry)> = self
            .start_retries
            .iter()
            .filter(|(_, r)| now >= r.due_at)
            .map(|(id, r)| (id.clone(), *r))
            .collect();
        if due.is_empty() {
            return Vec::new();
        }
        let plan = Arc::clone(&self.plan);
        let mut unstarted = std::mem::take(&mut self.unstarted);
        // The plan may have changed since the node was bound
        bind_ports(&plan, &mut unstarted);
        let mut started = Vec::new();
        for (id, retry) in due {
            let arc: Arc<str> = id.as_str().into();
            if self.try_start(&plan, &mut unstarted, &arc, false).await {
                self.start_retries.remove(&id);
                tracing::info!(node_id = %id, failures = retry.failures, "node_started_after_retry");
                if let Some(runtime) = unstarted.remove(&*arc) {
                    started.push((arc, runtime));
                }
            } else if let Some(r) = self.start_retries.get_mut(&id) {
                r.failed(now);
            }
        }
        self.unstarted = unstarted;
        started
    }

    /// Inline: retry the starts that are due, and swap in the ones that start.
    async fn retry_starts(&mut self) {
        for (id, runtime) in self.retry_due().await {
            if let Some(detached) = self.show_mut().attach(id, runtime) {
                self.retire(Retired {
                    nodes: vec![detached],
                    slots: Vec::new(),
                    spent: None,
                    fades_live: None,
                })
                .await;
            }
        }
    }

    /// One tick, inline: retry starts that are due, pull each due sink and what feeds it,
    /// then let the shared resources finish the tick.
    pub async fn tick<S: AsRef<str>>(&mut self, tick: &TickContext, sinks: &[S]) {
        if !self.start_retries.is_empty() {
            self.retry_starts().await;
        }
        self.show_mut().tick(tick, sinks);
        self.forward_settled();
        self.wake_marked();
        self.publish_events_due();
    }

    /// Run the tick due at `target` for `sinks` as the show thread runs it: its lateness
    /// and statistics recorded, the nodes pulled, the due times moved on, with the timing
    /// report left to the control side (as on its own thread). Nothing of the control side
    /// runs: follow it with [`Runtime::control_turn`]. For tools that measure the show
    /// thread's own work tick by tick (the steady-state allocation check).
    pub fn tick_as_show_thread(&mut self, target: f64, sinks: &[String], due: &mut DueTimes) {
        let show = self.show_mut();
        show.on_own_thread();
        show.tick_due(target, sinks, due);
    }

    /// The control side's turn after a tick: pass on a settled reply, wake the readers the
    /// tick marked and send the node events due ([`Runtime::tick`] does all three).
    pub fn control_turn(&mut self) {
        self.forward_settled();
        self.wake_marked();
        self.publish_events_due();
    }

    /// Start a tick by hand: publish what pushed outputs produced since the last tick. For
    /// tests and tools that drive ticks themselves; [`Runtime::tick`] does it too.
    pub fn begin_tick(&mut self) {
        let show = self.show_mut();
        let now = show.clock.now();
        show.executor.begin_tick(&mut show.nodes, now);
    }

    pub(crate) fn nodes_mut(&mut self) -> &mut NodeMap {
        &mut self.show_mut().nodes
    }
}

/// The longest the control side waits without looking at the show thread: a backstop, since
/// every reply wakes it.
/// Wall seconds ahead of now that a clock command takes effect when the show runs on its
/// own thread, so it holds the new schedule before that moment ([`crate::clocks`]).
const CLOCK_LEAD: f64 = 0.02;

const CONTROL_POLL: Duration = Duration::from_millis(100);

/// While commands wait for room in the show's queue, the control side looks again this
/// often.
const QUEUED_RETRY: Duration = Duration::from_millis(1);

impl Runtime {
    /// A runtime that runs `plan` only when ticked by hand ([`crate::Ticker`]), for the
    /// editor's preview: the show inline ([`ShowMode::Inline`]) on a [`crate::SimClock`] of
    /// its own at 0, and no node disabled for failing.
    ///
    /// Shares nothing with any other runtime: its own nodes (`nodes`), clocks, resources and
    /// statistics. Touches no process-wide state: not tokio's clock (the parity tracer pauses
    /// it; this never does), no real-time setting, no socket of its own.
    ///
    /// # Errors
    /// [`RuntimeError`] if a node declares a rate that is not a positive, finite number, or
    /// the plan and its node objects do not match.
    /// Its updater is dropped: preview never reloads.
    pub fn headless(plan: RunPlan, nodes: Vec<crate::NamedNode>) -> Result<Runtime, RuntimeError> {
        let options = RuntimeOptions {
            max_consecutive_errors: None,
            clock: Some(Arc::new(crate::SimClock::new())),
            show: ShowMode::Inline,
            // Preview never reloads, and a clock with a live input is not seekable, so
            // nothing here ever eases back.
            transition: 0.0,
        };
        Runtime::new(plan, nodes, options).map(|(runtime, _updater)| runtime)
    }
}

/// Dropping the runtime closes its updater: the update waiting, if any, is answered
/// `Stopped` (its sender dropped), and every later one at once.
impl Drop for Runtime {
    fn drop(&mut self) {
        let mut pending = self
            .shared
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.shared.closed.store(true, Ordering::SeqCst);
        drop(pending.take());
    }
}
