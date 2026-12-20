//! Show clocks at run time (time model T1 and T3): one clock per graph, the control side that
//! turns rate commands into closed-form schedules, and the show's table of each clock's time
//! at the current tick.
//!
//! Every graph owns one clock ([`ClockSpec`], [`RunPlan::clocks`](crate::RunPlan::clocks)):
//! the show's (the running graph's) is a plan's first, named `""`, inside the hidden root
//! clock, whose show time is the wall clock (`tick.t`) exactly; a nested graph's is named by
//! its path id and sits inside its outer graph's. A node runs on its graph's clock
//! ([`RunPlan::node_clocks`](crate::RunPlan::node_clocks)). Each clock's own rate, relative to
//! its parent, eases on the wall clock and its show time is the exact integral
//! ([`rasl_signal::timewarp`]). Nothing limits how deep graphs nest or how many there are.
//!
//! - **Control side** ([`ClockControl`]): keeps each clock's rate curve, applies the rate
//!   commands sent through [`crate::RuntimeHandle`] (set a rate, start, stop, each eased
//!   over wall seconds) to any clock but the root, the show's included, rebuilds the
//!   schedules of the commanded clock and of every clock below it, and publishes them as
//!   one immutable [`ClockSet`] through a latest-wins mailbox. A clock whose schedule did
//!   not change is shared with the set before. It keeps every set it published until the
//!   show has let go of it, so nothing is freed on the show thread.
//! - **Schedules**: a clock nobody has slowed (config rate 1, never commanded, no live
//!   input) inherits its parent's time: a copy, so a chain of them up to the root shows the
//!   wall clock bit for bit. Its first command or config rate edit (`SetRate(1)` too) gives
//!   it pieces from its parent's time then, so nothing jumps.
//! - **Show** ([`ShowClocks`]): at the start of each tick takes the newest set (one atomic
//!   swap, no allocation) and works out every clock once, parents first, into a table the
//!   control side sized ([`TableEntry`]): an inheriting clock copies its parent's entry, one
//!   with pieces evaluates them from its parent's entry, and one integrated on the show
//!   steps from its anchor ([`ClockSchedule::step`]; [`Anchor::follow`] while it reads a
//!   live rate input, and while it eases back from one that went absent or an update
//!   removed, over the config's `transition`). Each entry says whether its chain inherits to the root; the executor
//!   reads a node's entry by the clock it was given at install.
//! - **Integrated clocks** (time model rules 2 and 3): a clock with a live rate input, one
//!   that has had one, and every clock below either have no closed form, since only the
//!   show knows the live parent's time. Their schedule is their own rate curve
//!   ([`ClockSchedule::OnShow`]), which the show applies tick by tick from each clock's and
//!   its parent's time at the last tick, so a command, a config rate edit or a new graph
//!   under one never makes time jump. They stay integrated, forward-only, until the clock is
//!   removed or the show restarts.
//! - **Plan updates** ([`ClockControl::reconfigure`], [`ShowClocks::swap`]): an update may
//!   change the clocks (time model decision 2). Clocks are matched by path. A new clock at
//!   rate 1 with no live input inherits from the moment it is added; another new clock
//!   starts at its parent's time; a kept clock keeps its time; a config rate edit eases over
//!   the update's transition and ends any command's hold on that clock (decision 9), while
//!   a clock whose config rate is unchanged keeps the rate a command gave it. A kept node
//!   never changes clock and a kept clock never changes parent: the runtime refuses such an
//!   update ([`crate::UpdateRefused::ClockMoved`], [`crate::UpdateRefused::ClockReparented`]).
//!   The control side builds the new schedules and the show's table, publishes the
//!   schedules under a new clock epoch (which the show ignores until the swap), and hands the
//!   table to the show in the swap; the old one comes back to be freed. A kept clock's
//!   schedule is the one the show runs (or, when it becomes integrated, one the show
//!   anchors at the swap), so however late the show takes the swap, no kept clock moves.
//!   Its config rate edit, and every command that comes meanwhile, wait until the show has
//!   taken the update ([`ClockControl::commit`]) and then apply from a moment just ahead,
//!   like any command. The control side keeps the clocks it replaced until then, and goes
//!   back to them if the show never takes the update ([`ClockControl::rollback`]: the held
//!   commands are dropped and logged).
//! - **Integrated clocks across an update:** a kept integrated clock carries its anchor
//!   through the swap, so its time goes on from the last tick; one whose input the update
//!   removes keeps integrating at its own rate curve, continuously. A kept clock that
//!   becomes integrated starts from its time at the last tick, and a graph the update adds
//!   under an integrated clock starts at that clock's integrated time, taken by the show at
//!   the swap.
//!
//! - **Reads** ([`ClockReads`], [`crate::RuntimeHandle::clocks`]): at the statistics interval
//!   (and at a swap) the show copies its table (each clock's show time, its rate against the
//!   wall clock and its own rate) into a triple buffer the control side sized for the plan's
//!   clocks and handed over in the swap ([`ClockSwap`]), tagged with the clock epoch: one
//!   fixed-size write, no lock, no allocation. The buffer is made on the runtime's relayed
//!   bell, so its writes only mark it: the show never wakes a task. A reader joins it with
//!   the names, the running plan's rates, the live inputs and which clocks a command has set
//!   ("commanded"), which the control side keeps for the same clock epoch. A clock's own
//!   rate is read from its schedule or its anchor, never derived from its parent's: under a
//!   paused parent it is still the rate it would run at. The control side bumps a watch
//!   ([`crate::RuntimeHandle::clock_changes`]) on a command, on an update's clocks taken or
//!   dropped, and, while a clock eases (until the first table after the ease ends) or
//!   follows a live input, for each table the show publishes. On the show thread each
//!   publish also counts into a mailbox on the relayed bell ([`ShowClocks::signal_publishes`])
//!   that the control side waits on, so that bump follows the table, not a poll. The watch
//!   closes when the runtime is dropped (its sender is the control side's).
//!
//! A command takes effect from a wall time a little ahead of now ([`ClockControl::lead`]),
//! so the show normally holds the new schedule before it starts and show time stays
//! continuous; a show that takes it late (past the lead) jumps by the rate difference over
//! the lateness. Inline (one task) the lead is 0.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use rasl_graph::mailbox::{mailbox, Bell, Mailbox, MailboxReader};
use rasl_graph::{followed_clocks, integrated_clocks, ClockId, ClockInput};
use rasl_signal::quintic;
use rasl_signal::timewarp::{
    rate_above, Anchor, ClockSchedule, ClockTime, Ease, GaussRules, ParentClock, RateCurve,
};

use crate::settle::UpdateEases;
use crate::update::Generation;

pub use rasl_graph::ClockSpec;

/// Why a plan's clocks are refused.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ClockError {
    /// The plan's first clock is not the show's (named `""`, inside the root), or another
    /// clock sits in the root: every graph's clock sits inside its outer graph's.
    #[error(
        "clock '{0}': a plan's first clock is the show's, named \"\" inside the root clock, \
         and every other clock sits inside another declared clock"
    )]
    Show(String),
    /// Two clocks share a name.
    #[error("clock '{0}' is declared twice")]
    Duplicate(String),
    /// A parent that is not a clock declared before it.
    #[error("clock '{0}' has a parent that is not declared before it")]
    Parent(String),
    /// A negative or non-finite rate.
    #[error("clock '{name}': rate must be a finite number 0 or more, got {rate}")]
    Rate {
        /// The clock.
        name: String,
        /// The rate.
        rate: f64,
    },
    /// A node put on a clock the plan does not declare (the root included: no graph owns
    /// it).
    #[error("node '{node}' is on clock {clock}, which the plan does not declare")]
    Unknown {
        /// The node.
        node: String,
        /// The clock's index.
        clock: u32,
    },
    /// A live rate input on a clock the plan does not declare, or on the root or the show's
    /// clock, or one clock given two inputs.
    #[error(
        "a live rate input names clock {0}, which is not a nested graph's clock or already has \
         one"
    )]
    InputClock(u32),
    /// A live rate input read from a node the plan does not have.
    #[error("clock '{clock}' follows node '{node}', which the plan does not have")]
    InputNode {
        /// The clock.
        clock: String,
        /// The node.
        node: String,
    },
    /// A command named a clock the plan does not declare.
    #[error("no clock named '{0}'")]
    NoSuchClock(String),
    /// A command whose rate or seconds is not a finite number.
    #[error("clock '{0}': a command's rate and seconds must be finite numbers")]
    Command(String),
}

/// Check a plan's clocks and node placements, in time linear in their number.
///
/// # Errors
/// The first problem found, as a [`ClockError`].
pub fn check_clocks(
    clocks: &[ClockSpec],
    node_clocks: &BTreeMap<Arc<str>, ClockId>,
) -> Result<(), ClockError> {
    match clocks.first() {
        Some(show) if show.name.is_empty() && show.parent.is_root() => {}
        first => {
            return Err(ClockError::Show(
                first.map(|c| c.name.to_string()).unwrap_or_default(),
            ))
        }
    }
    let mut names: HashSet<&str> = HashSet::with_capacity(clocks.len());
    for (i, spec) in clocks.iter().enumerate() {
        if !names.insert(&spec.name) {
            return Err(ClockError::Duplicate(spec.name.to_string()));
        }
        if i > 0 && spec.parent.is_root() {
            return Err(ClockError::Show(spec.name.to_string()));
        }
        if spec.parent.index() > i {
            return Err(ClockError::Parent(spec.name.to_string()));
        }
        if !(spec.rate.is_finite() && spec.rate >= 0.0) {
            return Err(ClockError::Rate {
                name: spec.name.to_string(),
                rate: spec.rate,
            });
        }
    }
    for (node, clock) in node_clocks {
        if clock.is_root() || clock.index() > clocks.len() {
            return Err(ClockError::Unknown {
                node: node.to_string(),
                clock: clock.0,
            });
        }
    }
    Ok(())
}

/// Check a plan's live rate inputs against its clocks (checked by [`check_clocks`]): each
/// names a nested graph's clock (not the root's, not the show's), at most one per clock.
/// Linear.
///
/// # Errors
/// [`ClockError::InputClock`].
pub fn check_clock_inputs(clocks: &[ClockSpec], inputs: &[ClockInput]) -> Result<(), ClockError> {
    let mut seen: HashSet<ClockId> = HashSet::with_capacity(inputs.len());
    for input in inputs {
        let id = input.clock;
        if id.is_root() || id == ClockId::SHOW || id.index() > clocks.len() || !seen.insert(id) {
            return Err(ClockError::InputClock(id.0));
        }
    }
    Ok(())
}

/// Every clock's schedule, by [`ClockId`] (index 0 is the root). Immutable once published;
/// a schedule a command or update did not change is the same allocation as in the set
/// before.
#[derive(Debug)]
pub struct ClockSet {
    schedules: Vec<Arc<ClockSchedule>>,
    /// Each clock's parent (the root's is itself).
    parents: Vec<ClockId>,
    /// Which plan's clocks these are: a plan update that changes the clocks starts a new
    /// clock epoch, which the show takes only at the swap.
    clock_epoch: u64,
    /// The clock eases plan updates started, for Settle ([`crate::settle`]).
    eases: UpdateEases,
}

impl ClockSet {
    /// `clock`'s time at wall time `w`, walking its chain from the root with
    /// [`ClockSchedule::at`] (the evaluator the show runs, so the same value bit for bit);
    /// `None` for an unknown clock or one whose time is integrated on the show
    /// ([`ClockSchedule::OnShow`]: forward-only, no closed form to seek).
    pub fn at(&self, clock: ClockId, w: f64) -> Option<ClockTime> {
        let i = clock.index();
        if i >= self.schedules.len() {
            return None;
        }
        let mut chain = Vec::new();
        let mut id = i;
        while id != 0 {
            chain.push(id);
            id = self.parents[id].index();
        }
        let mut time = ClockTime::root(w);
        for &id in chain.iter().rev() {
            time = self.schedules[id].at(w, time)?;
        }
        Some(time)
    }

    /// Whether `clock`'s time has a closed form, so it and every node on it can be sought:
    /// `false` for an unknown clock and for one integrated on the show (it follows a live
    /// rate input, has followed one in this run, or sits in such a clock), exactly when
    /// [`ClockSet::at`] gives `None`. The running show's answer: a clock stays forward-only
    /// after an update removes its live input, though the new plan alone
    /// ([`rasl_graph::ExecutionPlan::seekability`]) would call it seekable.
    pub fn is_seekable(&self, clock: ClockId) -> bool {
        self.at(clock, 0.0).is_some()
    }

    /// `clock`'s schedule, the root's (index 0) included.
    #[cfg(test)]
    pub(crate) fn schedule(&self, clock: ClockId) -> Option<&Arc<ClockSchedule>> {
        self.schedules.get(clock.index())
    }

    /// How many clocks, the root included.
    pub fn len(&self) -> usize {
        self.schedules.len()
    }

    /// Whether only the root is here (never: the root is always present).
    pub fn is_empty(&self) -> bool {
        self.schedules.is_empty()
    }
}

/// The clocks' times at wall instants while schedules are built, as the show computes them
/// (parents first, each from its parent's): what building a schedule asks of its parent.
/// Each (clock, instant) is worked out once. Control side.
#[derive(Default)]
struct Times {
    memo: HashMap<(usize, u64), ClockTime>,
}

impl Times {
    /// `clock`'s time at wall time `w` under `schedules` (by id; those of `clock` and every
    /// clock above it must be in place).
    fn of(
        &mut self,
        schedules: &[Arc<ClockSchedule>],
        parents: &[ClockId],
        clock: usize,
        w: f64,
    ) -> ClockTime {
        let key = w.to_bits();
        let mut chain = Vec::new();
        let mut id = clock;
        let mut time = loop {
            if id == 0 {
                break ClockTime::root(w);
            }
            if let Some(known) = self.memo.get(&(id, key)) {
                break *known;
            }
            chain.push(id);
            id = parents[id].index();
        };
        for &id in chain.iter().rev() {
            // Only clocks with closed forms are asked for: an integrated clock holds only
            // integrated clocks ([`integrated_clocks`]), whose schedules are never built
            // from their parent's
            time = match schedules[id].at(w, time) {
                Some(time) => time,
                None => {
                    debug_assert!(
                        false,
                        "clock {id} is integrated: no closed form to build on"
                    );
                    tracing::error!(clock = id, "clock_schedule_built_on_an_integrated_clock");
                    time
                }
            };
            self.memo.insert((id, key), time);
        }
        time
    }

