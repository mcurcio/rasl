//! The show side of the runtime: the nodes, the plan they run and the ticks.
//!
//! [`Show`] owns everything a tick touches: the node objects, the [`Executor`] with its
//! frames and statistics, the scheduler's state and the running plan. Nothing else holds
//! them (owner, 2026-12-17: "the core show thread should be hard real-time and sequestered
//! from every other interaction via the appropriate double-buffering-esque techniques").
//!
//! In the steady state a tick takes no lock, makes no system call but its sleep and the
//! bell's once-a-tick wake of the relay, and allocates and frees nothing (checked by
//! `alloc_check.rs` with a counting allocator). Pushed frames arrive through one triple
//! buffer per slot ([`crate::push`]), end-of-tick hooks through a republished list
//! ([`crate::resources`]), statistics and the clock table leave through triple buffers, log
//! events through preallocated rings (`events.rs`). What still allocates on the show thread is listed in
//! bead rasl-s7a: a reload's derive and swap, a failing pull's message, a node's first
//! appearance in the statistics. It is firm real time, not hard: Linux without
//! `PREEMPT_RT` gives no bound on a wake-up, and the thread sleeps with
//! `std::thread::park_timeout` then spins ([`ShowThreadOptions::spin`]).
//!
//! It runs either on its own thread ([`ShowMode::Thread`], [`Show::run_thread`]), talking
//! to the control side ([`crate::Runtime`], on tokio) only through two single-producer
//! queues and lock-free buffers, or inline on the control task ([`ShowMode::Inline`]), for
//! simulated time and hand-driven ticks. Both run the same steps in the same order.
//!
//! A plan update is made before it is broken:
//!
//! 1. The control side checks the update's node objects against its plan and prepares every
//!    changed setting against the node's current ones (`crate::prepare`), off the show.
//! 2. [`Show::prepare`]: at a tick boundary, each node taking settings in place checks them
//!    against its state (`Node::check_update`), and the new rates and routing are worked
//!    out (rasl-s7d: this last part still needs the live nodes); nothing changes yet.
//! 3. The control side builds and starts the new nodes while the old plan runs on.
//! 4. [`Show::swap`]: at a tick boundary, the new plan, the new nodes and the in-place
//!    settings go in at once; the old nodes, plan and routing go back to the control side
//!    ([`Retired`]), which stops and frees them.
//! 5. After the swap and after each tick, [`crate::settle`] judges whether the update has
//!    finished easing; its reply, [`Ret::Settled`], follows the swap's.

use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use rasl_graph::mailbox::{Bell, Mailbox};
use rasl_graph::{commit_update, BaseUpdate, Node, TickContext};

use crate::clock::Clock;
use crate::diagnostics::{push_sample, TimingStats};
use crate::executor::{panicked, Executor, Routing};
use crate::fade::{fill_shapes, FadeTarget, Fades, SpentFades};
use crate::ledger::NodeEventKind;
use crate::lifecycle::{bind_ports, NodeMap, NodeRuntime};
use crate::monitor::NodeMonitor;
use crate::panic::catch;
use crate::plan::{PlanUpdate, RunPlan};
use crate::push::{NewSlot, SlotEnd};
use crate::resources::{EndTicks, ResourceRegistry};
use crate::runtime::UpdateRefused;
use crate::scheduler::Scheduler;
use crate::settle::{Eases, Settle};
use crate::timing::{
    find_rate_drivers, find_undriven, find_unheard, DueSinks, DueTimes, NodeSet, RateError, Rates,
    Unheard,
};
use crate::update::Generation;

/// Where the show runs.
#[derive(Debug, Clone)]
pub enum ShowMode {
    /// On a dedicated thread, timed on the system's monotonic clock. Needs a real-time
    /// clock ([`Clock::realtime`]). The default.
    Thread(ShowThreadOptions),
    /// On the task that calls [`crate::Runtime::run`], sleeping on the runtime's clock:
    /// for simulated time ([`crate::SimClock`], tokio's paused clock) and tests.
    Inline,
}

impl Default for ShowMode {
    fn default() -> Self {
        Self::Thread(ShowThreadOptions::default())
    }
}