    /// `clock`'s schedule was rebuilt from wall time `w`: its time there is the same, its
    /// rate may not be.
    fn rebuilt(&mut self, clock: usize, w: f64) {
        self.memo.remove(&(clock, w.to_bits()));
    }
}

/// A clock's parent, as [`ClockSchedule::build`] asks for it, from the schedules being built.
struct Above<'a> {
    schedules: &'a [Arc<ClockSchedule>],
    parents: &'a [ClockId],
    times: &'a mut Times,
    parent: usize,
}

impl ParentClock for Above<'_> {
    fn time(&mut self, w: f64) -> ClockTime {
        self.times.of(self.schedules, self.parents, self.parent, w)
    }

    fn rate_from(&mut self, w: f64, eases: &mut Vec<Ease>) -> (f64, f64) {
        let (schedules, parents) = (self.schedules, self.parents);
        // Its parent, then each clock above it, up to the root's child
        let above = std::iter::successors(Some(self.parent), |&id| {
            (id != 0).then(|| parents[id].index())
        })
        .take_while(|&id| id != 0)
        .map(|id| &*schedules[id]);
        rate_above(above, w, eases)
    }
}

/// The schedule of a clock that starts at wall time `at` at its config rate `rate`:
/// integrated on the show when `on_show` (rule 2: it starts at its parent's time, which
/// the show takes); else, at [`ClockSpec::DEFAULT_RATE`] (no live input, nobody has slowed
/// it), its parent's time copied; else its parent's time then (`parent_s`) at `rate`.
fn first_schedule(
    rate: f64,
    on_show: bool,
    at: f64,
    parent_s: impl FnOnce() -> f64,
) -> ClockSchedule {
    if on_show {
        ClockSchedule::OnShow(RateCurve::hold(at, rate))
    } else if rate == ClockSpec::DEFAULT_RATE {
        ClockSchedule::Inherits
    } else {
        ClockSchedule::starting(at, parent_s(), rate)
    }
}

/// `clock`'s schedule rebuilt from wall time `from` for its own rate `curve`, under the
/// schedules above it in `schedules` (already final); pieces that ended by `keep_from`
/// dropped.
#[allow(clippy::too_many_arguments)]
fn rebuild(
    schedules: &[Arc<ClockSchedule>],
    parents: &[ClockId],
    times: &mut Times,
    rules: &mut GaussRules,
    clock: usize,
    curve: &RateCurve,
    from: f64,
    keep_from: f64,
) -> Arc<ClockSchedule> {
    let start = times.of(schedules, parents, clock, from).s;
    let schedule = ClockSchedule::build(
        &schedules[clock],
        curve,
        from,
        keep_from,
        start,
        &mut Above {
            schedules,
            parents,
            times,
            parent: parents[clock].index(),
        },
        rules,
    );
    times.rebuilt(clock, from);
    Arc::new(schedule)
}

/// Each clock's id by name.
fn index_of(specs: &[ClockSpec]) -> HashMap<Arc<str>, ClockId> {
    specs
        .iter()
        .enumerate()
        .map(|(i, spec)| (Arc::clone(&spec.name), ClockId::from_index(i + 1)))
        .collect()
}

/// New clocks for a plan update, worked out on the control side
/// ([`ClockControl::reconfigure`]) and installed when the update is about to swap
/// ([`ClockControl::install`]).
#[derive(Debug)]
pub(crate) struct Reconfigured {
    specs: Vec<ClockSpec>,
    curves: Vec<RateCurve>,
    running: Vec<f64>,
    parents: Vec<ClockId>,
    /// Per new clock (by id; 0 the root), the id of the clock it keeps, if any.
    carried: Vec<Option<usize>>,
    /// Per new clock (by id), whether its time is integrated on the show.
    integrated: Vec<bool>,
    /// The kept clocks whose config rate the update edits, by new id, with the new rate:
    /// applied when the show has taken the update ([`ClockControl::commit`]).
    edits: Vec<(usize, f64)>,
    /// Wall seconds a config rate edit eases over.
    transition: f64,
    /// Per new clock (by id), its kept clock's edit end.
    edit_ends: Vec<(f64, Generation)>,
    /// Per new clock (by id), whether a command holds its kept clock.
    commanded: Vec<bool>,
    pub(crate) set: Arc<ClockSet>,
}

/// The control side's clocks as they were before an update installed new ones, kept until
/// the show takes them.
#[derive(Debug)]
struct Saved {
    specs: Vec<ClockSpec>,
    curves: Vec<RateCurve>,
    running: Vec<f64>,
    integrated: Vec<bool>,
    parents: Vec<ClockId>,
    clock_epoch: u64,
    set: Arc<ClockSet>,
    /// The installed update's config rate edits and their transition, applied at the commit.
    edits: Vec<(usize, f64)>,
    transition: f64,
    /// Commands that came while the show had not taken the update, in order, for the
    /// installed clocks: applied at the commit.
    held: Vec<(ClockId, ClockCommand)>,
    /// The release before the update.
    release: f64,
    /// The edit ends before the update.
    edit_ends: Vec<(f64, Generation)>,
    /// Which clocks a command held before the update.
    commanded: Vec<bool>,
}

/// One clock's entry in the show's table at a tick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TableEntry {
    /// Its time and rate against the wall clock.
    pub(crate) time: ClockTime,
    /// Whether every clock from it up to the root inherits: then its time is the wall
    /// clock's, copied, and a node on it sees `tick.t` and `tick.dt` themselves.
    pub(crate) root_chain: bool,
    /// Its and its parent's time at this tick, what an integrated clock steps from at the
    /// next ([`ClockSchedule::step`]). Kept by integrated clocks and clocks with pieces; an
    /// inheriting clock leaves it alone (its own rate is 1).
    pub(crate) anchor: Anchor,
}

impl TableEntry {
    /// The root at wall time `w`.
    const fn root(w: f64) -> Self {
        Self {
            time: ClockTime::root(w),
            root_chain: true,
            anchor: Anchor::new(w, w, 1.0),
        }
    }
}

/// The show's tables for a plan update's clocks, made on the control side and swapped in
/// by the show ([`ShowClocks::swap`]); after the swap it holds the old tables, carried back
/// to the control side to be freed.
pub(crate) struct ClockSwap {
    clock_epoch: u64,
    parents: Vec<ClockId>,
    live: Vec<Option<Live>>,
    carried: Vec<Option<usize>>,
    /// One entry per clock, the root included.
    table: Vec<TableEntry>,
    /// The plan's live rate inputs, for the executor.
    pub(crate) inputs: Vec<ClockInput>,
    /// The update's transition: what a clock's release lasts from the swap on.
    release: f64,
    /// Where the show publishes its table for these clocks ([`ClockTable`]), sized for them;
    /// after the swap, the old one, to be freed on the control side.
    out: Mailbox<ClockTable>,
}

impl std::fmt::Debug for ClockSwap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClockSwap")
            .field("clock_epoch", &self.clock_epoch)
            .field("table", &self.table)
            .finish_non_exhaustive()
    }
}

/// One clock as the show last published it ([`ShowClocks::publish`]).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct ClockSample {
    /// Its show time.
    s: f64,
    /// Its show seconds per wall second.
    wall_rate: f64,
    /// Its own rate, against its parent.
    rate: f64,
}

/// The show's clock table as it publishes it: one sample per clock by id (the root's
/// first), sized by the control side, so filling it never allocates.
#[derive(Debug, Clone, Default)]
pub(crate) struct ClockTable {
    /// The clock epoch of the clocks it holds.
    clock_epoch: u64,
    /// The tick's wall time ([`rasl_graph::TickContext::wall_time`]: the runtime's clock).
    at: f64,
    /// The tick's time (`tick.t`), what the control side's rate curves count in.
    t: f64,
    clocks: Vec<ClockSample>,
}

impl ClockTable {
    /// The table of `specs` before any tick: every clock at show time 0, at its config rate.
    fn of(clock_epoch: u64, specs: &[ClockSpec]) -> Self {
        let mut clocks = vec![
            ClockSample {
                s: 0.0,
                wall_rate: 1.0,
                rate: 1.0,
            };
            specs.len() + 1
        ];
        for (i, spec) in specs.iter().enumerate() {
            let parent = clocks[spec.parent.index()].wall_rate;
            clocks[i + 1] = ClockSample {
                s: 0.0,
                wall_rate: spec.rate * parent,
                rate: spec.rate,
            };
        }
        Self {
            clock_epoch,
            at: 0.0,
            t: 0.0,
            clocks,
        }
    }
}

/// Every clock of the running plan, as the show last published them
/// ([`crate::RuntimeHandle::clocks`]).
#[derive(Debug, Clone, PartialEq)]
pub struct ClockReads {
    /// The wall time of the tick they were read at, on the runtime's clock (the clock node
    /// events are stamped on); 0 before the first tick.
    pub at: f64,
    /// Every clock, the show's first, then each nested graph's, parents first.
    pub clocks: Vec<ClockRead>,
}

/// One clock at the tick [`ClockReads::at`].
#[derive(Debug, Clone, PartialEq)]
pub struct ClockRead {
    /// Its graph's path: `""` for the show's, a nested graph's path id (`left/inner`).
    pub name: Arc<str>,
    /// The clock it sits inside; `None` for the show's.
    pub parent: Option<Arc<str>>,
    /// Its own rate then, against its parent (as config writes a rate), whatever the parent
    /// runs at.
    pub rate: f64,
    /// Its show seconds per wall second then: its own rate times every parent's.
    pub wall_rate: f64,
    /// Its show time then; between reads it advances at `wall_rate`.
    pub show_time: f64,
    /// The running plan's rate for it, against its parent.
    pub plan_rate: f64,
    /// A command (`SetRate` or `Stop`) set a rate the plan does not say. Ends with a `Start`
    /// or `SetRate` back to the plan's rate, a plan update that edits this clock's rate, or
    /// the clock's removal; a command an update in flight dropped never sets it.
    pub commanded: bool,
    /// It follows a live rate input: a command on it waits until the input goes absent.
    pub live: bool,
}

/// The plan's clocks as the reads name them, for one clock epoch.
#[derive(Debug)]
struct ClockNames {
    clock_epoch: u64,
    specs: Vec<ClockSpec>,
    /// Per clock by id: whether it follows a live rate input.
    live: Vec<bool>,
}

/// The clocks the show runs, as the reads see them: its table's reader and what the control
/// side knows of those clocks.
struct Shown {
    reader: MailboxReader<ClockTable>,
    names: Arc<ClockNames>,
    /// Per clock by id: whether a command holds a rate the plan does not say.
    commanded: Vec<bool>,
}

/// What the control side shares with every [`crate::RuntimeHandle`] about the clocks. The
/// show never touches it.
pub(crate) struct ClockHub {
    state: Mutex<HubState>,
    /// A receiver of the control side's clock watch ([`ClockControl::bump`]), cloned for each
    /// subscriber: the sender stays with the control side, so the watch closes with it.
    changes: tokio::sync::watch::Receiver<u64>,
}

struct HubState {
    shown: Shown,
    /// The clocks a command may name now: the control side's (an installed update's, from
    /// its install on).
    accepts: HashSet<Arc<str>>,
}

impl std::fmt::Debug for ClockHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClockHub").finish_non_exhaustive()
    }
}

impl ClockHub {
    fn state(&self) -> std::sync::MutexGuard<'_, HubState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Check a command for the clock named `name` now: the same checks the control side
    /// applies it with.
    pub(crate) fn check(&self, name: &str, command: &ClockCommand) -> Result<(), ClockError> {
        if !self.state().accepts.contains(name) {
            return Err(ClockError::NoSuchClock(name.to_owned()));
        }
        if !command.is_valid() {
            return Err(ClockError::Command(name.to_owned()));
        }
        Ok(())
    }

    /// The newest table the show published, joined with the names of its clock epoch.
    pub(crate) fn reads(&self) -> ClockReads {
        let mut state = self.state();
        let shown = &mut state.shown;
        let (table, _) = shown.reader.latest();
        let names = &shown.names;
        if table.clock_epoch != names.clock_epoch || table.clocks.len() != names.specs.len() + 1 {
            // The reader is the table of its own clock epoch: never seen
            debug_assert!(false, "a clock table read with another epoch's names");
            tracing::error!(
                table = table.clock_epoch,
                names = names.clock_epoch,
                "clock_table_mismatch"
            );
            return ClockReads {
                at: table.at,
                clocks: Vec::new(),
            };
        }
        let clocks = names
            .specs
            .iter()
            .enumerate()
            .map(|(i, spec)| {
                let sample = table.clocks[i + 1];
                ClockRead {
                    name: Arc::clone(&spec.name),
                    parent: (spec.parent != ClockId::ROOT)
                        .then(|| names.specs.get(spec.parent.index() - 1))
                        .flatten()
                        .map(|p| Arc::clone(&p.name)),
                    rate: sample.rate,
                    wall_rate: sample.wall_rate,
                    show_time: sample.s,
                    plan_rate: spec.rate,
                    commanded: shown.commanded.get(i + 1).copied().unwrap_or(false),
                    live: names.live.get(i + 1).copied().unwrap_or(false),
                }
            })
            .collect();
        ClockReads {
            at: table.at,
            clocks,
        }
    }

    /// Hold the readers' lock (the show must never need it).
    #[cfg(test)]
    pub(crate) fn hold(&self) -> std::sync::MutexGuard<'_, impl Sized> {
        self.state()
    }

    /// A receiver of the clock watch, with its value now seen.
    pub(crate) fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        let mut changes = self.changes.clone();
        changes.mark_unchanged();
        changes
    }
}

/// A rate command for one clock.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClockCommand {
    /// Ease the clock's rate to `rate` over `seconds` of wall time.
    SetRate {
        /// Show seconds per parent second, 0 or more.
        rate: f64,
        /// Wall seconds, 0 or more (0 steps the rate; show time stays continuous).
        seconds: f64,
    },
    /// Ease the rate from where it is to the clock's running rate over `seconds`: the last
    /// non-zero rate a `SetRate` gave it, else its configured rate, else 1 (a clock
    /// configured at `rate 0` starts paused, and `Start` runs it at 1).
    Start {
        /// Wall seconds.
        seconds: f64,
    },
    /// Ease the rate to 0 over `seconds`: motion slows to a stop instead of freezing.
    Stop {
        /// Wall seconds.
        seconds: f64,
    },
}