/// How the show thread is set up. Every real-time setting is opt-in, and one the process
/// may not use is logged once and skipped: the thread then runs at normal priority.
#[derive(Debug, Clone)]
pub struct ShowThreadOptions {
    /// A sleep wakes this long before the tick and waits out the rest spinning: the
    /// kernel's wake-up is late by tens of microseconds.
    pub spin: Duration,
    /// Run under `SCHED_FIFO` at this priority (1 to 99). Needs `CAP_SYS_NICE` or an
    /// `RLIMIT_RTPRIO` that allows it.
    pub fifo_priority: Option<u8>,
    /// Pin the thread to this CPU.
    pub cpu: Option<usize>,
    /// Lock the process's memory (`mlockall`), so a tick never waits on a page fault.
    pub lock_memory: bool,
}

impl Default for ShowThreadOptions {
    fn default() -> Self {
        Self {
            spin: Duration::from_micros(100),
            fifo_priority: None,
            cpu: None,
            lock_memory: false,
        }
    }
}

/// What the control side may read of the show while it runs: copies taken now and then
/// ([`Show::STATS_INTERVAL`]), through a triple buffer. The show's clock table goes out at
/// the same interval through a triple buffer of its own ([`crate::ClockReads`]), sized for
/// the plan's clocks and replaced with them at a swap.
#[derive(Debug, Clone, Default)]
pub struct Stats {
    /// Per-node pull counts and errors.
    pub monitor: NodeMonitor,
    /// Tick latency, pull durations and dropped ticks.
    pub timing: TimingStats,
    /// The real-time escape hatches, counted: each is work or data the show thread could
    /// not do or keep without blocking, allocating or freeing.
    pub counters: Counters,
}

/// How often the show thread fell back from its real-time path, since the runtime was made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    /// Pushes that replaced a frame before the show took it (latest wins).
    pub pushes_superseded: u64,
    /// Tick starts that left pushes for the next one, because a batch was being written.
    pub pushes_deferred: u64,
    /// Output and input-program buffers allocated because a reader still held every spare
    /// one. Counts what a plan update took out too: the count never falls.
    pub buffer_fallbacks: u64,
    /// Frames the show freed itself because the queue that takes them to the control side
    /// was full ([`crate::trash`]).
    pub frames_freed_on_show: u64,
    /// Reload crossfades cut at a swap because the show's list of fades had no room for
    /// them (sized on the control side from the fades it last knew of).
    pub fades_cut_for_room: u64,
    /// The jitter buffers on pushed outputs ([`crate::jitter`]), summed.
    pub jitter: crate::jitter::JitterCounts,
}

/// Settings a running node takes in place: its id, base settings and own settings.
pub(crate) type Commit = (Arc<str>, BaseUpdate, Box<dyn std::any::Any + Send>);

/// Rates and routing worked out for a plan.
pub(crate) struct Derived {
    pub(crate) drivers: Rates,
    pub(crate) undriven: Vec<String>,
    /// The listener inputs whose source nothing runs ([`find_unheard`]).
    pub(crate) unheard: Vec<Unheard>,
    pub(crate) routing: Routing,
}

/// An update the show checked: ready to start.
pub(crate) struct Prepared {
    pub(crate) update: PlanUpdate,
    /// Settings the running nodes take in place, applied at the swap.
    pub(crate) commits: Vec<Commit>,
    /// The sink inputs the update changes, with the shape of the frame each holds.
    pub(crate) fades: Vec<FadeTarget>,
    pub(crate) derived: Derived,
    /// The control side's unstarted nodes, lent for the check.
    pub(crate) unstarted: NodeMap,
}

/// An update the control side checked ([`crate::prepare`]): its node objects match its
/// plan, and its new settings were prepared.
pub(crate) struct Checked {
    pub(crate) update: PlanUpdate,
    /// Settings the running nodes take in place, applied at the swap.
    pub(crate) commits: Vec<Commit>,
    /// The inputs of kept nodes whose upstream the update changes ([`crate::fade`]).
    pub(crate) fades: Vec<FadeTarget>,
}

/// What [`Show::prepare`] found.
pub(crate) enum PrepareOutcome {
    Ready(Box<Prepared>),
    Refused {
        unstarted: NodeMap,
        /// The refused update, to free on the control side (`None` if refused there).
        checked: Option<Box<Checked>>,
        why: UpdateRefused,
    },
}