/// The control side's clocks: rate curves, the published schedules and the mailbox to the
/// show.
pub(crate) struct ClockControl {
    specs: Vec<ClockSpec>,
    /// Each clock's id by name.
    index: HashMap<Arc<str>, ClockId>,
    /// Each clock's parent, by id (the root's is itself).
    parents: Vec<ClockId>,
    /// Own rate curve per clock, by id; index 0 (the root) unused.
    curves: Vec<RateCurve>,
    current: Arc<ClockSet>,
    /// Every set published that the show may still hold.
    history: Vec<Arc<ClockSet>>,
    writer: Mailbox<Arc<ClockSet>>,
    /// Wall seconds ahead of now that a command takes effect.
    pub(crate) lead: f64,
    /// The rate `Start` goes to, per clock by id (index 0 unused).
    running: Vec<f64>,
    /// The clock epoch of the clocks published.
    clock_epoch: u64,
    /// Per clock by id: whether its time is integrated on the show
    /// ([`integrated_clocks`]: a live rate input, one it had in this run, or a clock above
    /// it that is integrated).
    integrated: Vec<bool>,
    /// The Gauss rules built so far, by point count.
    rules: GaussRules,
    /// The clocks an installed update replaced, until the show takes the new ones.
    saved: Option<Saved>,
    /// Per clock by id: where its last config rate edit ends (wall time, as `tick.t`), cut
    /// where a live command on it starts, and the update that made it.
    edit_ends: Vec<(f64, Generation)>,
    /// The newest update whose rate edits were applied ([`ClockControl::commit`]).
    committed: Generation,
    /// Wall seconds a clock's release lasts on the show ([`ShowClocks`]): the config's
    /// `transition`, as the runtime started or the last update installed it.
    release: f64,
    /// Per clock by id: whether a command holds a rate its config does not say.
    commanded: Vec<bool>,
    /// What the handles read: the clocks the show runs.
    hub: Arc<ClockHub>,
    /// The clock watch the handles subscribe to through `hub`; dropped with this side, which
    /// ends every subscriber's wait.
    changes: tokio::sync::watch::Sender<u64>,
    /// An installed update's table reader and names, until the show takes them.
    pending: Option<Shown>,
    /// The latest wall time (as `tick.t`) a change applied eases until.
    moves_until: f64,
    /// The clock epoch and tick time of the last table the watch saw.
    seen: (u64, f64),
}

impl std::fmt::Debug for ClockControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClockControl")
            .field("clocks", &self.specs.len())
            .finish_non_exhaustive()
    }
}

/// One change to a clock's own rate, applied by [`ClockControl::apply`].
#[derive(Debug, Clone, Copy)]
enum Change {
    /// A plan update's config rate edit to `rate`, eased over `seconds` (decision 9).
    Edit { id: usize, rate: f64, seconds: f64 },
    /// A rate command.
    Command { id: usize, command: ClockCommand },
}

impl ClockCommand {
    /// Whether its rate and seconds are finite numbers. A negative rate is taken as 0, and
    /// negative seconds as 0 (a step).
    pub fn is_valid(&self) -> bool {
        match *self {
            Self::SetRate { rate, seconds } => rate.is_finite() && seconds.is_finite(),
            Self::Start { seconds } | Self::Stop { seconds } => seconds.is_finite(),
        }
    }
}

impl Reconfigured {
    /// Whether it edits a kept clock's config rate (applied at the commit).
    pub(crate) fn edits_rates(&self) -> bool {
        !self.edits.is_empty()
    }
}

impl ClockControl {
    /// The clocks of a plan starting at wall time 0, with its live rate inputs, and the
    /// show's end; a clock whose live input goes absent eases back to its own rate over
    /// `release` wall seconds (the config's `transition`). `specs` and `inputs` must have
    /// passed [`check_clocks`] and [`check_clock_inputs`]. The show's table is published on
    /// `bell`: the runtime's relayed bell, so the show never wakes a task.
    pub(crate) fn new(
        bell: &Bell,
        specs: &[ClockSpec],
        inputs: &[ClockInput],
        release: f64,
    ) -> (Self, ShowClocks) {
        let release = release_seconds(release);
        let followed = followed_clocks(specs.len(), inputs);
        let parents: Vec<ClockId> = std::iter::once(ClockId::ROOT)
            .chain(specs.iter().map(|s| s.parent))
            .collect();
        let curves: Vec<RateCurve> = std::iter::once(RateCurve::hold(0.0, 1.0))
            .chain(specs.iter().map(|s| RateCurve::hold(0.0, s.rate)))
            .collect();
        let integrated = integrated_clocks(specs, inputs, |_| false);
        let mut times = Times::default();
        let mut schedules = vec![Arc::new(ClockSchedule::Inherits)];
        for (i, spec) in specs.iter().enumerate() {
            let id = i + 1;
            let schedule = first_schedule(spec.rate, integrated[id], 0.0, || {
                times.of(&schedules, &parents, spec.parent.index(), 0.0).s
            });
            schedules.push(Arc::new(schedule));
        }
        let set = Arc::new(ClockSet {
            schedules,
            parents: parents.clone(),
            clock_epoch: 0,
            eases: UpdateEases::default(),
        });
        let (writer, reader) = mailbox(Arc::clone(&set), &Bell::immediate());
        // Every clock starts at show time 0 at wall time 0, at its own config rate
        let table = std::iter::once(TableEntry::root(0.0))
            .chain(specs.iter().map(|spec| TableEntry {
                anchor: Anchor::new(0.0, 0.0, spec.rate),
                ..TableEntry::root(0.0)
            }))
            .collect();
        let (out, table_reader) = mailbox(ClockTable::of(0, specs), bell);
        let (changes, watched) = tokio::sync::watch::channel(0);
        let index = index_of(specs);
        let commanded = vec![false; parents.len()];
        let hub = Arc::new(ClockHub {
            state: Mutex::new(HubState {
                shown: Shown {
                    reader: table_reader,
                    names: Arc::new(ClockNames {
                        clock_epoch: 0,
                        specs: specs.to_vec(),
                        live: followed.clone(),
                    }),
                    commanded: commanded.clone(),
                },
                accepts: index.keys().cloned().collect(),
            }),
            changes: watched,
        });
        let control = Self {
            index,
            specs: specs.to_vec(),
            curves,
            current: Arc::clone(&set),
            history: Vec::new(),
            writer,
            lead: 0.0,
            running: std::iter::once(1.0)
                .chain(
                    specs
                        .iter()
                        .map(|s| if s.rate > 0.0 { s.rate } else { 1.0 }),
                )
                .collect(),
            clock_epoch: 0,
            integrated,
            rules: GaussRules::default(),
            saved: None,
            edit_ends: vec![NO_EDIT; parents.len()],
            committed: Generation::START,
            parents: parents.clone(),
            release,
            commanded,
            hub,
            changes,
            pending: None,
            moves_until: f64::NEG_INFINITY,
            seen: (0, f64::NEG_INFINITY),
        };
        let show = ShowClocks {
            reader,
            clock_epoch: 0,
            current: set,
            table,
            t: 0.0,
            parents,
            live: Live::of(&followed, &[]),
            release,
            release_ends_at: f64::NEG_INFINITY,
            out,
            wall: 0.0,
            published_at: f64::NEG_INFINITY,
            published: None,
        };
        (control, show)
    }

    /// What the handles read and check commands against.
    pub(crate) fn hub(&self) -> &Arc<ClockHub> {
        &self.hub
    }

    /// The id of the clock named `name` (`""` the show's).
    pub(crate) fn id(&self, name: &str) -> Option<ClockId> {
        self.index.get(name).copied()
    }

    /// The schedules now published.
    #[cfg(test)]
    pub(crate) fn current(&self) -> &Arc<ClockSet> {
        &self.current
    }

    /// The schedules the show runs on: while an update's new clocks wait for the swap, the
    /// ones they replace.
    pub(crate) fn shown(&self) -> &Arc<ClockSet> {
        self.saved
            .as_ref()
            .map_or(&self.current, |saved| &saved.set)
    }

    /// Whether `clock`'s time is integrated on the show.
    #[cfg(test)]
    pub(crate) fn is_integrated(&self, clock: ClockId) -> bool {
        self.integrated.get(clock.index()).copied().unwrap_or(false)
    }

    /// The wall seconds ahead of now that a change takes effect.
    pub(crate) fn lead(&self) -> f64 {
        self.lead
    }

    /// The wall seconds a clock's release lasts, as last installed.
    pub(crate) fn release(&self) -> f64 {
        self.release
    }

    /// Apply `command` to `clock` (any but the root) from wall time `now + lead` and
    /// publish the new schedules; `now` is the wall clock (`tick.t`) now. While an
    /// installed update waits for the show to take it, the command is held and applied at
    /// the commit ([`ClockControl::commit`]), so the clocks the show runs never change under
    /// it. A command that is not [valid](ClockCommand::is_valid) changes nothing (the
    /// runtime refuses it first). See [`ClockControl::apply`] for the cost.
    pub(crate) fn command(&mut self, clock: ClockId, command: ClockCommand, now: f64) {
        let id = clock.index();
        debug_assert!(command.is_valid(), "the runtime refuses {command:?}");
        if id == 0 || id >= self.curves.len() || !command.is_valid() {
            return;
        }
        if let Some(saved) = &mut self.saved {
            saved.held.push((clock, command));
        } else {
            self.cut_edit(id, now);
            self.apply(&[Change::Command { id, command }], now);
        }
        self.bump();
    }

    /// Apply `changes`, in order, to the clocks' own rate curves from wall time
    /// `now + lead`, and publish the new schedules: those of the clocks changed, and of the
    /// clocks below them whose own rate eases then (a held or inherited rate follows its
    /// parent by itself, and an integrated clock steps from its parent on the show). An
    /// integrated clock takes its new rate curve as it is: the show re-anchors it where the
    /// new segment starts. One pass over the clocks, parents first: linear in the number of
    /// clocks (the published set is a new table of every clock's schedule, sharing those
    /// that did not change), plus the cost of each schedule rebuilt.
    fn apply(&mut self, changes: &[Change], now: f64) {
        let at = now + self.lead;
        let mut touched = vec![false; self.curves.len()];
        for &change in changes {
            let (id, rate, seconds) = match change {
                Change::Edit { id, rate, seconds } => (id, rate, seconds),
                Change::Command { id, command } => match command {
                    ClockCommand::SetRate { rate, seconds } => (id, rate.max(0.0), seconds),
                    ClockCommand::Start { seconds } => (id, self.running[id], seconds),
                    ClockCommand::Stop { seconds } => (id, 0.0, seconds),
                },
            };
            if rate > 0.0 {
                // A config rate edit ends a command's hold too (decision 9)
                self.running[id] = rate;
            }
            self.commanded[id] = match change {
                Change::Edit { .. } => false,
                Change::Command { .. } => {
                    self.specs.get(id - 1).is_some_and(|spec| rate != spec.rate)
                }
            };
            self.moves_until = self.moves_until.max(at + seconds.max(0.0));
            self.curves[id].ease_to(at, rate, seconds.max(0.0));
            self.curves[id].compact(now);
            touched[id] = true;
        }
        let mut schedules = self.current.schedules.clone();
        // Whether a clock's schedule, or one above it, changes from `at` on
        let mut changed = vec![false; schedules.len()];
        let mut times = Times::default();
        for id in 1..schedules.len() {
            if self.integrated[id] {
                // It and every clock below it step from their parents on the show
                if touched[id] {
                    schedules[id] = Arc::new(ClockSchedule::OnShow(self.curves[id].clone()));
                }
                continue;
            }
            let parent = self.parents[id].index();
            let follows =
                changed[parent] && !schedules[id].inherits() && self.curves[id].eases_after(at);
            if touched[id] || follows {
                self.curves[id].compact(now);
                schedules[id] = rebuild(
                    &schedules,
                    &self.parents,
                    &mut times,
                    &mut self.rules,
                    id,
                    &self.curves[id],
                    at,
                    now,
                );
            }
            changed[id] = touched[id] || changed[parent];
        }
        let set = ClockSet {
            schedules,
            parents: self.parents.clone(),
            clock_epoch: self.clock_epoch,
            eases: eases_of(&self.edit_ends, self.committed),
        };
        self.publish(Arc::new(set));
        self.share_commanded();
    }

    /// Show the handles which clocks a command holds, while they read the clocks this side
    /// applies changes to (no update waits for the show).
    fn share_commanded(&self) {
        if self.saved.is_none() {
            self.hub.state().shown.commanded.clone_from(&self.commanded);
        }
    }

    /// Let the handles check commands against the clocks this side holds now.
    fn share_names(&self) {
        self.hub.state().accepts = self.index.keys().cloned().collect();
    }

    /// The clock watch's turn, on the control side: when the show has published a table
    /// since the last turn, bump the watch if a clock follows a live input, or the previous
    /// table was not past the end of the last change applied (so the first table after an
    /// ease ends bumps it too).
    pub(crate) fn watch_due(&mut self) {
        let (seen, live) = {
            let mut state = self.hub.state();
            let shown = &mut state.shown;
            let (table, _) = shown.reader.latest();
            let live = shown.names.live.iter().any(|&l| l);
            ((table.clock_epoch, table.t), live)
        };
        if seen == self.seen {
            return;
        }
        // The first table after an ease's end is the one whose predecessor was at or
        // before it
        let before = std::mem::replace(&mut self.seen, seen).1;
        if live || before <= self.moves_until {
            self.bump();
        }
    }