/// A prepared update with its new nodes started: what the show swaps in.
pub(crate) struct Swap {
    pub(crate) plan: Arc<RunPlan>,
    /// The new nodes that started.
    pub(crate) started: NodeMap,
    /// The new nodes whose start failed; the control side keeps them and retries.
    pub(crate) failed: Vec<Arc<str>>,
    /// The nodes the update removes or replaces.
    pub(crate) stopping: Vec<Arc<str>>,
    /// Settings running nodes take in place.
    pub(crate) commits: Vec<Commit>,
    /// The seconds over which they ease to them ([`PlanUpdate::transition`]).
    pub(crate) transition: f64,
    /// Every node with new settings, running or not: each gets another chance.
    pub(crate) updated: Vec<Arc<str>>,
    pub(crate) derived: Derived,
    /// Push slots of nodes that left without ever running (unstarted ones the update
    /// drops): the show stops reading them before it takes `new_slots`.
    pub(crate) gone_slots: Vec<usize>,
    /// Push slots made since the last swap, with any frames already pushed to them.
    pub(crate) new_slots: Vec<NewSlot>,
    /// Sink inputs to fade into the new plan, or to cut ([`crate::fade`]).
    pub(crate) fades: Fades,
    /// The new plan's show clocks, when the update changes them.
    pub(crate) clocks: Option<crate::clocks::ClockSwap>,
    /// The generation the show runs from this swap on.
    pub(crate) generation: Generation,
    /// Whether the update edits a clock's config rate (applied once the show has taken it).
    pub(crate) clock_edits: bool,
}

/// The nodes a swap took out, in the order to stop them (downstream first).
pub(crate) struct Retired {
    pub(crate) nodes: Vec<(Arc<str>, NodeRuntime)>,
    /// The show's ends of the push slots it stopped reading, to free on the control side.
    pub(crate) slots: Vec<SlotEnd>,
    /// What the swap replaced or used up, freed on the control side, not the show thread.
    pub(crate) spent: Option<Spent>,
    /// After a swap, how many fades the show holds (the most a later swap must make room for).
    pub(crate) fades_live: Option<usize>,
}

/// What a swap replaced or used up. Never read: it is carried back only to be freed.
#[allow(dead_code)]
pub(crate) struct Spent {
    pub(crate) plan: Arc<RunPlan>,
    pub(crate) derived: Derived,
    pub(crate) stopping: Vec<Arc<str>>,
    pub(crate) updated: Vec<Arc<str>>,
    pub(crate) failed: Vec<Arc<str>>,
    pub(crate) fades: SpentFades,
    /// The old plan's show clock tables.
    pub(crate) clocks: Option<crate::clocks::ClockSwap>,
}

/// From the control side to the show thread.
pub(crate) enum Cmd {
    Prepare(Box<Checked>, NodeMap),
    Swap(Box<Swap>),
    /// Nodes whose start was retried and succeeded.
    Attach(Vec<(Arc<str>, NodeRuntime)>),
    Stop,
}

/// From the show thread to the control side.
pub(crate) enum Ret {
    Prepared(Box<PrepareOutcome>),
    Retired(Box<Retired>),
    /// Started nodes the show did not take (no longer in its plan), for the control side
    /// to stop.
    Detached(Vec<(Arc<str>, NodeRuntime)>),
    /// The run reached its stop time ([`crate::Runtime::stop_after`]).
    Reached,
    /// The generation the show runs has finished easing ([`crate::settle`]).
    Settled(Generation),
}

/// Node objects looked up in an update's incoming nodes first, then the running ones, then
/// the unstarted ones.
pub(crate) struct Lookup<'a> {
    pub(crate) incoming: &'a [(Arc<str>, Box<dyn Node>)],
    pub(crate) nodes: &'a NodeMap,
    pub(crate) unstarted: &'a NodeMap,
}

impl NodeSet for Lookup<'_> {
    fn node(&self, id: &str) -> Option<&dyn Node> {
        self.incoming
            .iter()
            .find(|(i, _)| &**i == id)
            .map(|(_, n)| n.as_ref())
            .or_else(|| self.nodes.node(id))
            .or_else(|| self.unstarted.node(id))
    }
}

/// Work out the rates and routing of `plan` with the node objects of `nodes`.
pub(crate) fn derive(plan: &RunPlan, nodes: &dyn NodeSet) -> Result<Derived, RateError> {
    let drivers = find_rate_drivers(plan, nodes)?;
    let undriven = find_undriven(plan, nodes, &drivers);
    let unheard = find_unheard(plan, &undriven);
    Ok(Derived {
        routing: Routing::new(plan, nodes),
        drivers,
        undriven,
        unheard,
    })
}