    /// The clocks `specs` (checked by [`check_clocks`]), with the live rate inputs `inputs`
    /// (checked by [`check_clock_inputs`]), as a plan update brings them, new clocks
    /// starting from wall time `at`: see the module docs. A kept clock keeps its schedule
    /// (a new one when it becomes integrated, which the show anchors where it is at the
    /// swap) and its parent (a plan update that moves one is refused before this); a config
    /// rate edit, eased over `transition` wall seconds, waits for the show to take the
    /// update ([`ClockControl::commit`]), so a swap however late never moves a kept clock.
    /// Integrated clocks follow [`integrated_clocks`], this run's record included.
    /// Publishes nothing; [`ClockControl::install`] applies it. Linear in the number of
    /// clocks.
    pub(crate) fn reconfigure(
        &mut self,
        specs: &[ClockSpec],
        inputs: &[ClockInput],
        transition: f64,
        at: f64,
    ) -> Reconfigured {
        let parents: Vec<ClockId> = std::iter::once(ClockId::ROOT)
            .chain(specs.iter().map(|s| s.parent))
            .collect();
        let kept: Vec<Option<usize>> = specs
            .iter()
            .map(|spec| self.id(&spec.name).map(ClockId::index))
            .collect();
        // Once integrated, until the clock is removed or the show restarts (rule 3)
        let integrated = integrated_clocks(specs, inputs, |id| {
            kept[id - 1].is_some_and(|j| self.integrated[j])
        });
        let mut curves = vec![RateCurve::hold(0.0, 1.0)];
        let mut running = vec![1.0];
        let mut carried = vec![Some(0)];
        let mut commanded = vec![false];
        let mut edits = Vec::new();
        let mut schedules = vec![Arc::new(ClockSchedule::Inherits)];
        let mut times = Times::default();
        for (i, spec) in specs.iter().enumerate() {
            let id = i + 1;
            let (curve, run, schedule) = match kept[i] {
                Some(j) => {
                    if spec.rate != self.specs[j - 1].rate {
                        edits.push((id, spec.rate));
                    }
                    let schedule = &self.current.schedules[j];
                    let schedule =
                        if integrated[id] && !matches!(**schedule, ClockSchedule::OnShow(_)) {
                            Arc::new(ClockSchedule::OnShow(self.curves[j].clone()))
                        } else {
                            Arc::clone(schedule)
                        };
                    (self.curves[j].clone(), self.running[j], schedule)
                }
                None => {
                    let schedule = first_schedule(spec.rate, integrated[id], at, || {
                        times.of(&schedules, &parents, spec.parent.index(), at).s
                    });
                    let run = if spec.rate > 0.0 { spec.rate } else { 1.0 };
                    (RateCurve::hold(at, spec.rate), run, Arc::new(schedule))
                }
            };
            schedules.push(schedule);
            curves.push(curve);
            running.push(run);
            carried.push(kept[i]);
            commanded.push(kept[i].is_some_and(|j| self.commanded[j]));
        }
        let edit_ends: Vec<(f64, Generation)> = carried
            .iter()
            .map(|kept| {
                kept.and_then(|j| self.edit_ends.get(j).copied())
                    .unwrap_or(NO_EDIT)
            })
            .collect();
        Reconfigured {
            specs: specs.to_vec(),
            curves,
            running,
            set: Arc::new(ClockSet {
                schedules,
                parents: parents.clone(),
                clock_epoch: self.clock_epoch + 1,
                eases: eases_of(&edit_ends, self.committed),
            }),
            parents,
            carried,
            integrated,
            edits,
            transition: release_seconds(transition),
            edit_ends,
            commanded,
        }
    }

    /// Take the clocks `reconfigured` worked out, with the live rate inputs `inputs`
    /// (checked by [`check_clock_inputs`]): publish their schedules under a new clock epoch,
    /// and give back the show's tables for them, for the swap, their table published on
    /// `bell` (the runtime's relayed bell). The clocks they replace are kept until
    /// [`ClockControl::commit`] or [`ClockControl::rollback`].
    pub(crate) fn install(
        &mut self,
        reconfigured: Reconfigured,
        inputs: &[ClockInput],
        bell: &Bell,
    ) -> ClockSwap {
        let Reconfigured {
            specs,
            curves,
            running,
            parents,
            carried,
            integrated,
            edits,
            transition,
            edit_ends,
            commanded,
            set,
        } = reconfigured;
        let release = std::mem::replace(&mut self.release, transition);
        let followed = followed_clocks(specs.len(), inputs);
        // Every integrated clock without an input keeps a slot, so a release goes on across
        // updates: one whose input this update removes starts one at the swap, and one an
        // earlier update released carries its release on
        let released: Vec<bool> = integrated
            .iter()
            .zip(&followed)
            .map(|(&i, &f)| i && !f)
            .collect();
        let live = Live::of(&followed, &released);
        let (out, reader) = mailbox(ClockTable::of(set.clock_epoch, &specs), bell);
        self.pending = Some(Shown {
            reader,
            names: Arc::new(ClockNames {
                clock_epoch: set.clock_epoch,
                specs: specs.clone(),
                live: followed.clone(),
            }),
            commanded: commanded.clone(),
        });
        let saved = Saved {
            specs: std::mem::replace(&mut self.specs, specs),
            curves: std::mem::replace(&mut self.curves, curves),
            running: std::mem::replace(&mut self.running, running),
            integrated: std::mem::replace(&mut self.integrated, integrated),
            parents: std::mem::replace(&mut self.parents, parents),
            clock_epoch: self.clock_epoch,
            set: Arc::clone(&self.current),
            edits,
            transition,
            held: Vec::new(),
            release,
            edit_ends: std::mem::replace(&mut self.edit_ends, edit_ends),
            commanded: std::mem::replace(&mut self.commanded, commanded),
        };
        self.index = index_of(&self.specs);
        self.share_names();
        // Updates are serialized: each install is committed or rolled back before the next
        debug_assert!(self.saved.is_none(), "an install waits for the last swap");
        self.saved = Some(saved);
        self.clock_epoch = set.clock_epoch;
        self.publish(set);
        let mut swap_inputs = Vec::with_capacity(inputs.len());
        swap_inputs.extend_from_slice(inputs);
        ClockSwap {
            clock_epoch: self.clock_epoch,
            parents: self.parents.clone(),
            live,
            table: vec![TableEntry::root(0.0); self.parents.len()],
            carried,
            inputs: swap_inputs,
            release: self.release,
            out,
        }
    }

    /// The show took the clocks last installed, those of the update `generation`, at about
    /// wall time `now`: forget the ones they replaced, then apply the update's config rate
    /// edits and the commands held for it, in that order, from `now + lead`. The clock sets
    /// published from here on carry `generation` as committed, and where each edit ends
    /// ([`UpdateEases`]); a held command cuts an edit on its clock.
    pub(crate) fn commit(&mut self, now: f64, generation: Generation) {
        let Some(saved) = self.saved.take() else {
            return;
        };
        // The show runs these clocks, and publishes their table, from the swap on
        if let Some(shown) = self.pending.take() {
            self.hub.state().shown = shown;
        }
        self.committed = generation;
        let at = now + self.lead;
        // A release the update started, by removing a live input, eases this long
        self.moves_until = self.moves_until.max(at + saved.transition);
        for &(id, _) in &saved.edits {
            self.edit_ends[id] = (at + saved.transition, generation);
        }
        for &(clock, _) in &saved.held {
            self.cut_edit(clock.index(), now);
        }
        let changes: Vec<Change> = saved
            .edits
            .iter()
            .map(|&(id, rate)| Change::Edit {
                id,
                rate,
                seconds: saved.transition,
            })
            .chain(saved.held.iter().map(|&(clock, command)| Change::Command {
                id: clock.index(),
                command,
            }))
            .collect();
        if !changes.is_empty() {
            self.apply(&changes, now);
        }
        self.bump();
    }

    /// At the end of a run at wall time `now`, with the clock epoch of the clocks the show
    /// stopped on and the generation it ran: keep the installed clocks if it took them
    /// (committed as `generation`'s), else go back to the ones they replaced. Covers every way a swap can be lost (never sent, or sent to a show that
    /// stopped or failed first).
    pub(crate) fn end_run(&mut self, shown: u64, now: f64, generation: Generation) {
        if self.saved.as_ref().is_some_and(|s| s.clock_epoch == shown) {
            self.rollback();
        }
        self.commit(now, generation);
    }

    /// A live command on clock `id` from `now + lead` ends any config rate edit on it there.
    fn cut_edit(&mut self, id: usize, now: f64) {
        let at = now + self.lead;
        if let Some((end, _)) = self.edit_ends.get_mut(id) {
            *end = end.min(at);
        }
    }

    /// The show will never take the clocks last installed (the run stopped with the swap
    /// unsent, or the show thread failed): go back to the ones they replaced and publish
    /// those again, so commands reach the clocks the show runs. The update's rate edits and
    /// the commands held for it are dropped, and logged.
    pub(crate) fn rollback(&mut self) {
        let Some(saved) = self.saved.take() else {
            return;
        };
        for (clock, command) in &saved.held {
            let name = self
                .specs
                .get(clock.index().wrapping_sub(1))
                .map(|s| &*s.name);
            tracing::warn!(clock = ?name, command = ?command, "clock_command_dropped");
        }
        self.specs = saved.specs;
        self.curves = saved.curves;
        self.running = saved.running;
        self.integrated = saved.integrated;
        self.parents = saved.parents;
        self.release = saved.release;
        self.edit_ends = saved.edit_ends;
        self.commanded = saved.commanded;
        self.index = index_of(&self.specs);
        self.clock_epoch = saved.clock_epoch;
        self.publish(saved.set);
        self.pending = None;
        self.share_names();
        self.bump();
    }

    /// Tell every subscriber of the clock watch the reads have news.
    fn bump(&self) {
        self.changes.send_modify(|n| *n = n.wrapping_add(1));
    }

    fn publish(&mut self, set: Arc<ClockSet>) {
        let old = std::mem::replace(&mut self.current, Arc::clone(&set));
        self.history.push(old);
        self.writer.put(|slot| *slot = set);
        self.prune();
    }

    /// Free the sets the show and the mailbox have let go of.
    pub(crate) fn prune(&mut self) {
        self.history.retain(|set| Arc::strong_count(set) > 1);
    }
}

/// No config rate edit on a clock.
const NO_EDIT: (f64, Generation) = (f64::NEG_INFINITY, Generation::START);

/// The clock eases a published set carries: `committed`, and the latest edit end that holds
/// SETTLED for it ([`crate::settle::holds`]).
fn eases_of(edit_ends: &[(f64, Generation)], committed: Generation) -> UpdateEases {
    let ends_at = edit_ends
        .iter()
        .filter(|(_, by)| crate::settle::holds(*by, committed))
        .map(|(end, _)| *end)
        .fold(f64::NEG_INFINITY, f64::max);
    UpdateEases { committed, ends_at }
}

/// The show's clocks: the newest published set, and each clock's time at this tick.
pub(crate) struct ShowClocks {
    reader: MailboxReader<Arc<ClockSet>>,
    /// The clock epoch of the plan's clocks: a newer set waits for the swap.
    clock_epoch: u64,
    current: Arc<ClockSet>,
    /// Each clock's entry at this tick, by id; sized by the control side.
    table: Vec<TableEntry>,
    /// The wall time of this tick.
    t: f64,
    /// Each clock's parent, by id (the root's is itself).
    parents: Vec<ClockId>,
    /// Per clock: its live rate input's state, if it follows one.
    live: Vec<Option<Live>>,
    /// Wall seconds a clock eases back over, from its live input's last rate to its own
    /// rate curve, when the input goes absent: the config's `transition` (0 steps).
    release: f64,
    /// The latest end (tick time) of a release a plan update started, by removing a clock's
    /// live input ([`ShowClocks::swap`]); a release because an input went absent is not one.
    release_ends_at: f64,
    /// Where the table is published for the control side, sized by it.
    out: Mailbox<ClockTable>,
    /// The wall time of this tick ([`rasl_graph::TickContext::wall_time`]).
    wall: f64,
    /// The wall time the table was last published.
    published_at: f64,
    /// On the show thread, counts each table published, for the control side to wake on
    /// ([`ShowClocks::signal_publishes`]).
    published: Option<Mailbox<u64>>,
}

/// A clock's live rate input (T7), as the show last read it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Live {
    /// The input's value read at the end of the last tick: `Some` a rate relative to the
    /// parent (non-finite values held out, negative clamped to 0), `None` absent, when the
    /// clock runs at its own rate curve.
    fed: Option<f64>,
    /// While it eases back after its input went absent: the wall time the input was read
    /// absent, the own rate it had then, and the wall seconds the release lasts (the
    /// transition then: an update that changes the transition leaves a release under way
    /// as it started).
    easing_back: Option<(f64, f64, f64)>,
    /// Whether the plan gives it an input: false for a clock whose input a plan update
    /// removed, kept so it eases back from the input's last rate.
    followed: bool,
}

impl Live {
    /// Per clock, by id: an input with nothing read yet for each clock `followed` marks,
    /// and a slot with no input for each clock `released` marks (a kept clock whose input
    /// an update removed).
    fn of(followed: &[bool], released: &[bool]) -> Vec<Option<Self>> {
        followed
            .iter()
            .enumerate()
            .map(|(i, &f)| {
                (f || released.get(i).copied().unwrap_or(false)).then_some(Self {
                    fed: None,
                    easing_back: None,
                    followed: f,
                })
            })
            .collect()
    }
}

/// A clock's release at wall time `t`, if it is in one: where it started and the own rate
/// it eases from. A release that has ended is forgotten.
fn releasing(live: &mut Live, t: f64) -> Option<(f64, f64, f64)> {
    match live.easing_back {
        Some((from, _, seconds)) if t >= from + seconds => {
            live.easing_back = None;
            None
        }
        found => found,
    }
}

/// Wall seconds of a release: finite and 0 or more, else 0.
fn release_seconds(seconds: f64) -> f64 {
    if seconds.is_finite() {
        seconds.max(0.0)
    } else {
        0.0
    }
}

impl std::fmt::Debug for ShowClocks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShowClocks")
            .field("table", &self.table)
            .finish_non_exhaustive()
    }
}

impl Default for ShowClocks {
    /// The show's clock alone, at rate 1.
    fn default() -> Self {
        ClockControl::new(&Bell::immediate(), &[ClockSpec::show(1.0)], &[], 0.0).1
    }
}

impl ShowClocks {
    /// At the start of a tick at wall time `t`: take the newest schedules and work out every
    /// clock once, parents first. An integrated clock steps from its anchor: by its live
    /// input's value when it has one, else by its own rate curve; for the release after
    /// its input went absent, by a rate easing from the input's last rate to the curve's
    /// along the quintic. Allocates and frees nothing.
    pub(crate) fn begin_tick(&mut self, t: f64) {
        let (latest, fresh) = self.reader.latest();
        if fresh && latest.clock_epoch == self.clock_epoch {
            // The control side keeps the old set until it sees it let go: not freed here
            self.current = Arc::clone(latest);
        }
        self.t = t;
        let count = self.sized();
        if count == 0 {
            return;
        }
        self.table[0] = TableEntry::root(t);
        for clock in 1..count {
            let parent = &self.table[self.parents[clock].index()];
            let (parent, root_chain) = (parent.time, parent.root_chain);
            let schedule = &*self.current.schedules[clock];
            let entry = &mut self.table[clock];
            match schedule {
                ClockSchedule::Inherits => {
                    entry.time = parent;
                    entry.root_chain = root_chain;
                }
                ClockSchedule::Pieces(_) => {
                    entry.time = schedule.step(t, parent, &mut entry.anchor);
                    entry.root_chain = false;
                }
                ClockSchedule::OnShow(curve) => {
                    let live = self.live[clock].as_mut();
                    entry.time = match live.as_ref().and_then(|live| live.fed) {
                        Some(rel) => entry.anchor.follow(rel, parent),
                        None => match live.and_then(|live| releasing(live, t)) {
                            Some((from, rel, seconds)) => {
                                let x = quintic((t - from) / seconds);
                                let rel = rel + (curve.rate_at(t) - rel) * x;
                                entry.anchor.follow(rel, parent)
                            }
                            None => schedule.step(t, parent, &mut entry.anchor),
                        },
                    };
                    entry.root_chain = false;
                }
            }
        }
    }