/// The show: what a tick touches. See the module docs.
pub(crate) struct Show {
    pub(crate) plan: Arc<RunPlan>,
    pub(crate) nodes: NodeMap,
    pub(crate) executor: Executor,
    pub(crate) scheduler: Scheduler,
    pub(crate) rate_drivers: Rates,
    pub(crate) undriven: Vec<String>,
    /// The listener inputs whose source nothing runs ([`find_unheard`]).
    pub(crate) unheard: Vec<Unheard>,
    pub(crate) clock: Arc<dyn Clock>,
    /// The open resources' end-of-tick hooks.
    end_ticks: Option<EndTicks>,
    /// Rung once per tick, after the pulls: wakes, through the relay, the readers of the
    /// mailboxes and queues the pulls wrote.
    pub(crate) bell: Bell,
    stats: Mailbox<Stats>,
    stats_at: f64,
    /// Whether the show writes the timing report itself. On its own thread it does not: the
    /// control side writes it from the statistics, since building it allocates.
    pub(crate) reports: bool,
    /// Whether the newest plan update has finished easing ([`crate::settle`]).
    pub(crate) settle: Settle,
}

impl Show {
    /// How often, in clock seconds, the statistics the control side reads are refreshed.
    pub const STATS_INTERVAL: f64 = 0.1;

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        plan: Arc<RunPlan>,
        nodes: NodeMap,
        executor: Executor,
        derived: Derived,
        resources: Arc<ResourceRegistry>,
        clock: Arc<dyn Clock>,
        stats: Mailbox<Stats>,
        bell: Bell,
    ) -> Self {
        let mut show = Self {
            plan,
            nodes,
            executor,
            scheduler: Scheduler::default(),
            rate_drivers: Vec::new(),
            undriven: Vec::new(),
            unheard: Vec::new(),
            end_ticks: resources.take_end_ticks(),
            bell,
            clock,
            stats,
            stats_at: f64::NEG_INFINITY,
            reports: true,
            settle: Settle::default(),
        };
        drop(show.install(derived));
        show
    }

    /// After the resources closed, with nothing ticking: let go of the closed ones' hooks.
    pub(crate) fn release_end_ticks(&mut self, resources: &ResourceRegistry) {
        if let Some(end_ticks) = self.end_ticks.as_mut() {
            end_ticks.release_stale(resources);
        }
    }

    /// Install `derived`, returning what it replaces, to free off the show thread.
    fn install(&mut self, derived: Derived) -> Derived {
        let routing = self.executor.install(derived.routing);
        let drivers = std::mem::replace(&mut self.rate_drivers, derived.drivers);
        let undriven = std::mem::replace(&mut self.undriven, derived.undriven);
        let unheard = std::mem::replace(&mut self.unheard, derived.unheard);
        self.executor.timing.set_rates(&self.rate_drivers);
        Derived {
            drivers,
            undriven,
            unheard,
            routing,
        }
    }

    /// One tick: pull each due sink and what feeds it, then let the shared resources
    /// finish the tick.
    pub(crate) fn tick<S: AsRef<str>>(&mut self, tick: &TickContext, sinks: &[S]) {
        self.executor.begin_tick(&mut self.nodes, tick.t);
        self.executor.fades.begin_tick(tick.t);
        self.executor.clocks.begin_tick(tick.t);
        self.executor.clocks.publish_due(tick.wall_time);
        for sink in sinks {
            let now = self.clock.now();
            self.executor
                .pull_sink(&mut self.nodes, sink.as_ref(), tick, now);
        }
        if !self.executor.clock_inputs.is_empty() {
            self.executor.read_clock_inputs(&mut self.nodes, tick);
        }
        // Everything this tick runs has run
        self.executor.run_listeners(&mut self.nodes, tick);
        self.executor.ran_this_tick.clear();
        if let Some(end_ticks) = self.end_ticks.as_mut() {
            end_ticks.run(tick);
        }
        let executor = &self.executor;
        self.settle.after_tick(
            tick,
            Eases {
                fades: &executor.fades,
                clocks: &executor.clocks,
                nodes: &mut self.nodes,
                drivers: &self.rate_drivers,
                disabled: &executor.disabled,
                unstarted: &executor.unstarted,
            },
        );
        self.bell.ring();
    }

    /// The tick due at `target` for `sinks`: record how late it is, run it, and move the
    /// due times on.
    pub(crate) fn tick_due(&mut self, target: f64, sinks: &[String], due: &mut DueTimes) {
        let started = std::time::Instant::now();
        let now = self.clock.now();
        let latency_ms = (now - target) * 1000.0;
        {
            let timing = &mut self.executor.timing;
            timing.total_ticks += 1;
            push_sample(&mut timing.latency_samples, latency_ms);
            timing.lateness.record_ms(latency_ms);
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
        let tick = TickContext::new(
            self.scheduler.tick_count,
            target - self.scheduler.t0,
            0.0,
            target,
        );
        self.tick(&tick, sinks);
        self.scheduler.tick_count += 1;

        let now = self.clock.now();
        self.scheduler.last_tick_at = Some(now);
        let timing = &mut self.executor.timing;
        timing
            .tick_duration
            .record_ms(started.elapsed().as_secs_f64() * 1000.0);
        if due.move_on(sinks, now) {
            timing.record_dropped(due.dropped(), now);
        }
        if now - timing.last_report_time >= timing.report_interval {
            if self.reports {
                timing.report();
            }
            timing.last_report_time = now;
        }
        self.publish_stats(now, false);
    }

    /// Set the show up to run on its own thread: the timing report, which allocates, is
    /// left to the control side.
    pub(crate) fn on_own_thread(&mut self) {
        self.reports = false;
    }

    /// The real-time escape hatches, counted so far.
    pub(crate) fn counters(&self) -> Counters {
        let (jitter, jitter_fallbacks) = self.executor.pushes.jitter();
        Counters {
            jitter,
            pushes_superseded: self.executor.pushes.superseded(),
            pushes_deferred: self.executor.pushes.deferred,
            buffer_fallbacks: self.executor.retired_fallbacks
                + jitter_fallbacks
                + self.executor.input_fallbacks()
                + self.executor.fades.fallbacks
                + self
                    .nodes
                    .values()
                    .flat_map(|runtime| runtime.ports.outputs.iter())
                    .map(|slot| slot.buffers.fallbacks())
                    .sum::<u64>(),
            frames_freed_on_show: self.executor.trash.freed_here(),
            fades_cut_for_room: self.executor.fades.cut_for_room,
        }
    }

    /// Refresh the statistics the control side reads, if [`Show::STATS_INTERVAL`] has
    /// passed (or `now` is forced).
    pub(crate) fn publish_stats(&mut self, now: f64, force: bool) {
        if !force && now - self.stats_at < Self::STATS_INTERVAL {
            return;
        }
        self.stats_at = now;
        let counters = self.counters();
        let (monitor, timing) = (&self.executor.monitor, &self.executor.timing);
        self.stats.put(|slot| {
            slot.monitor.copy_from(monitor);
            slot.timing.copy_from(timing);
            slot.counters = counters;
        });
    }

    /// The due times of the rate drivers from now on, after a start or a swap.
    pub(crate) fn due_times(&mut self, resume: bool) -> DueTimes {
        self.scheduler.run_started_at = self.clock.now();
        tracing::info!(rates = ?self.rate_drivers, "scheduler_started");
        DueTimes::new(
            &self.rate_drivers,
            self.scheduler.t0,
            resume.then_some(self.scheduler.run_started_at),
        )
    }

    /// Log the nodes nothing pulls and the listener inputs that stay empty because of it, if
    /// any.
    pub(crate) fn warn_undriven(&self) {
        for input in &self.unheard {
            tracing::warn!(node_id = %input.listener, port = %input.port, source = %input.source, "listener_input_never_runs");
        }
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

    /// Step 2 of a plan update, the one part that needs the running node objects: work
    /// out its rates and routing ([`crate::prepare`] checked it on the control side).
    /// Changes nothing. A refused update goes back whole, to be freed on the control side.
    pub(crate) fn prepare(&self, checked: Checked, unstarted: NodeMap) -> PrepareOutcome {
        let Checked {
            update,
            commits,
            mut fades,
        } = checked;
        // Each running node checks its new settings against its state before any commits
        // (`Node::check_update`): one refusal refuses the whole update
        if let Err(why) = self.check_commits(&commits, &unstarted) {
            return PrepareOutcome::Refused {
                unstarted,
                checked: Some(Box::new(Checked {
                    update,
                    commits,
                    fades,
                })),
                why,
            };
        }
        // The new rates and routing, before anything is stopped: if that fails, the old
        // plan goes on running and nothing was touched
        let lookup = Lookup {
            incoming: &update.nodes,
            nodes: &self.nodes,
            unstarted: &unstarted,
        };
        match derive(&update.plan, &lookup) {
            Ok(derived) => {
                // Only sinks fade, each at the shape its input holds now
                fill_shapes(&mut fades, &derived.drivers, &self.nodes);
                PrepareOutcome::Ready(Box::new(Prepared {
                    update,
                    commits,
                    fades,
                    derived,
                    unstarted,
                }))
            }
            Err(e) => PrepareOutcome::Refused {
                unstarted,
                checked: Some(Box::new(Checked {
                    update,
                    commits,
                    fades,
                })),
                why: UpdateRefused::Invalid(e.to_string()),
            },
        }
    }

    /// Ask each node taking settings in place whether its state allows them
    /// (`rasl_graph::check_update`; a restart needs no check).
    fn check_commits(&self, commits: &[Commit], unstarted: &NodeMap) -> Result<(), UpdateRefused> {
        for (id, _, own) in commits {
            let Some(runtime) = self.nodes.get(id).or_else(|| unstarted.get(id)) else {
                continue;
            };
            let checked = catch(|| runtime.node.check_update(own.as_ref()))
                .map_err(|m| UpdateRefused::Invalid(format!("node {id}: {}", panicked(&m))))
                .and_then(|r| {
                    r.map_err(|e| UpdateRefused::Invalid(format!("node {id}: {}", e.message)))
                });
            if checked.is_err() {
                runtime.record(NodeEventKind::UpdateRefused, 0);
            }
            checked?;
        }
        Ok(())
    }

    /// Step 4 of a plan update: swap in the new plan, its started nodes and the in-place
    /// settings, and take out the nodes it removes or replaces.
    pub(crate) fn swap(&mut self, swap: Swap) -> Retired {
        let Swap {
            plan,
            started,
            failed,
            stopping,
            commits,
            transition,
            updated,
            derived,
            gone_slots,
            new_slots,
            mut fades,
            mut clocks,
            generation,
            clock_edits,
        } = swap;
        let old_plan = std::mem::replace(&mut self.plan, plan);
        if let Some(clocks) = clocks.as_mut() {
            // The new plan's clocks, from this tick on; the old tables go back in `clocks`
            self.executor.clocks.swap(clocks);
            std::mem::swap(&mut self.executor.clock_inputs, &mut clocks.inputs);
        }
        let mut retired = Vec::new();
        for id in old_plan.topological_order.iter().rev() {
            if stopping.contains(id) {
                if let Some(runtime) = self.nodes.remove(id) {
                    self.executor.retired_fallbacks += runtime
                        .ports
                        .outputs
                        .iter()
                        .map(|slot| slot.buffers.fallbacks())
                        .sum::<u64>();
                    runtime.cell.set_in_show(false);
                    retired.push((Arc::clone(id), runtime));
                }
            }
        }

        // Inputs the update changes fade from the frame they hold now, before the new plan
        // binds the ports (which empties a port it disconnects)
        fades.generation = generation;
        let fades = self.executor.fades.swap(fades, &self.nodes, &stopping);

        // Nothing computed or measured for the old plan may leak into the new one
        let ids = stopping.iter().map(|s| &**s);
        self.executor.forget(ids.clone());
        self.executor.timing.forget(ids.clone());
        self.executor.monitor.forget(ids);
        for runtime in started.values() {
            runtime.cell.set_in_show(true);
        }
        self.nodes.extend(started);
        // Clock ids are positions in the plan's list, so an update can renumber them: every
        // node reads its clock's new slot from here on (`bind_ports` below); none changes
        // clock, so its last show time carries on
        self.executor
            .unstarted
            .extend(failed.iter().map(|id| id.to_string()));

        // Nodes that take new settings without a restart; one disabled for failing gets
        // another chance with them
        for id in &updated {
            self.executor.disabled.remove(&**id);
        }
        self.executor
            .monitor
            .end_streak(updated.iter().map(|id| &**id));
        for (id, base, own) in commits {
            if let Some(runtime) = self.nodes.get_mut(&id) {
                // Applying cannot fail; a panic is logged and the node runs on
                match catch(|| commit_update(runtime.node.as_mut(), &base, own, transition)) {
                    Ok(()) => {
                        runtime.record(NodeEventKind::UpdateApplied, 0);
                        self.settle.eased_in_place(runtime, transition, generation);
                    }
                    Err(message) => {
                        runtime.record(NodeEventKind::UpdateFailed, 0);
                        tracing::error!(node_id = %id, error = %panicked(&message), "node_update_failed");
                    }
                }
            }
        }

        // Pushes from the retired nodes are no longer read; the new nodes' pushes, from
        // their start on, are
        let mut gone = gone_slots;
        gone.extend(retired.iter().flat_map(|(_, runtime)| runtime.push_slots()));
        let slots = self.executor.pushes.remove(&gone);
        self.executor.pushes.add(new_slots);

        let derived = self.install(derived);
        bind_ports(&self.plan, &mut self.nodes);
        let now = self.clock.now();
        self.settle
            .swapped(generation, now, clock_edits, !self.rate_drivers.is_empty());
        Retired {
            nodes: retired,
            slots,
            spent: Some(Spent {
                plan: old_plan,
                derived,
                stopping,
                updated,
                failed,
                fades,
                clocks,
            }),
            fades_live: Some(self.executor.fades.list.len()),
        }
    }

    /// A node whose start was retried and succeeded joins the running nodes. One the plan
    /// no longer names is given back, to be stopped.
    pub(crate) fn attach(
        &mut self,
        id: Arc<str>,
        runtime: NodeRuntime,
    ) -> Option<(Arc<str>, NodeRuntime)> {
        if self.plan.contains(&id) {
            self.executor.unstarted.remove(&*id);
            runtime.cell.set_in_show(true);
            self.nodes.insert(id, runtime);
            None
        } else {
            Some((id, runtime))
        }
    }

    /// The nodes whose start failed and is being retried, sorted.
    pub(crate) fn unstarted(&self) -> &BTreeSet<String> {
        &self.executor.unstarted
    }

    /// Run on the show thread until the control side sends [`Cmd::Stop`]: tick each
    /// rate driver at its due times, and at tick boundaries take the control side's
    /// commands. Returns the show, for the control side to stop its nodes, any reply the
    /// return queue had no room for, and the message of a panic that ended it early.
    pub(crate) fn run_thread(
        mut self,
        mut cmds: rtrb::Consumer<Cmd>,
        rets: rtrb::Producer<Ret>,
        options: &ShowThreadOptions,
        stop_at: Option<f64>,
        replied: Mailbox<u64>,
    ) -> ShowExit {
        crate::realtime::set_up(options);
        quiet_panics_on_this_thread();
        let mut replies = Replies {
            rets,
            held: VecDeque::with_capacity(HELD_RETURNS),
            replied,
            bell: self.bell.clone(),
        };
        // A panic outside a node's own calls (which are caught one by one) ends the show
        // early, but the show still goes back, so the control side can stop its nodes
        let panic = catch(|| self.run_loop(&mut cmds, &mut replies, options, stop_at)).err();
        if let Some(message) = &panic {
            tracing::error!(error = %message, "show_thread_panicked");
        }
        let now = self.clock.now();
        self.publish_stats(now, true);
        ShowExit {
            show: self,
            held: replies.held,
            panic,
        }
    }

    fn run_loop(
        &mut self,
        cmds: &mut rtrb::Consumer<Cmd>,
        replies: &mut Replies,
        options: &ShowThreadOptions,
        stop_at: Option<f64>,
    ) {
        let mut due: Option<DueTimes> = None;
        let mut sinks = DueSinks::default();
        let mut resume = false;
        let mut reached = false;
        let mut deferred = false;
        'boundary: loop {
            replies.send(None);
            replies.settled(&mut self.settle);
            // Commands wait while the next tick is too close to take them first, but only
            // once: at the boundary after that tick they are taken whatever comes next
            let near = !deferred
                && !cmds.is_empty()
                && due.as_ref().is_some_and(|due| {
                    due.next_into(&mut sinks)
                        .is_some_and(|t| t - self.clock.now() <= COMMAND_SLACK_SECONDS)
                });
            deferred = near;
            while let Some(cmd) = if near { None } else { cmds.pop().ok() } {
                match cmd {
                    Cmd::Prepare(checked, unstarted) => {
                        let outcome = self.prepare(*checked, unstarted);
                        replies.send(Some(Ret::Prepared(Box::new(outcome))));
                    }
                    Cmd::Swap(swap) => {
                        let retired = self.swap(*swap);
                        replies.send(Some(Ret::Retired(Box::new(retired))));
                        // A plan with no rate driver settles here, and nothing ticks
                        replies.settled(&mut self.settle);
                        self.warn_undriven();
                        due = None;
                    }
                    Cmd::Attach(nodes) => {
                        let detached: Vec<_> = nodes
                            .into_iter()
                            .filter_map(|(id, runtime)| self.attach(id, runtime))
                            .collect();
                        if !detached.is_empty() {
                            replies.send(Some(Ret::Detached(detached)));
                        }
                    }
                    Cmd::Stop => {
                        let now = self.clock.now();
                        self.publish_stats(now, true);
                        return;
                    }
                }
            }
            if self.rate_drivers.is_empty() || reached {
                // Nothing to tick: wait for the control side
                std::thread::park();
                continue;
            }
            let due_times = due.get_or_insert_with(|| {
                let due_times = self.due_times(resume);
                resume = true;
                due_times
            });
            let Some(target) = due_times.next_into(&mut sinks) else {
                std::thread::park();
                continue;
            };
            if stop_at.is_some_and(|stop| target >= stop) {
                reached = true;
                replies.send(Some(Ret::Reached));
                continue;
            }
            // Sleep on the kernel until just before the tick, then spin. A command that
            // arrives meanwhile is taken at once while the tick is far enough off
            loop {
                let left = target - self.clock.now();
                if left <= 0.0 {
                    break;
                }
                let left = Duration::from_secs_f64(left);
                if left > options.spin {
                    std::thread::park_timeout(left - options.spin);
                    if !cmds.is_empty() && target - self.clock.now() > COMMAND_SLACK_SECONDS {
                        continue 'boundary;
                    }
                } else {
                    std::hint::spin_loop();
                }
            }
            self.tick_due(target, sinks.as_slice(), due_times);
        }
    }
}

/// What the show thread gives back when it ends.
pub(crate) struct ShowExit {
    pub(crate) show: Show,
    /// Replies the return queue had no room for, in order.
    pub(crate) held: VecDeque<Ret>,
    /// The message of a panic that ended the show early.
    pub(crate) panic: Option<String>,
}

/// The show thread's replies. One the queue has no room for waits here, in order, and goes
/// at the next boundary: none is ever dropped. The control side has one request out at a
/// time, so this stays within its capacity.
struct Replies {
    rets: rtrb::Producer<Ret>,
    held: VecDeque<Ret>,
    /// Counts the replies sent; its reader is the control side's wake-up.
    replied: Mailbox<u64>,
    /// Rung after a reply: the relay, not the show, wakes the control side.
    bell: Bell,
}

impl Replies {
    /// Send `ret`, after any held before it; with `None`, only those.
    fn send(&mut self, ret: Option<Ret>) {
        self.held.extend(ret);
        if self.held.is_empty() {
            return;
        }
        while let Some(ret) = self.held.pop_front() {
            if let Err(rtrb::PushError::Full(ret)) = self.rets.push(ret) {
                self.held.push_front(ret);
                break;
            }
        }
        // A triple-buffer write and two atomic stores, then at most a futex wake of the relay
        self.replied.put(|n| *n += 1);
        self.bell.ring();
    }