    /// Take a plan update's clocks, at the swap: its tables, and the newest schedules of its
    /// clock epoch (published before the swap was sent). The new table is filled with each
    /// clock's entry at the last tick, parents first: a kept clock keeps its own (an
    /// integrated one its anchor, so it goes on from there; one that becomes integrated
    /// starts from its time then); a new integrated clock starts at its parent's time then;
    /// a new closed-form clock is evaluated then. A kept clock that still follows a live
    /// input keeps the value read for it. `swap` is left holding the old tables. Allocates
    /// and frees nothing.
    pub(crate) fn swap(&mut self, swap: &mut ClockSwap) {
        std::mem::swap(&mut self.parents, &mut swap.parents);
        std::mem::swap(&mut self.live, &mut swap.live);
        std::mem::swap(&mut self.table, &mut swap.table);
        std::mem::swap(&mut self.out, &mut swap.out);
        self.clock_epoch = swap.clock_epoch;
        self.release = swap.release;
        let (latest, _) = self.reader.latest();
        debug_assert_eq!(
            latest.clock_epoch, self.clock_epoch,
            "a swap's clocks are published before it is sent"
        );
        // The control side keeps the old set until it sees it let go: not freed here
        let old = if latest.clock_epoch == self.clock_epoch {
            std::mem::replace(&mut self.current, Arc::clone(latest))
        } else {
            Arc::clone(&self.current)
        };
        // `swap.live` and `swap.table` now hold the old states and the last tick's entries
        let t = self.t;
        let count = self.sized();
        if count > 0 {
            self.table[0] = TableEntry::root(t);
        }
        for new in 1..count {
            let parent = self.table[self.parents[new].index()].time;
            let schedule = &*self.current.schedules[new];
            let kept = swap.carried.get(new).copied().flatten().and_then(|o| {
                let entry = swap.table.get(o).copied()?;
                Some((entry, old.schedules.get(o)?.inherits()))
            });
            self.table[new] = match (schedule, kept) {
                // An inheriting clock's own rate is 1; it kept no anchor of its own
                (ClockSchedule::OnShow(_), Some((was, true))) => TableEntry {
                    anchor: Anchor::new(was.time.s, parent.s, 1.0),
                    root_chain: false,
                    ..was
                },
                (ClockSchedule::OnShow(_), Some((was, false))) => TableEntry {
                    root_chain: false,
                    ..was
                },
                (_, Some((was, _))) => was,
                (ClockSchedule::OnShow(curve), None) => {
                    let anchor = Anchor::new(parent.s, parent.s, curve.rate_at(t));
                    TableEntry {
                        time: ClockTime {
                            s: parent.s,
                            rate: anchor.own_rate() * parent.rate,
                        },
                        root_chain: false,
                        anchor,
                    }
                }
                (ClockSchedule::Inherits, None) => TableEntry {
                    time: parent,
                    root_chain: false,
                    anchor: Anchor::new(parent.s, parent.s, 1.0),
                },
                (ClockSchedule::Pieces(_), None) => {
                    let mut anchor = Anchor::new(parent.s, parent.s, 1.0);
                    TableEntry {
                        time: schedule.step(t, parent, &mut anchor),
                        root_chain: false,
                        anchor,
                    }
                }
            };
        }
        drop(old);
        for (new, carried) in swap.carried.iter().enumerate() {
            let Some(old) = *carried else { continue };
            if let (Some(Some(live)), Some(Some(was))) =
                (self.live.get_mut(new), swap.live.get(old))
            {
                if live.followed {
                    live.fed = was.fed;
                    live.easing_back = was.easing_back;
                } else if was.fed.is_some() && self.release > 0.0 {
                    // Its input removed: released from its rate at the last tick
                    let rel = swap.table.get(old).map_or(1.0, |e| e.anchor.own_rate());
                    live.easing_back = Some((t, rel, self.release));
                    self.release_ends_at = self.release_ends_at.max(t + self.release);
                } else {
                    live.easing_back = was.easing_back;
                }
            }
        }
        // The new clocks' table goes out at once: a read right after the update sees them
        self.publish();
    }

    /// After this tick's clocks are worked out ([`ShowClocks::begin_tick`]), at its wall
    /// time `wall`: publish the table if [`crate::show::Show::STATS_INTERVAL`] has passed since it
    /// last was. Allocates and frees nothing.
    pub(crate) fn publish_due(&mut self, wall: f64) {
        self.wall = wall;
        if wall - self.published_at >= crate::show::Show::STATS_INTERVAL {
            self.publish();
        }
    }

    /// Copy every clock's time, its rate against the wall clock and its own rate into the
    /// table the control side reads: one triple-buffer write into a slot it sized. An
    /// inheriting clock's own rate is 1; another's is its anchor's, which each tick sets
    /// from its schedule or its live input, never from its parent's rate. No lock, no
    /// allocation.
    fn publish(&mut self) {
        self.published_at = self.wall;
        let (clock_epoch, at, t) = (self.clock_epoch, self.wall, self.t);
        let (table, schedules) = (&self.table, &self.current.schedules);
        self.out.put(|slot| {
            slot.clock_epoch = clock_epoch;
            slot.at = at;
            slot.t = t;
            for ((sample, entry), schedule) in slot.clocks.iter_mut().zip(table).zip(schedules) {
                *sample = ClockSample {
                    s: entry.time.s,
                    wall_rate: entry.time.rate,
                    rate: if schedule.inherits() {
                        1.0
                    } else {
                        entry.anchor.own_rate()
                    },
                };
            }
        });
        // The table first, then the count the control side wakes on: it reads this table
        if let Some(published) = &mut self.published {
            published.put(|n| *n = n.wrapping_add(1));
        }
    }

    /// Count each table published into `published` from now on (`None` stops it), and give
    /// back the mailbox counted into before. The runtime sets one, on its relayed bell, for
    /// a run on the show thread: its reader wakes the control side, which bumps the clock
    /// watch from the table ([`ClockControl::watch_due`]). Control side, while the show is
    /// not running.
    pub(crate) fn signal_publishes(
        &mut self,
        published: Option<Mailbox<u64>>,
    ) -> Option<Mailbox<u64>> {
        std::mem::replace(&mut self.published, published)
    }

    /// The clock epoch of the clocks this show runs.
    pub(crate) fn clock_epoch(&self) -> u64 {
        self.clock_epoch
    }

    /// The clock eases plan updates started, as the newest set taken carries them.
    pub(crate) fn update_eases(&self) -> UpdateEases {
        self.current.eases
    }

    /// The latest end of a release a plan update started (`-inf` for none).
    pub(crate) fn release_ends_at(&self) -> f64 {
        self.release_ends_at
    }

    /// The value a clock's live rate input read at the end of this tick, for the next:
    /// `None` when the input has nothing (its node disabled, failed, or not yet published).
    /// A non-finite value holds the rate as it is; a negative one is 0. An input that goes
    /// absent starts the clock's release from its rate at this tick.
    pub(crate) fn feed(&mut self, clock: ClockId, value: Option<f64>) {
        let i = clock.index();
        let rel = self
            .table
            .get(i)
            .map_or(1.0, |entry| entry.anchor.own_rate());
        if let Some(Some(live)) = self.live.get_mut(i) {
            let was_fed = live.fed.is_some();
            live.fed = match value {
                Some(v) if v.is_finite() => Some(v.max(0.0)),
                Some(_) => Some(rel),
                None => None,
            };
            if live.fed.is_some() {
                live.easing_back = None;
            } else if was_fed && self.release > 0.0 {
                live.easing_back = Some((self.t, rel, self.release));
            }
        }
    }

    /// How many clocks the table and the schedules both hold: the same number, since the
    /// control side sizes the table for the schedules of its clock epoch. A mismatch is a bug:
    /// it fails a debug build and is logged (the clocks past the shorter then stand still).
    fn sized(&self) -> usize {
        let (table, schedules) = (self.table.len(), self.current.len());
        if table != schedules {
            debug_assert_eq!(
                table, schedules,
                "the show's table is sized for its schedules"
            );
            tracing::error!(table, schedules, "clock_table_mismatch");
        }
        table.min(schedules)
    }

    /// `clock`'s entry at this tick. Every node's clock is in the table (the plan's clocks
    /// were checked with its nodes, [`check_clocks`]); one that is not is a bug: it fails a
    /// debug build, is logged, and the node runs on the show's clock.
    pub(crate) fn entry(&self, clock: ClockId) -> TableEntry {
        if let Some(entry) = self.table.get(clock.index()) {
            return *entry;
        }
        debug_assert!(false, "clock {} is not in the show's table", clock.0);
        tracing::error!(clock = clock.0, "clock_not_in_table");
        self.table
            .get(ClockId::SHOW.index())
            .copied()
            .unwrap_or(TableEntry::root(self.t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str, parent: u32, rate: f64) -> ClockSpec {
        ClockSpec {
            name: name.into(),
            parent: ClockId(parent),
            rate,
        }
    }

    /// The show's clock at rate 1, then `rest`.
    fn with_show(rest: &[ClockSpec]) -> Vec<ClockSpec> {
        std::iter::once(ClockSpec::show(1.0))
            .chain(rest.iter().cloned())
            .collect()
    }

    fn input(clock: u32) -> ClockInput {
        ClockInput {
            clock: ClockId(clock),
            node: "n".into(),
            port: "out".into(),
        }
    }

    fn time(s: f64, rate: f64) -> ClockTime {
        ClockTime { s, rate }
    }

    fn tick(show: &mut ShowClocks, t: f64, clock: u32) -> ClockTime {
        show.begin_tick(t);
        show.entry(ClockId(clock)).time
    }

    #[test]
    fn test_clocks_are_checked() {
        let none = BTreeMap::new();
        let ok = with_show(&[spec("a", 1, 0.5), spec("a/b", 2, 2.0)]);
        assert!(check_clocks(&ok, &none).is_ok());
        assert_eq!(
            check_clocks(&[], &none),
            Err(ClockError::Show(String::new()))
        );
        assert_eq!(
            check_clocks(&[spec("a", 0, 1.0)], &none),
            Err(ClockError::Show("a".into()))
        );
        assert_eq!(
            check_clocks(&with_show(&[spec("a", 0, 1.0)]), &none),
            Err(ClockError::Show("a".into()))
        );
        assert_eq!(
            check_clocks(&with_show(&[spec("a", 1, 1.0), spec("a", 1, 1.0)]), &none),
            Err(ClockError::Duplicate("a".into()))
        );
        assert!(matches!(
            check_clocks(&with_show(&[spec("a", 2, 1.0)]), &none),
            Err(ClockError::Parent(_))
        ));
        assert!(matches!(
            check_clocks(&with_show(&[spec("a", 1, -1.0)]), &none),
            Err(ClockError::Rate { .. })
        ));
        let mut nodes = BTreeMap::new();
        nodes.insert(Arc::from("n"), ClockId(3));
        assert!(matches!(
            check_clocks(&with_show(&[spec("a", 1, 1.0)]), &nodes),
            Err(ClockError::Unknown { .. })
        ));
        nodes.insert(Arc::from("n"), ClockId::ROOT);
        assert!(matches!(
            check_clocks(&with_show(&[spec("a", 1, 1.0)]), &nodes),
            Err(ClockError::Unknown { clock: 0, .. })
        ));
    }

    #[test]
    fn test_live_inputs_are_checked() {
        let clocks = with_show(&[spec("a", 1, 1.0), spec("a/b", 2, 1.0)]);
        assert!(check_clock_inputs(&clocks, &[input(3)]).is_ok());
        // A live clock may hold other graphs: they are integrated under it
        assert!(check_clock_inputs(&clocks, &[input(2)]).is_ok());
        assert!(check_clock_inputs(&clocks, &[input(2), input(3)]).is_ok());
        for clock in [0, 1, 4] {
            assert_eq!(
                check_clock_inputs(&clocks, &[input(clock)]),
                Err(ClockError::InputClock(clock))
            );
        }
        assert_eq!(
            check_clock_inputs(&clocks, &[input(3), input(3)]),
            Err(ClockError::InputClock(3))
        );
    }

    #[test]
    fn test_an_inheriting_chain_is_the_wall_clock_bit_for_bit() {
        let mut specs = vec![ClockSpec::show(1.0)];
        for depth in 1..50u32 {
            specs.push(spec(&format!("g{depth}"), depth, 1.0));
        }
        let (control, mut show) = ClockControl::new(&Bell::immediate(), &specs, &[], 0.0);
        for t in [0.0, 0.1, 0.30000000000000004, 12345.678, 1e7 + 0.1] {
            show.begin_tick(t);
            let entry = show.entry(ClockId(50));
            assert_eq!(entry.time, ClockTime::root(t));
            assert!(entry.root_chain);
            assert_eq!(
                control.current().at(ClockId(50), t),
                Some(ClockTime::root(t))
            );
        }
    }

    /// `name`'s read in `hub`'s reads.
    fn commanded(hub: &ClockHub, name: &str) -> (bool, f64) {
        let reads = hub.reads();
        let read = reads.clocks.iter().find(|c| &*c.name == name).unwrap();
        (read.commanded, read.plan_rate)
    }

    /// A command that comes while an update waits for the show is held for its clocks: the
    /// commit applies it, a rollback drops it, and neither shows it before.
    #[test]
    fn test_a_command_held_for_an_update_shows_once_committed_and_never_once_rolled_back() {
        let stop = ClockCommand::Stop { seconds: 0.0 };
        for commit in [true, false] {
            let (mut control, _show) = ClockControl::new(
                &Bell::immediate(),
                &with_show(&[spec("a", 1, 1.0)]),
                &[],
                0.0,
            );
            let hub = Arc::clone(control.hub());
            let mut changes = hub.subscribe();
            let next = control.reconfigure(&with_show(&[spec("a", 1, 0.5)]), &[], 0.0, 0.0);
            let _swap = control.install(next, &[], &Bell::immediate());
            let a = control.id("a").unwrap();
            control.command(a, stop, 0.0);
            assert_eq!(commanded(&hub, "a"), (false, 1.0), "held, not applied");
            changes.borrow_and_update();
            if commit {
                control.commit(0.0, Generation::START.next());
                assert_eq!(commanded(&hub, "a"), (true, 0.5));
            } else {
                control.rollback();
                assert_eq!(commanded(&hub, "a"), (false, 1.0));
                assert_eq!(control.curves[a.index()].final_rate(), 1.0, "dropped");
            }
            assert!(changes.has_changed().unwrap(), "commit {commit}");
        }
    }

    /// A command before an update is kept by a rollback, which goes back to the clocks the
    /// show runs, and ended by a commit that edits the clock's rate.
    #[test]
    fn test_a_command_before_an_update_survives_its_rollback_and_ends_at_its_rate_edit() {
        for commit in [true, false] {
            let (mut control, _show) = ClockControl::new(
                &Bell::immediate(),
                &with_show(&[spec("a", 1, 1.0)]),
                &[],
                0.0,
            );
            let hub = Arc::clone(control.hub());
            let a = control.id("a").unwrap();
            control.command(a, ClockCommand::Stop { seconds: 0.0 }, 0.0);
            assert_eq!(commanded(&hub, "a"), (true, 1.0));
            let next = control.reconfigure(&with_show(&[spec("a", 1, 0.5)]), &[], 0.0, 0.0);
            let _swap = control.install(next, &[], &Bell::immediate());
            if commit {
                control.commit(0.0, Generation::START.next());
                assert_eq!(commanded(&hub, "a"), (false, 0.5));
            } else {
                control.rollback();
                assert_eq!(commanded(&hub, "a"), (true, 1.0));
            }
        }
    }

    /// A rollback of an update that removed a clock gives each kept clock its own flag back,
    /// by the clocks the show runs.
    #[test]
    fn test_a_rollback_of_an_update_that_removed_a_clock_keeps_each_clock_its_flag() {
        let both = with_show(&[spec("a", 1, 1.0), spec("b", 1, 1.0)]);
        let (mut control, _show) = ClockControl::new(&Bell::immediate(), &both, &[], 0.0);
        let hub = Arc::clone(control.hub());
        let (a, b) = (control.id("a").unwrap(), control.id("b").unwrap());
        control.command(b, ClockCommand::Stop { seconds: 0.0 }, 0.0);
        let next = control.reconfigure(&with_show(&[spec("b", 1, 1.0)]), &[], 0.0, 0.0);
        let _swap = control.install(next, &[], &Bell::immediate());
        control.rollback();
        // A command at the plan's rate: shares the flags again, sets none
        let plan = ClockCommand::SetRate {
            rate: 1.0,
            seconds: 0.0,
        };
        control.command(a, plan, 0.0);
        assert_eq!(commanded(&hub, "a"), (false, 1.0));
        assert_eq!(commanded(&hub, "b"), (true, 1.0));
    }

    #[test]
    fn test_start_runs_a_clock_configured_paused_and_returns_to_the_last_rate_set() {
        let (mut control, mut show) = ClockControl::new(
            &Bell::immediate(),
            &with_show(&[spec("a", 1, 0.0)]),
            &[],
            0.0,
        );
        let a = control.id("a").unwrap();
        control.command(a, ClockCommand::Start { seconds: 0.0 }, 1.0);
        assert_eq!(tick(&mut show, 2.0, 2), time(1.0, 1.0));
        control.command(
            a,
            ClockCommand::SetRate {
                rate: 2.0,
                seconds: 0.0,
            },
            2.0,
        );
        control.command(a, ClockCommand::Stop { seconds: 0.0 }, 3.0);
        control.command(a, ClockCommand::Start { seconds: 0.0 }, 4.0);
        assert_eq!(tick(&mut show, 5.0, 2), time(1.0 + 2.0 + 2.0, 2.0));
    }

    #[test]
    fn test_a_command_reaches_the_show_and_old_sets_are_freed_on_the_control_side() {
        let (mut control, mut show) = ClockControl::new(
            &Bell::immediate(),
            &with_show(&[spec("a", 1, 1.0)]),
            &[],
            0.0,
        );
        let a = control.id("a").unwrap();
        assert_eq!(tick(&mut show, 1.0, 2), time(1.0, 1.0));
        control.command(a, ClockCommand::Stop { seconds: 1.0 }, 1.0);
        // The ease's area comes from a Gauss rule: exact to rounding, not bit for bit
        let stopped = tick(&mut show, 3.0, 2);
        assert!(
            (stopped.s - 1.5).abs() < 1e-12 && stopped.rate == 0.0,
            "{stopped:?}"
        );
        control.command(a, ClockCommand::Start { seconds: 0.0 }, 4.0);
        let started = tick(&mut show, 5.0, 2);
        assert!(
            (started.s - 2.5).abs() < 1e-12 && started.rate == 1.0,
            "{started:?}"
        );
        // Sets the show and the mailbox let go of are freed on the control side: however
        // many commands, the history holds only what the mailbox's slots may still hand out
        for i in 0..20 {
            let at = 6.0 + f64::from(i);
            control.command(
                a,
                ClockCommand::SetRate {
                    rate: 1.0,
                    seconds: 0.5,
                },
                at,
            );
            show.begin_tick(at + 0.25);
        }
        control.prune();
        assert!(control.history.len() <= 3, "{}", control.history.len());
    }

    #[test]
    fn test_a_command_on_a_parent_moves_its_children() {
        let specs = with_show(&[spec("a", 1, 1.0), spec("a/b", 2, 0.5), spec("a/c", 2, 1.0)]);
        let (mut control, mut show) = ClockControl::new(&Bell::immediate(), &specs, &[], 0.0);
        let a = control.id("a").unwrap();
        control.command(
            a,
            ClockCommand::SetRate {
                rate: 2.0,
                seconds: 0.0,
            },
            2.0,
        );
        assert_eq!(tick(&mut show, 4.0, 2), time(6.0, 2.0));
        assert_eq!(show.entry(ClockId(3)).time, time(3.0, 1.0));
        // An inheriting child copies it, no longer the wall clock
        assert_eq!(show.entry(ClockId(4)).time, time(6.0, 2.0));
        assert!(!show.entry(ClockId(4)).root_chain);
        // Stopping the show stops every graph in it
        control.command(ClockId::SHOW, ClockCommand::Stop { seconds: 0.0 }, 4.0);
        for t in [5.0, 9.0] {
            assert_eq!(tick(&mut show, t, 2), time(6.0, 0.0));
            assert_eq!(show.entry(ClockId(3)).time, time(3.0, 0.0));
            assert_eq!(show.entry(ClockId::SHOW).time, time(4.0, 0.0));
        }
    }

    #[test]
    fn test_a_command_on_a_parent_rebuilds_a_child_easing_under_it() {
        // The child eases from 1 to 0.5 over [1, 3]; the parent stops at 2, mid-ease. The
        // child's easing piece must carry the parent's new rate: its time holds from 2
        let specs = with_show(&[spec("a", 1, 1.0), spec("a/b", 2, 1.0)]);
        let (mut control, mut show) = ClockControl::new(&Bell::immediate(), &specs, &[], 0.0);
        let (a, b) = (control.id("a").unwrap(), control.id("a/b").unwrap());
        control.command(
            b,
            ClockCommand::SetRate {
                rate: 0.5,
                seconds: 2.0,
            },
            1.0,
        );
        let before = control.current().at(b, 2.0).unwrap();
        control.command(a, ClockCommand::Stop { seconds: 0.0 }, 2.0);
        for t in [2.5, 3.0, 10.0] {
            assert_eq!(tick(&mut show, t, 3), time(before.s, 0.0), "{t}");
        }
    }

    #[test]
    fn test_a_command_keeps_unrelated_schedules_pointer_equal() {
        let specs = with_show(&[
            spec("a", 1, 0.5),
            spec("a/x", 2, 2.0),
            spec("b", 1, 0.25),
            spec("b/y", 4, 3.0),
        ]);
        let (mut control, _show) = ClockControl::new(&Bell::immediate(), &specs, &[], 0.0);
        let before = Arc::clone(control.current());
        let a = control.id("a").unwrap();
        control.command(
            a,
            ClockCommand::SetRate {
                rate: 1.5,
                seconds: 1.0,
            },
            1.0,
        );
        let after = control.current();
        let same = |id: u32| {
            Arc::ptr_eq(
                before.schedule(ClockId(id)).unwrap(),
                after.schedule(ClockId(id)).unwrap(),
            )
        };
        assert!(!same(2), "the commanded clock is rebuilt");
        // a/x holds its own rate: it follows a by itself
        assert!(same(1) && same(3) && same(4) && same(5));
    }

    #[test]
    fn test_the_show_side_allocates_nothing_with_a_thousand_clocks() {
        // 1000 nested graphs: a chain of 500 and 500 side by side, some slowed, one live
        // leaf, and one live clock halfway down the chain with 250 integrated below it
        let mut specs = vec![ClockSpec::show(1.0)];
        for i in 0..1000u32 {
            let parent = if i < 500 { i + 1 } else { 1 };
            let rate = if i % 7 == 0 { 0.5 } else { 1.0 };
            specs.push(spec(&format!("g{i}"), parent, rate));
        }
        let inputs = [input(1001), input(251)];
        let (mut control, mut show) = ClockControl::new(&Bell::immediate(), &specs, &inputs, 0.0);
        assert!(control.is_integrated(ClockId(501)));
        show.begin_tick(0.0);
        show.feed(ClockId(251), Some(0.5));
        control.command(ClockId(3), ClockCommand::Stop { seconds: 2.0 }, 0.5);
        control.command(ClockId(300), ClockCommand::Stop { seconds: 2.0 }, 0.5);
        let calls = rasl_graph::testing::alloc::allocations(|| {
            for i in 0..100 {
                show.begin_tick(f64::from(i) * 0.05);
            }
        });
        assert_eq!(calls, 0, "begin_tick");
        // An update that adds a clock, adds one under an integrated clock, removes the
        // first live input and keeps the integrated subtrees
        let mut next = specs.clone();
        next.push(spec("new", 1, 0.5));
        next.push(spec("g499/new", 501, 0.5));
        let inputs = [input(251)];
        let ready = control.reconfigure(&next, &inputs, 1.0, 5.0);
        let mut swap = control.install(ready, &inputs, &Bell::immediate());
        let calls = rasl_graph::testing::alloc::allocations(|| {
            show.swap(&mut swap);
            show.begin_tick(5.05);
        });
        assert_eq!(calls, 0, "swap");
        assert_eq!(show.entry(ClockId(1002)).time.rate, 0.5);
        assert!(control.is_integrated(ClockId(1001)) && control.is_integrated(ClockId(1003)));
        // The chain is stopped from g1 down: the new graph starts at its parent's time
        let (under, parent) = (
            show.entry(ClockId(1003)).time,
            show.entry(ClockId(501)).time,
        );
        assert_eq!((under.s, under.rate), (parent.s, 0.0));
    }

    #[test]
    fn test_a_live_clock_integrates_its_input_holds_bad_values_and_falls_back_when_absent() {
        let (_, mut show) = ClockControl::new(
            &Bell::immediate(),
            &with_show(&[spec("live", 1, 0.5)]),
            &[input(2)],
            0.0,
        );
        // The first tick takes the schedule's time; with no input, the config's rate
        assert_eq!(tick(&mut show, 1.0, 2), time(0.5, 0.5));
        assert_eq!(tick(&mut show, 2.0, 2), time(1.0, 0.5));
        show.feed(ClockId(2), Some(2.0));
        assert_eq!(tick(&mut show, 3.0, 2), time(2.25, 2.0));
        show.feed(ClockId(2), Some(f64::NAN));
        assert_eq!(tick(&mut show, 4.0, 2), time(4.25, 2.0));
        show.feed(ClockId(2), Some(-3.0));
        assert_eq!(tick(&mut show, 5.0, 2), time(5.25, 0.0));
        // Absent: its own rate curve's held 0.5, from the last tick by the trapezoid of 0
        // and 0.5, then 0.5 of the parent's advance
        show.feed(ClockId(2), None);
        assert_eq!(tick(&mut show, 6.0, 2), time(5.5, 0.5));
        assert_eq!(tick(&mut show, 7.0, 2), time(6.0, 0.5));
    }

    #[test]
    fn test_a_live_clock_eases_back_over_the_release_when_its_input_goes_absent() {
        let specs = with_show(&[spec("live", 1, 0.5)]);
        let (_, mut show) = ClockControl::new(&Bell::immediate(), &specs, &[input(2)], 2.0);
        assert_eq!(tick(&mut show, 1.0, 2), time(0.5, 0.5));
        show.feed(ClockId(2), Some(2.0));
        assert_eq!(tick(&mut show, 2.0, 2), time(1.75, 2.0));
        // Absent from t = 2: halfway through the 2 s release the quintic is at 0.5, so the
        // own rate is halfway from 2 to the curve's 0.5; time adds the trapezoid
        show.feed(ClockId(2), None);
        assert_eq!(tick(&mut show, 3.0, 2), time(1.75 + 1.625, 1.25));
        // The release is over at t = 4: the curve's rate from there
        assert_eq!(tick(&mut show, 4.0, 2), time(3.375 + 0.875, 0.5));
        assert_eq!(tick(&mut show, 5.0, 2), time(4.25 + 0.5, 0.5));
        // Absent again with nothing read since: no new release
        show.feed(ClockId(2), None);
        assert_eq!(tick(&mut show, 6.0, 2), time(5.25, 0.5));
    }

    #[test]
    fn test_an_input_that_comes_back_during_the_release_takes_over_at_once() {
        let specs = with_show(&[spec("live", 1, 0.5)]);
        let (_, mut show) = ClockControl::new(&Bell::immediate(), &specs, &[input(2)], 4.0);
        tick(&mut show, 1.0, 2);
        show.feed(ClockId(2), Some(2.0));
        assert_eq!(tick(&mut show, 2.0, 2), time(1.75, 2.0));
        show.feed(ClockId(2), None);
        tick(&mut show, 3.0, 2);
        show.feed(ClockId(2), Some(3.0));
        let back = tick(&mut show, 4.0, 2);
        assert_eq!(back.rate, 3.0);
        // and a later absence starts a release of its own, from 3
        show.feed(ClockId(2), None);
        let released = tick(&mut show, 6.0, 2);
        assert_eq!(released.rate, 3.0 + (0.5 - 3.0) * quintic(0.5));
    }

    #[test]
    fn test_a_clock_whose_input_an_update_removes_eases_back_over_its_transition() {
        let specs = with_show(&[spec("live", 1, 0.5)]);
        let (mut control, mut show) =
            ClockControl::new(&Bell::immediate(), &specs, &[input(2)], 0.0);
        tick(&mut show, 1.0, 2);
        show.feed(ClockId(2), Some(2.0));
        assert_eq!(tick(&mut show, 2.0, 2).rate, 2.0);
        reload(&mut control, &mut show, &specs, &[], 2.0, 2.0);
        assert_eq!(tick(&mut show, 3.0, 2).rate, 1.25);
        assert_eq!(tick(&mut show, 4.0, 2).rate, 0.5);
        // Rolled back to a plan with the input: it follows its input again when fed
        reload(&mut control, &mut show, &specs, &[input(2)], 2.0, 4.0);
        show.feed(ClockId(2), Some(3.0));
        assert_eq!(tick(&mut show, 5.0, 2).rate, 3.0);
    }

    #[test]
    fn test_a_release_goes_on_across_a_later_update() {
        let specs = with_show(&[spec("live", 1, 0.5)]);
        let (mut control, mut show) =
            ClockControl::new(&Bell::immediate(), &specs, &[input(2)], 0.0);
        tick(&mut show, 1.0, 2);
        show.feed(ClockId(2), Some(2.0));
        tick(&mut show, 2.0, 2);
        // The input removed with a 4 s release, then a graph added before it ends
        reload(&mut control, &mut show, &specs, &[], 4.0, 2.0);
        tick(&mut show, 3.0, 2);
        let more = with_show(&[spec("live", 1, 0.5), spec("b", 1, 1.0)]);
        reload(&mut control, &mut show, &more, &[], 4.0, 3.0);
        // Halfway through the release: halfway from 2 to 0.5
        assert_eq!(tick(&mut show, 4.0, 2).rate, 1.25);
        assert_eq!(tick(&mut show, 6.0, 2).rate, 0.5);
    }

    #[test]
    fn test_a_new_transition_leaves_a_release_under_way_as_it_started() {
        let specs = with_show(&[spec("live", 1, 0.5)]);
        let (mut control, mut show) =
            ClockControl::new(&Bell::immediate(), &specs, &[input(2)], 4.0);
        tick(&mut show, 1.0, 2);
        show.feed(ClockId(2), Some(2.0));
        tick(&mut show, 2.0, 2);
        show.feed(ClockId(2), None);
        tick(&mut show, 3.0, 2);
        // A reload shortens the transition to 1 s: the release keeps its 4 s
        reload(&mut control, &mut show, &specs, &[input(2)], 1.0, 3.0);
        assert_eq!(tick(&mut show, 4.0, 2).rate, 1.25);
        // and the next release takes the new length
        show.feed(ClockId(2), Some(2.0));
        tick(&mut show, 7.0, 2);
        show.feed(ClockId(2), None);
        assert_eq!(tick(&mut show, 7.5, 2).rate, 1.25);
    }

    #[test]
    fn test_with_no_release_an_absent_input_steps_to_the_curve() {
        let specs = with_show(&[spec("live", 1, 0.5)]);
        let (_, mut show) = ClockControl::new(&Bell::immediate(), &specs, &[input(2)], 0.0);
        tick(&mut show, 1.0, 2);
        show.feed(ClockId(2), Some(2.0));
        tick(&mut show, 2.0, 2);
        show.feed(ClockId(2), None);
        assert_eq!(tick(&mut show, 3.0, 2).rate, 0.5);
    }

    #[test]
    fn test_an_update_installs_its_transition_as_the_release() {
        let specs = with_show(&[spec("live", 1, 0.5)]);
        let (mut control, mut show) =
            ClockControl::new(&Bell::immediate(), &specs, &[input(2)], 0.0);
        tick(&mut show, 1.0, 2);
        reload(&mut control, &mut show, &specs, &[input(2)], 2.0, 1.0);
        assert_eq!(control.release(), 2.0);
        show.feed(ClockId(2), Some(2.0));
        tick(&mut show, 2.0, 2);
        show.feed(ClockId(2), None);
        assert_eq!(tick(&mut show, 3.0, 2).rate, 1.25);
    }

    /// Apply a plan update's clocks at wall time `now` (lead 0), as the runtime does: worked
    /// out and installed on the control side, swapped in by the show, then committed.
    fn reload(
        control: &mut ClockControl,
        show: &mut ShowClocks,
        specs: &[ClockSpec],
        inputs: &[ClockInput],
        transition: f64,
        now: f64,
    ) {
        let next = control.reconfigure(specs, inputs, transition, now);
        let mut swap = control.install(next, inputs, &Bell::immediate());
        show.swap(&mut swap);
        control.commit(now, Generation(1));
    }

    #[test]
    fn test_a_kept_live_clock_keeps_integrating_across_an_update() {
        let specs = with_show(&[spec("live", 1, 1.0)]);
        let (mut control, mut show) =
            ClockControl::new(&Bell::immediate(), &specs, &[input(2)], 0.0);
        assert_eq!(tick(&mut show, 1.0, 2), time(1.0, 1.0));
        show.feed(ClockId(2), Some(2.0));
        assert_eq!(tick(&mut show, 2.0, 2), time(2.5, 2.0));
        // An unrelated clock is added before it: `live` keeps its integrated time and input
        let next = with_show(&[spec("other", 1, 1.0), spec("live", 1, 1.0)]);
        reload(&mut control, &mut show, &next, &[input(3)], 0.0, 2.0);
        assert_eq!(tick(&mut show, 3.0, 3), time(4.5, 2.0));
    }

    #[test]
    fn test_a_clock_whose_live_input_is_removed_keeps_its_integrated_time() {
        let specs = with_show(&[spec("live", 1, 1.0)]);
        let (mut control, mut show) =
            ClockControl::new(&Bell::immediate(), &specs, &[input(2)], 0.0);
        tick(&mut show, 1.0, 2);
        show.feed(ClockId(2), Some(3.0));
        assert_eq!(tick(&mut show, 2.0, 2), time(3.0, 3.0));
        assert_eq!(tick(&mut show, 3.0, 2), time(6.0, 3.0));
        // The `connect` goes: the clock carries on from 6 at its schedule's rate, not from
        // its schedule's time (3)
        reload(&mut control, &mut show, &specs, &[], 0.0, 3.0);
        assert!(control.is_integrated(ClockId(2)));
        assert_eq!(control.current().at(ClockId(2), 3.0), None, "integrated");
        // The step from 3 to 1 takes the trapezoid over its first tick, as the C++ TWarp did
        assert_eq!(tick(&mut show, 4.0, 2), time(8.0, 1.0));
        assert_eq!(tick(&mut show, 5.0, 2), time(9.0, 1.0));
        // A graph the update puts inside it starts at its integrated time, and it keeps
        // integrating (rule 3)
        let holding = with_show(&[spec("live", 1, 1.0), spec("live/inner", 2, 0.5)]);
        reload(&mut control, &mut show, &holding, &[], 0.0, 5.0);
        assert!(control.is_integrated(ClockId(2)) && control.is_integrated(ClockId(3)));
        assert_eq!(tick(&mut show, 6.0, 2), time(10.0, 1.0));
        assert_eq!(show.entry(ClockId(3)).time, time(9.5, 0.5));
        assert_eq!(control.current().at(ClockId(3), 6.0), None, "forward-only");
    }

    /// Show time moved from `before` to `after` over `dt` wall seconds as a clock running
    /// between their rates does: no jump, no stall.
    fn assert_continuous(before: ClockTime, after: ClockTime, dt: f64, what: &str) {
        let step = after.s - before.s;
        let (low, high) = (
            before.rate.min(after.rate) * dt,
            before.rate.max(after.rate) * dt,
        );
        assert!(
            step >= low * (1.0 - 1e-9) - 1e-12 && step <= high * (1.0 + 1e-9) + 1e-12,
            "{what}: moved {step} from {before:?} to {after:?}, rates allow {low}..{high}"
        );
    }

    #[test]
    fn test_commands_and_rate_edits_under_a_live_clock_keep_time_continuous() {
        // live follows an input; inner (and deep inside it) are integrated under it
        let specs = with_show(&[
            spec("live", 1, 1.0),
            spec("live/inner", 2, 1.0),
            spec("live/inner/deep", 3, 0.5),
        ]);
        let inputs = [input(2)];
        let (mut control, mut show) = ClockControl::new(&Bell::immediate(), &specs, &inputs, 0.0);
        let (inner, deep) = (ClockId(3), ClockId(4));
        assert!(control.is_integrated(inner) && control.is_integrated(deep));
        let dt = 0.1;
        let mut last = (tick(&mut show, 0.0, 3), show.entry(deep).time);
        show.feed(ClockId(2), Some(2.0));
        for n in 1..=80u32 {
            let now = f64::from(n) * dt;
            match n {
                10 => control.command(
                    inner,
                    ClockCommand::SetRate {
                        rate: 0.25,
                        seconds: 0.0,
                    },
                    now,
                ),
                20 => control.command(inner, ClockCommand::Stop { seconds: 0.5 }, now),
                30 => control.command(inner, ClockCommand::Start { seconds: 0.0 }, now),
                35 => control.command(deep, ClockCommand::Stop { seconds: 0.0 }, now),
                38 => control.command(deep, ClockCommand::Start { seconds: 0.3 }, now),
                40 => {
                    // A reload's rate edit on inner, eased over the transition
                    let mut edited = specs.clone();
                    edited[2].rate = 3.0;
                    reload(&mut control, &mut show, &edited, &inputs, 0.5, now);
                }
                50 => {
                    // A step edit with no transition
                    let mut edited = specs.clone();
                    edited[2].rate = 0.75;
                    reload(&mut control, &mut show, &edited, &inputs, 0.0, now);
                }
                60 => show.feed(ClockId(2), Some(0.5)),
                _ => {}
            }
            let now_inner = tick(&mut show, now, 3);
            let now_deep = show.entry(deep).time;
            assert_continuous(last.0, now_inner, dt, &format!("inner, tick {n}"));
            assert_continuous(last.1, now_deep, dt, &format!("deep, tick {n}"));
            assert_eq!(control.current().at(inner, now), None, "forward-only");
            last = (now_inner, now_deep);
        }
        // The commands and edits took: inner ends at 0.75 of its live parent's 0.5
        assert_eq!(last.0.rate, 0.75 * 0.5);
    }

    #[test]
    fn test_a_command_on_a_clock_whose_input_went_keeps_it_integrating_continuously() {
        let specs = with_show(&[spec("live", 1, 1.0), spec("live/inner", 2, 1.0)]);
        let (mut control, mut show) =
            ClockControl::new(&Bell::immediate(), &specs, &[input(2)], 0.0);
        tick(&mut show, 0.0, 2);
        show.feed(ClockId(2), Some(3.0));
        let mut last = tick(&mut show, 1.0, 2);
        reload(&mut control, &mut show, &specs, &[], 0.0, 1.0);
        for n in 2..=12u32 {
            let now = f64::from(n);
            if n == 4 {
                control.command(
                    ClockId(2),
                    ClockCommand::SetRate {
                        rate: 0.5,
                        seconds: 0.0,
                    },
                    now,
                );
            }
            let time = tick(&mut show, now, 2);
            assert_continuous(last, time, 1.0, &format!("tick {n}"));
            last = time;
        }
        assert!(control.is_integrated(ClockId(2)) && control.is_integrated(ClockId(3)));
        assert_eq!(last.rate, 0.5);
    }

    #[test]
    fn test_a_scheduled_clock_that_starts_following_a_live_input_starts_from_its_time() {
        let specs = with_show(&[spec("a", 1, 0.5)]);
        let (mut control, mut show) = ClockControl::new(&Bell::immediate(), &specs, &[], 0.0);
        assert_eq!(tick(&mut show, 4.0, 2), time(2.0, 0.5));
        reload(&mut control, &mut show, &specs, &[input(2)], 0.0, 4.0);
        assert_eq!(tick(&mut show, 5.0, 2), time(2.5, 0.5));
        show.feed(ClockId(2), Some(1.0));
        assert_eq!(tick(&mut show, 6.0, 2), time(3.25, 1.0));
    }

    #[test]
    fn test_a_new_clock_inherits_or_starts_at_its_parents_time() {
        let (mut control, mut show) = ClockControl::new(
            &Bell::immediate(),
            &with_show(&[spec("a", 1, 2.0)]),
            &[],
            0.0,
        );
        tick(&mut show, 3.0, 2);
        let next = with_show(&[
            spec("a", 1, 2.0),
            spec("a/same", 2, 1.0),
            spec("a/half", 2, 0.5),
        ]);
        reload(&mut control, &mut show, &next, &[], 0.0, 3.0);
        let set = control.current();
        assert!(set.schedule(ClockId(3)).unwrap().inherits());
        assert_eq!(tick(&mut show, 4.0, 3), time(8.0, 2.0));
        // Half of a's time since it was added (6 at 3 s)
        assert_eq!(show.entry(ClockId(4)).time, time(6.0 + 0.5 * 2.0, 1.0));
    }

    #[test]
    fn test_a_config_rate_edit_after_a_stop_runs_the_clock_again() {
        // Decision 9 to the letter: the edit ends the stop's hold, easing from 0
        let (mut control, mut show) = ClockControl::new(
            &Bell::immediate(),
            &with_show(&[spec("a", 1, 1.0)]),
            &[],
            0.0,
        );
        let a = ClockId(2);
        control.command(a, ClockCommand::Stop { seconds: 0.0 }, 1.0);
        assert_eq!(tick(&mut show, 5.0, 2), time(1.0, 0.0));
        reload(
            &mut control,
            &mut show,
            &with_show(&[spec("a", 1, 2.0)]),
            &[],
            0.0,
            5.0,
        );
        assert_eq!(tick(&mut show, 6.0, 2), time(3.0, 2.0));
        // An update that leaves the rate alone keeps a stop
        control.command(a, ClockCommand::Stop { seconds: 0.0 }, 6.0);
        let specs = with_show(&[spec("a", 1, 2.0), spec("b", 1, 1.0)]);
        reload(&mut control, &mut show, &specs, &[], 0.0, 7.0);
        assert_eq!(tick(&mut show, 8.0, 2), time(3.0, 0.0));
    }

    #[test]
    fn test_a_rate_edit_on_a_parent_rebuilds_a_kept_child_easing_under_it() {
        let specs = with_show(&[spec("a", 1, 1.0), spec("a/b", 2, 1.0)]);
        let (mut control, mut show) = ClockControl::new(&Bell::immediate(), &specs, &[], 0.0);
        let b = ClockId(3);
        control.command(
            b,
            ClockCommand::SetRate {
                rate: 0.5,
                seconds: 4.0,
            },
            1.0,
        );
        tick(&mut show, 2.0, 3);
        let at_edit = control.current().at(b, 2.0).unwrap();
        // a goes to 0 by a config edit at 2 s, mid-ease of b: b holds from there
        let edited = with_show(&[spec("a", 1, 0.0), spec("a/b", 2, 1.0)]);
        reload(&mut control, &mut show, &edited, &[], 0.0, 2.0);
        for t in [3.0, 6.0] {
            assert_eq!(tick(&mut show, t, 3), time(at_edit.s, 0.0), "{t}");
        }
    }

    #[test]
    fn test_at_the_end_of_a_run_the_clocks_are_the_ones_the_show_stopped_on() {
        let specs = with_show(&[spec("b", 1, 1.0), spec("a", 1, 0.5)]);
        let one = with_show(&[spec("a", 1, 1.0)]);
        // The show never took the swap (it failed with the swap in its queue): back
        let (mut control, show) = ClockControl::new(&Bell::immediate(), &one, &[], 0.0);
        let next = control.reconfigure(&specs, &[], 0.0, 1.0);
        let _lost = control.install(next, &[], &Bell::immediate());
        control.end_run(show.clock_epoch(), 1.0, Generation::START);
        assert_eq!(control.id("b"), None);
        // It took it: kept
        let (mut control, mut show) = ClockControl::new(&Bell::immediate(), &one, &[], 0.0);
        let next = control.reconfigure(&specs, &[], 0.0, 1.0);
        let mut swap = control.install(next, &[], &Bell::immediate());
        show.swap(&mut swap);
        control.end_run(show.clock_epoch(), 1.0, Generation::START);
        assert_eq!(control.id("b"), Some(ClockId(2)));
        assert_eq!(control.current().clock_epoch, show.clock_epoch());
    }

    #[test]
    fn test_clocks_installed_but_never_swapped_in_are_rolled_back() {
        let (mut control, mut show) = ClockControl::new(
            &Bell::immediate(),
            &with_show(&[spec("a", 1, 1.0)]),
            &[],
            0.0,
        );
        tick(&mut show, 1.0, 2);
        let specs = with_show(&[spec("b", 1, 1.0), spec("a", 1, 0.5)]);
        let next = control.reconfigure(&specs, &[], 0.0, 1.0);
        let swap = control.install(next, &[], &Bell::immediate());
        // Meanwhile the show runs the old clocks, which is what the runtime reports
        assert_eq!(control.shown().clock_epoch, 0);
        assert_eq!(control.id("b"), Some(ClockId(2)));
        drop(swap);
        control.rollback();
        assert_eq!(control.id("b"), None);
        assert_eq!(control.current().clock_epoch, 0);
        // Commands reach the clocks the show runs
        control.command(ClockId(2), ClockCommand::Stop { seconds: 0.0 }, 2.0);
        assert_eq!(tick(&mut show, 3.0, 2), time(2.0, 0.0));
    }

    #[test]
    fn test_a_reload_rate_edit_swapped_in_late_keeps_time_continuous() {
        // A reload pauses `a` from 0.5 (lead 0.02); the show takes the swap only at 0.8,
        // and the control side sees it then
        let (mut control, mut show) = ClockControl::new(
            &Bell::immediate(),
            &with_show(&[spec("a", 1, 1.0)]),
            &[],
            0.0,
        );
        control.lead = 0.02;
        let mut last = tick(&mut show, 0.5, 2);
        let next = control.reconfigure(&with_show(&[spec("a", 1, 0.0)]), &[], 0.0, 0.52);
        let mut swap = control.install(next, &[], &Bell::immediate());
        for t in [0.6, 0.7, 0.8, 0.9, 1.0] {
            if t == 0.9 {
                show.swap(&mut swap);
                control.commit(0.8, Generation(1));
            }
            let now = tick(&mut show, t, 2);
            assert_continuous(last, now, 0.1, &format!("{t}"));
            last = now;
        }
        // The edit took, from the commit (0.8) plus the lead
        assert_eq!(last, time(0.8 + 0.02, 0.0));
    }

    #[test]
    fn test_a_command_while_an_update_waits_for_the_swap_is_held_until_the_show_takes_it() {
        let (mut control, mut show) = ClockControl::new(
            &Bell::immediate(),
            &with_show(&[spec("a", 1, 1.0)]),
            &[],
            0.0,
        );
        control.lead = 0.02;
        let mut last = tick(&mut show, 0.5, 2);
        // An update adds a clock before `a`; a Stop for `a` comes before the show takes it
        let next = with_show(&[spec("b", 1, 1.0), spec("a", 1, 1.0)]);
        let ready = control.reconfigure(&next, &[], 0.0, 0.52);
        let mut swap = control.install(ready, &[], &Bell::immediate());
        let a = control.id("a").unwrap();
        control.command(a, ClockCommand::Stop { seconds: 0.0 }, 0.6);
        let mut clock = 2;
        for t in [0.6, 0.7, 0.8, 0.9, 1.0] {
            if t == 0.9 {
                show.swap(&mut swap);
                control.commit(0.8, Generation(1));
                clock = 3;
            }
            let now = tick(&mut show, t, clock);
            assert_continuous(last, now, 0.1, &format!("{t}"));
            last = now;
        }
        assert_eq!(last, time(0.8 + 0.02, 0.0));
    }

    #[test]
    fn test_commands_held_for_an_update_the_show_never_takes_are_dropped() {
        let (mut control, _show) = ClockControl::new(
            &Bell::immediate(),
            &with_show(&[spec("a", 1, 1.0)]),
            &[],
            0.0,
        );
        let next = control.reconfigure(&with_show(&[spec("a", 1, 0.5)]), &[], 0.0, 1.0);
        let _lost = control.install(next, &[], &Bell::immediate());
        control.command(ClockId(2), ClockCommand::Stop { seconds: 0.0 }, 1.5);
        let (subscriber, mut drain) =
            crate::events::event_rings(tracing::level_filters::LevelFilter::TRACE);
        tracing::subscriber::with_default(subscriber, || control.rollback());
        let logged = drain.texts();
        assert!(
            logged
                .iter()
                .any(|text| text.starts_with("clock_command_dropped")
                    && text.contains("\"a\"")
                    && text.contains("Stop")),
            "{logged:?}"
        );
        // The clocks are the ones before the update, untouched by the command
        assert_eq!(control.current().at(ClockId(2), 3.0), Some(time(3.0, 1.0)));
    }

    #[test]
    fn test_an_inheriting_clock_that_becomes_integrated_at_a_reload_goes_on_from_its_time() {
        // `a` and `a/b` inherit; the show's clock is slowed so their time is not the wall's
        let specs = with_show(&[spec("a", 1, 1.0), spec("a/b", 2, 1.0)]);
        let (mut control, mut show) = ClockControl::new(&Bell::immediate(), &specs, &[], 0.0);
        control.command(
            ClockId::SHOW,
            ClockCommand::SetRate {
                rate: 0.5,
                seconds: 0.0,
            },
            1.0,
        );
        let dt = 0.25;
        let mut last = (tick(&mut show, 2.0, 2), show.entry(ClockId(3)).time);
        assert_eq!(last.0, time(1.5, 0.5));
        // `a` follows a live input from 2 s: it and `a/b` are integrated from their times
        reload(&mut control, &mut show, &specs, &[input(2)], 0.0, 2.0);
        assert!(control.is_integrated(ClockId(2)) && control.is_integrated(ClockId(3)));
        for n in 1..=8u32 {
            if n == 4 {
                show.feed(ClockId(2), Some(2.0));
            }
            let t = 2.0 + f64::from(n) * dt;
            let now = (tick(&mut show, t, 2), show.entry(ClockId(3)).time);
            assert_continuous(last.0, now.0, dt, &format!("a, tick {n}"));
            assert_continuous(last.1, now.1, dt, &format!("a/b, tick {n}"));
            last = now;
        }
        // 0.5 s of show time per wall second at own rate 1 for 1 s, the trapezoid to 2 over
        // the next tick, then 2 for the rest
        let a = 1.5 + 0.5 * 0.75 + 0.5 * (1.0 + 2.0) * 0.125 + 2.0 * 0.5;
        assert!((last.0.s - a).abs() < 1e-12, "{last:?}");
        assert!(
            (last.1.s - a).abs() < 1e-12,
            "a/b inherits its live parent's time"
        );
    }

    #[test]
    fn test_a_clock_whose_live_input_went_is_not_seekable_until_it_is_removed() {
        let specs = with_show(&[spec("live", 1, 1.0), spec("live/inner", 2, 1.0)]);
        let (mut control, mut show) =
            ClockControl::new(&Bell::immediate(), &specs, &[input(2)], 0.0);
        tick(&mut show, 1.0, 2);
        let seekable = |control: &ClockControl, id: u32| {
            let set = control.current();
            let id = ClockId(id);
            assert_eq!(set.is_seekable(id), set.at(id, 1.0).is_some(), "one answer");
            assert_eq!(set.is_seekable(id), !control.is_integrated(id), "one rule");
            set.is_seekable(id)
        };
        assert!(seekable(&control, 1) && !seekable(&control, 2) && !seekable(&control, 3));
        // The input goes: the plan alone would call the clocks seekable; the running show
        // keeps them forward-only, and says so
        reload(&mut control, &mut show, &specs, &[], 0.0, 1.0);
        assert_eq!(
            rasl_graph::integrated_clocks(&specs, &[], |_| false),
            [false; 4]
        );
        assert!(!seekable(&control, 2) && !seekable(&control, 3));
        // The graph removed and written again: a new clock, seekable
        reload(&mut control, &mut show, &with_show(&[]), &[], 0.0, 2.0);
        reload(&mut control, &mut show, &specs, &[], 0.0, 3.0);
        assert!(seekable(&control, 2) && seekable(&control, 3));
    }

    #[test]
    fn test_a_command_on_a_live_clock_takes_effect_when_its_input_goes_absent() {
        let (mut control, mut show) = ClockControl::new(
            &Bell::immediate(),
            &with_show(&[spec("live", 1, 1.0)]),
            &[input(2)],
            0.0,
        );
        tick(&mut show, 1.0, 2);
        show.feed(ClockId(2), Some(2.0));
        assert_eq!(tick(&mut show, 2.0, 2), time(2.5, 2.0));
        // Commanded while the input drives it: the input still rules
        let rate = ClockCommand::SetRate {
            rate: 0.25,
            seconds: 0.0,
        };
        control.command(ClockId(2), rate, 2.0);
        assert_eq!(tick(&mut show, 3.0, 2), time(4.5, 2.0));
        // The input goes absent: the commanded rate, from the trapezoid of 2 and 0.25 over
        // the first tick
        show.feed(ClockId(2), None);
        assert_eq!(tick(&mut show, 4.0, 2), time(4.5 + 1.125, 0.25));
        assert_eq!(tick(&mut show, 5.0, 2), time(4.5 + 1.125 + 0.25, 0.25));
    }
}

/// The clock watch on the show thread: what wakes the control side to bump it.
#[cfg(test)]
mod watch_on_the_show_thread {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use rasl_graph::{Edge, Node};

    use super::ClockCommand;
    use crate::alloc_check::Step;
    use crate::plan::RunPlan;
    use crate::runtime::{Runtime, RuntimeOptions};
    use crate::show::{Show, ShowMode, ShowThreadOptions};

    /// R2, "It's all event driven": while a clock eases, each table the show publishes wakes
    /// the control side, which bumps the watch; its backstop wait, set far longer than the
    /// ease here, never has to. The first table after the ease's end bumps it once more, then
    /// nothing does: at most one bump a table.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_ease_bumps_the_watch_with_each_table_never_by_the_backstop() {
        let plan = RunPlan::new(["a", "sink"]).connect(Edge::new("a", "out", "sink", "in"));
        let (plan, _) = plan.with_clock("a", None, 1.0);
        let nodes: Vec<(String, Box<dyn Node>)> = vec![
            ("a".into(), Box::new(Step::new("a", None))),
            ("sink".into(), Box::new(Step::new("sink", Some(100.0)))),
        ];
        let options = RuntimeOptions {
            show: ShowMode::Thread(ShowThreadOptions::default()),
            ..RuntimeOptions::default()
        };
        let (mut rt, _updater) = Runtime::new(plan, nodes, options).unwrap();
        rt.shared.control_poll_ms.store(10_000, Ordering::SeqCst);
        let (handle, shared) = (rt.handle(), std::sync::Arc::clone(&rt.shared));
        let ease = 1.0;
        let driver = tokio::spawn(async move {
            let mut changes = handle.clock_changes();
            // The run starts and its first tables go out
            tokio::time::sleep(Duration::from_millis(300)).await;
            changes.borrow_and_update();
            let command = ClockCommand::SetRate {
                rate: 3.0,
                seconds: ease,
            };
            handle.clock("a", command).unwrap();
            let start = Instant::now();
            let until = tokio::time::Instant::from_std(start + Duration::from_millis(2000));
            let mut bumps = Vec::new();
            while let Ok(Ok(())) = tokio::time::timeout_at(until, changes.changed()).await {
                bumps.push(start.elapsed().as_secs_f64());
            }
            let rate = handle
                .clocks()
                .clocks
                .iter()
                .find(|c| &*c.name == "a")
                .map(|c| c.rate);
            // The show thread's end is no event the control side waits on: the default backstop
            // for the stop
            shared.control_poll_ms.store(0, Ordering::SeqCst);
            handle.stop();
            (bumps, rate)
        });
        rt.run().await.unwrap();
        let (bumps, rate) = driver.await.unwrap();
        let during = bumps.iter().filter(|&&at| at < ease).count();
        assert!(during >= 5, "a bump with each table of the ease: {bumps:?}");
        assert!(
            bumps.iter().any(|&at| (ease..ease + 0.5).contains(&at)),
            "the first table after the end bumps: {bumps:?}"
        );
        assert!(
            bumps.iter().all(|&at| at < ease + 0.5),
            "then nothing: {bumps:?}"
        );
        // The command's, one a table of the ease, and the end's (give or take a table)
        let most = (ease / Show::STATS_INTERVAL) as usize + 4;
        assert!(
            bumps.len() <= most,
            "{} bumps, {most} at most: {bumps:?}",
            bumps.len()
        );
        assert_eq!(rate, Some(3.0));
        crate::testing::assert_released(&rt).await;
    }
}