    /// Send the settled reply `settle` has ready, if any, after every reply held before
    /// it. One the queue has no room for stays in `settle` (latest wins), never in `held`,
    /// whose room is for the control side's requests.
    fn settled(&mut self, settle: &mut Settle) {
        let Some(generation) = settle.take_reply() else {
            return;
        };
        if !self.held.is_empty() || self.rets.push(Ret::Settled(generation)).is_err() {
            settle.keep_reply(generation);
            return;
        }
        self.replied.put(|n| *n += 1);
        self.bell.ring();
    }
}

/// Keep the default panic hook from writing to stderr on the show thread: a panic there is
/// caught and logged through the show's log ring instead. Other threads keep the hook
/// they had. Installed once per process.
fn quiet_panics_on_this_thread() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if std::thread::current().name() != Some(SHOW_THREAD_NAME) {
                previous(info);
            }
        }));
    });
}

/// The show thread's name.
pub(crate) const SHOW_THREAD_NAME: &str = "rasl-show";

/// A command is taken before the next tick only if the tick is at least this far off;
/// otherwise right after it. This holds at every boundary, waking or not.
const COMMAND_SLACK_SECONDS: f64 = 0.005;

/// Replies the show thread can hold without allocating while the return queue is full.
const HELD_RETURNS: usize = 8;
