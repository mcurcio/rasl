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
//!   with pieces evaluates them from its parent's entry, and one that follows a live rate
//!   input integrates it. Each entry says whether its chain inherits to the root; the
//!   executor reads a node's entry by the clock it was given at install.
//! - **Plan updates** ([`ClockControl::reconfigure`], [`ShowClocks::swap`]): an update may
//!   change the clocks (time model decision 2). Clocks are matched by path. A new clock at
//!   rate 1 with no live input inherits from the moment it is added; another new clock
//!   starts at its parent's time; a kept clock keeps its time; a config rate edit eases over
//!   the update's transition and ends any command's hold on that clock (decision 9), while
//!   a clock whose config rate is unchanged keeps the rate a command gave it. A kept node
//!   never changes clock and a kept clock never changes parent: the runtime refuses such an
//!   update ([`crate::UpdateRefused::ClockMoved`], [`crate::UpdateRefused::ClockReparented`]).
//!   The control side builds the new schedules and the show's table, publishes the
//!   schedules under a new generation (which the show ignores until the swap), and hands the
//!   table to the show in the swap; the old one comes back to be freed. The control side
//!   keeps the clocks it replaced until the show has taken the new ones
//!   ([`ClockControl::commit`]), and goes back to them if it never does
//!   ([`ClockControl::rollback`]).
//! - **Live clocks across an update:** a kept clock whose time was integrated on the show
//!   (it followed a live rate input) keeps that time: its integrated state carries over,
//!   anchored on its parent's time at the last tick. One whose input the update removes
//!   keeps integrating, at its schedule's rate as with an absent input, until a later
//!   update removes the clock; unless the update puts clocks inside it, when it goes back
//!   to its schedule's time (logged as `clock_live_time_dropped`).
//!
//! A command takes effect from a wall time a little ahead of now ([`ClockControl::lead`]),
//! so the show normally holds the new schedule before it starts and show time stays
//! continuous; a show that takes it late (past the lead) jumps by the rate difference over
//! the lateness. Inline (one task) the lead is 0.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use rasl_graph::mailbox::{mailbox, Bell, Mailbox, MailboxReader};
use rasl_graph::{ClockId, ClockInput};
use rasl_signal::timewarp::{
    ClockPiece, ClockSchedule, ClockTime, Ease, GaussRules, ParentClock, RateCurve,
};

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
    /// A clock that follows a live input holds other clocks (its time is integrated per
    /// tick, so a clock inside it could not be closed-form).
    #[error("clock '{0}' follows a live rate input, so it cannot hold other clocks")]
    LiveParent(String),
    /// A command named a clock the plan does not declare.
    #[error("no clock named '{0}'")]
    NoSuchClock(String),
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
/// names a nested graph's clock (not the root's, not the show's), at most one per clock, and
/// a clock with one holds no other clock. Linear.
///
/// # Errors
/// [`ClockError::InputClock`] or [`ClockError::LiveParent`].
pub fn check_clock_inputs(clocks: &[ClockSpec], inputs: &[ClockInput]) -> Result<(), ClockError> {
    let mut holds = vec![false; clocks.len() + 1];
    for spec in clocks {
        if let Some(slot) = holds.get_mut(spec.parent.index()) {
            *slot = true;
        }
    }
    let mut seen: HashSet<ClockId> = HashSet::with_capacity(inputs.len());
    for input in inputs {
        let id = input.clock;
        if id.is_root() || id == ClockId::SHOW || id.index() > clocks.len() || !seen.insert(id) {
            return Err(ClockError::InputClock(id.0));
        }
        if holds[id.index()] {
            return Err(ClockError::LiveParent(
                clocks[id.index() - 1].name.to_string(),
            ));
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
    /// Whether each clock's time is integrated on the show (no closed form).
    live: Vec<bool>,
    /// Which plan's clocks these are: a plan update that changes the clocks starts a new
    /// generation, which the show takes only at the swap.
    generation: u64,
}

impl ClockSet {
    /// `clock`'s time at wall time `w`, walking its chain from the root with
    /// [`ClockSchedule::at`] (the evaluator the show runs, so the same value bit for bit);
    /// `None` for an unknown clock or one whose time is integrated on the show.
    pub fn at(&self, clock: ClockId, w: f64) -> Option<ClockTime> {
        let i = clock.index();
        if i >= self.schedules.len() || self.live[i] {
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

    /// `clock`'s schedule, the root's (index 0) included.
    pub fn schedule(&self, clock: ClockId) -> Option<&Arc<ClockSchedule>> {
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
            // A live clock holds no clocks, so its closed form is only its fallback
            time = schedules[id].at(w, time).unwrap_or(time);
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
        let (mut c, mut until) = (1.0, f64::INFINITY);
        let mut id = self.parent;
        while id != 0 {
            if let Some((piece, next)) = self.schedules[id].piece_at(w) {
                until = until.min(next);
                match piece {
                    ClockPiece::Scaled { k, .. } => c *= k,
                    ClockPiece::Easing {
                        c: own, factors, ..
                    } => {
                        // Its form already holds every ease above it
                        eases.extend(factors.iter().copied());
                        return (c * own, until);
                    }
                }
            }
            id = self.parents[id].index();
        }
        (c, until)
    }
}

/// A schedule that starts at wall time `w0`, at its parent's time `parent_s` there, with
/// own rate `k`.
fn starting(w0: f64, parent_s: f64, k: f64) -> ClockSchedule {
    ClockSchedule::Pieces(Box::new([ClockPiece::Scaled {
        w0,
        s0: parent_s,
        parent_s0: parent_s,
        k,
    }]))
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

/// Each clock's children, by id, from each clock's parent.
fn children_of(parents: &[ClockId]) -> Vec<Vec<usize>> {
    let mut children = vec![Vec::new(); parents.len()];
    for (id, parent) in parents.iter().enumerate().skip(1) {
        children[parent.index()].push(id);
    }
    children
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
    live: Vec<bool>,
    /// Kept clocks whose integrated time is given up because the update puts clocks
    /// inside them.
    pub(crate) live_dropped: Vec<Arc<str>>,
    pub(crate) set: Arc<ClockSet>,
}

/// The control side's clocks as they were before an update installed new ones, kept until
/// the show takes them.
#[derive(Debug)]
struct Saved {
    specs: Vec<ClockSpec>,
    curves: Vec<RateCurve>,
    running: Vec<f64>,
    live: Vec<bool>,
    parents: Vec<ClockId>,
    generation: u64,
    set: Arc<ClockSet>,
}

/// One clock's entry in the show's table at a tick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TableEntry {
    /// Its time and rate against the wall clock.
    pub(crate) time: ClockTime,
    /// Whether every clock from it up to the root inherits: then its time is the wall
    /// clock's, copied, and a node on it sees `tick.t` and `tick.dt` themselves.
    pub(crate) root_chain: bool,
}

impl TableEntry {
    /// The root at wall time `w`.
    const fn root(w: f64) -> Self {
        Self {
            time: ClockTime::root(w),
            root_chain: true,
        }
    }
}

/// The show's tables for a plan update's clocks, made on the control side and swapped in
/// by the show ([`ShowClocks::swap`]); after the swap it holds the old tables, carried back
/// to the control side to be freed.
#[derive(Debug)]
pub(crate) struct ClockSwap {
    generation: u64,
    parents: Vec<ClockId>,
    live: Vec<Option<Live>>,
    carried: Vec<Option<usize>>,
    /// One entry per clock, the root included.
    table: Vec<TableEntry>,
    /// The plan's live rate inputs, for the executor.
    pub(crate) inputs: Vec<ClockInput>,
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
    /// Each clock's children, by id.
    children: Vec<Vec<usize>>,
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
    /// The generation of the clocks published.
    generation: u64,
    /// Per clock by id: whether its time is integrated on the show (a live rate input, or
    /// one it had before an update removed it).
    live: Vec<bool>,
    /// The Gauss rules built so far, by point count.
    rules: GaussRules,
    /// The clocks an installed update replaced, until the show takes the new ones.
    saved: Option<Saved>,
}

impl std::fmt::Debug for ClockControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClockControl")
            .field("clocks", &self.specs.len())
            .finish_non_exhaustive()
    }
}

impl ClockControl {
    /// The clocks of a plan starting at wall time 0, with its live rate inputs, and the
    /// show's end. `specs` and `inputs` must have passed [`check_clocks`] and
    /// [`check_clock_inputs`].
    pub(crate) fn new(specs: &[ClockSpec], inputs: &[ClockInput]) -> (Self, ShowClocks) {
        let mut live = vec![false; specs.len() + 1];
        for input in inputs {
            if let Some(slot) = live.get_mut(input.clock.index()) {
                *slot = true;
            }
        }
        let parents: Vec<ClockId> = std::iter::once(ClockId::ROOT)
            .chain(specs.iter().map(|s| s.parent))
            .collect();
        let curves: Vec<RateCurve> = std::iter::once(RateCurve::hold(0.0, 1.0))
            .chain(specs.iter().map(|s| RateCurve::hold(0.0, s.rate)))
            .collect();
        let mut times = Times::default();
        let mut schedules = vec![Arc::new(ClockSchedule::Inherits)];
        for (i, spec) in specs.iter().enumerate() {
            let id = i + 1;
            let schedule = if spec.rate == 1.0 && !live[id] {
                ClockSchedule::Inherits
            } else {
                let parent = times.of(&schedules, &parents, spec.parent.index(), 0.0);
                starting(0.0, parent.s, spec.rate)
            };
            schedules.push(Arc::new(schedule));
        }
        let set = Arc::new(ClockSet {
            schedules,
            parents: parents.clone(),
            live: live.clone(),
            generation: 0,
        });
        let (writer, reader) = mailbox(Arc::clone(&set), &Bell::immediate());
        let control = Self {
            index: index_of(specs),
            children: children_of(&parents),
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
            generation: 0,
            live: live.clone(),
            rules: GaussRules::default(),
            saved: None,
            parents: parents.clone(),
        };
        let show = ShowClocks {
            reader,
            generation: 0,
            current: set,
            table: vec![TableEntry::root(0.0); specs.len() + 1],
            t: 0.0,
            parents,
            live: live.iter().map(|&l| l.then_some(Live::FRESH)).collect(),
        };
        (control, show)
    }

    /// The id of the clock named `name` (`""` the show's).
    pub(crate) fn id(&self, name: &str) -> Option<ClockId> {
        self.index.get(name).copied()
    }

    /// The schedules now published.
    #[cfg_attr(not(test), allow(dead_code, reason = "only the tests read it today"))]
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
    #[cfg_attr(not(test), allow(dead_code, reason = "only the tests read it today"))]
    pub(crate) fn is_live(&self, clock: ClockId) -> bool {
        self.live.get(clock.index()).copied().unwrap_or(false)
    }

    /// The wall seconds ahead of now that a change takes effect.
    pub(crate) fn lead(&self) -> f64 {
        self.lead
    }

    /// Apply `command` to `clock` (any but the root) from wall time `now + lead` and
    /// publish the new schedules: the clock's, and those of the clocks below it whose own
    /// rate eases then (a held or inherited rate follows its parent by itself). `now` is
    /// the wall clock (`tick.t`) now. Linear in the clocks below it.
    pub(crate) fn command(&mut self, clock: ClockId, command: ClockCommand, now: f64) {
        let id = clock.index();
        if id == 0 || id >= self.curves.len() {
            return;
        }
        let at = now + self.lead;
        let (rate, seconds) = match command {
            ClockCommand::SetRate { rate, seconds } => (rate.max(0.0), seconds),
            ClockCommand::Start { seconds } => (self.running[id], seconds),
            ClockCommand::Stop { seconds } => (0.0, seconds),
        };
        let seconds = if seconds.is_finite() {
            seconds.max(0.0)
        } else {
            0.0
        };
        let rate = if rate.is_finite() { rate } else { return };
        if rate > 0.0 {
            self.running[id] = rate;
        }
        self.curves[id].ease_to(at, rate, seconds);
        self.curves[id].compact(now);
        let mut schedules = self.current.schedules.clone();
        let mut times = Times::default();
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
        // Below it, parents first
        let mut below: Vec<usize> = self.children[id].iter().rev().copied().collect();
        while let Some(d) = below.pop() {
            below.extend(self.children[d].iter().rev());
            if schedules[d].inherits() || !self.curves[d].eases_after(at) {
                continue;
            }
            self.curves[d].compact(now);
            schedules[d] = rebuild(
                &schedules,
                &self.parents,
                &mut times,
                &mut self.rules,
                d,
                &self.curves[d],
                at,
                now,
            );
        }
        let set = ClockSet {
            schedules,
            parents: self.parents.clone(),
            live: self.live.clone(),
            generation: self.generation,
        };
        self.publish(Arc::new(set));
    }

    /// The clocks `specs` (checked by [`check_clocks`]), with the live rate inputs `inputs`
    /// (checked by [`check_clock_inputs`]), would have from wall time `at` if a plan update
    /// brought them now, with a config rate edit eased over `transition` wall seconds: see
    /// the module docs. A kept clock keeps its parent (a plan update that moves one is
    /// refused before this). Publishes nothing; [`ClockControl::install`] applies it.
    /// Linear in the number of clocks.
    pub(crate) fn reconfigure(
        &mut self,
        specs: &[ClockSpec],
        inputs: &[ClockInput],
        transition: f64,
        at: f64,
        now: f64,
    ) -> Reconfigured {
        let transition = transition.max(0.0);
        let parents: Vec<ClockId> = std::iter::once(ClockId::ROOT)
            .chain(specs.iter().map(|s| s.parent))
            .collect();
        let mut followed = vec![false; specs.len() + 1];
        for input in inputs {
            if let Some(slot) = followed.get_mut(input.clock.index()) {
                *slot = true;
            }
        }
        let mut holds = vec![false; specs.len() + 1];
        for spec in specs {
            holds[spec.parent.index()] = true;
        }
        let mut curves = vec![RateCurve::hold(0.0, 1.0)];
        let mut running = vec![1.0];
        let mut carried = vec![Some(0)];
        let mut live = vec![false];
        let mut live_dropped = Vec::new();
        // Whether a clock's schedule, or one above it, changes from `at` on
        let mut changed = vec![false];
        let mut schedules = vec![Arc::new(ClockSchedule::Inherits)];
        let mut times = Times::default();
        for (i, spec) in specs.iter().enumerate() {
            let id = i + 1;
            let parent = spec.parent.index();
            let old = self.id(&spec.name).map(ClockId::index);
            let (curve, run) = match old {
                Some(j) => {
                    let mut curve = self.curves[j].clone();
                    let mut run = self.running[j];
                    let edited = spec.rate != self.specs[j - 1].rate;
                    if edited {
                        // A config rate edit ends a command's hold (decision 9)
                        if spec.rate > 0.0 {
                            run = spec.rate;
                        }
                        curve.ease_to(at, spec.rate, transition);
                    }
                    schedules.push(Arc::clone(&self.current.schedules[j]));
                    let follows =
                        changed[parent] && !schedules[id].inherits() && curve.eases_after(at);
                    if edited || follows {
                        curve.compact(now);
                        schedules[id] = rebuild(
                            &schedules,
                            &parents,
                            &mut times,
                            &mut self.rules,
                            id,
                            &curve,
                            at,
                            now,
                        );
                    }
                    changed.push(edited || follows || changed[parent]);
                    (curve, run)
                }
                None => {
                    let schedule = if spec.rate == 1.0 && !followed[id] {
                        // Inherits from the moment it is added
                        ClockSchedule::Inherits
                    } else {
                        let parent_s = times.of(&schedules, &parents, parent, at).s;
                        starting(at, parent_s, spec.rate)
                    };
                    schedules.push(Arc::new(schedule));
                    changed.push(true);
                    (
                        RateCurve::hold(at, spec.rate),
                        if spec.rate > 0.0 { spec.rate } else { 1.0 },
                    )
                }
            };
            let was_live = old.is_some_and(|j| self.live[j]);
            if was_live && !followed[id] && holds[id] {
                live_dropped.push(Arc::clone(&spec.name));
            }
            live.push(followed[id] || (was_live && !holds[id]));
            curves.push(curve);
            running.push(run);
            carried.push(old);
        }
        Reconfigured {
            specs: specs.to_vec(),
            curves,
            running,
            set: Arc::new(ClockSet {
                schedules,
                parents: parents.clone(),
                live: live.clone(),
                generation: self.generation + 1,
            }),
            parents,
            carried,
            live,
            live_dropped,
        }
    }

    /// Take the clocks `reconfigured` worked out, with the live rate inputs `inputs`
    /// (checked by [`check_clock_inputs`]): publish their schedules under a new generation,
    /// and give back the show's tables for them, for the swap. The clocks they replace are
    /// kept until [`ClockControl::commit`] or [`ClockControl::rollback`].
    pub(crate) fn install(
        &mut self,
        reconfigured: Reconfigured,
        inputs: &[ClockInput],
    ) -> ClockSwap {
        let Reconfigured {
            specs,
            curves,
            running,
            parents,
            carried,
            live,
            live_dropped: _,
            set,
        } = reconfigured;
        let saved = Saved {
            specs: std::mem::replace(&mut self.specs, specs),
            curves: std::mem::replace(&mut self.curves, curves),
            running: std::mem::replace(&mut self.running, running),
            live: std::mem::replace(&mut self.live, live),
            parents: std::mem::replace(&mut self.parents, parents),
            generation: self.generation,
            set: Arc::clone(&self.current),
        };
        self.index = index_of(&self.specs);
        self.children = children_of(&self.parents);
        // Updates are serialized: each install is committed or rolled back before the next
        debug_assert!(self.saved.is_none(), "an install waits for the last swap");
        self.saved = Some(saved);
        self.generation = set.generation;
        self.publish(set);
        let mut swap_inputs = Vec::with_capacity(inputs.len());
        swap_inputs.extend_from_slice(inputs);
        ClockSwap {
            generation: self.generation,
            parents: self.parents.clone(),
            live: self
                .live
                .iter()
                .map(|&l| l.then_some(Live::FRESH))
                .collect(),
            table: vec![TableEntry::root(0.0); self.parents.len()],
            carried,
            inputs: swap_inputs,
        }
    }

    /// The show took the clocks last installed: forget the ones they replaced.
    pub(crate) fn commit(&mut self) {
        self.saved = None;
    }

    /// At the end of a run, with the generation of the clocks the show stopped on: keep the
    /// installed clocks if it took them, else go back to the ones they replaced. Covers every
    /// way a swap can be lost (never sent, or sent to a show that stopped or failed first).
    pub(crate) fn settle(&mut self, shown: u64) {
        if self.saved.as_ref().is_some_and(|s| s.generation == shown) {
            self.rollback();
        }
        self.commit();
    }

    /// The show will never take the clocks last installed (the run stopped with the swap
    /// unsent, or the show thread failed): go back to the ones they replaced and publish
    /// those again, so commands reach the clocks the show runs.
    pub(crate) fn rollback(&mut self) {
        let Some(saved) = self.saved.take() else {
            return;
        };
        self.specs = saved.specs;
        self.curves = saved.curves;
        self.running = saved.running;
        self.live = saved.live;
        self.parents = saved.parents;
        self.index = index_of(&self.specs);
        self.children = children_of(&self.parents);
        self.generation = saved.generation;
        self.publish(saved.set);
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

/// The show's clocks: the newest published set, and each clock's time at this tick.
pub(crate) struct ShowClocks {
    reader: MailboxReader<Arc<ClockSet>>,
    /// The generation of the plan's clocks: a newer set waits for the swap.
    generation: u64,
    current: Arc<ClockSet>,
    /// Each clock's entry at this tick, by id; sized by the control side.
    table: Vec<TableEntry>,
    /// The wall time of this tick.
    t: f64,
    /// Each clock's parent, by id (the root's is itself).
    parents: Vec<ClockId>,
    /// Per clock: its live rate input's state, if it follows one.
    live: Vec<Option<Live>>,
}

/// A clock that follows a live rate input (T7): its show time is integrated per tick by the
/// trapezoid rule over its parent's time, as the C++ TWarp did, so it runs only forward.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Live {
    /// The input's value read at the end of the last tick: `Some` a rate relative to the
    /// parent (non-finite values held out, negative clamped to 0), `None` absent.
    fed: Option<f64>,
    /// Whether it has run a tick.
    started: bool,
    /// Its show time, relative rate and parent's show time at the last tick.
    s: f64,
    rel: f64,
    parent_s: f64,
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
        ClockControl::new(&[ClockSpec::show(1.0)], &[]).1
    }
}

impl ShowClocks {
    /// At the start of a tick at wall time `t`: take the newest schedules and work out every
    /// clock once, parents first. Allocates and frees nothing.
    pub(crate) fn begin_tick(&mut self, t: f64) {
        let (latest, fresh) = self.reader.latest();
        if fresh && latest.generation == self.generation {
            // The control side keeps the old set until it sees it let go: not freed here
            self.current = Arc::clone(latest);
        }
        self.t = t;
        let count = self.table.len().min(self.current.len());
        if count == 0 {
            return;
        }
        self.table[0] = TableEntry::root(t);
        for clock in 1..count {
            let parent = self.table[self.parents[clock].index()];
            let schedule = &self.current.schedules[clock];
            self.table[clock] = match self.live[clock].as_mut() {
                Some(live) => {
                    let scheduled = schedule.at(t, parent.time).unwrap_or(parent.time);
                    TableEntry {
                        time: live.advance(scheduled, parent.time),
                        root_chain: false,
                    }
                }
                None if schedule.inherits() => parent,
                None => TableEntry {
                    time: schedule.at(t, parent.time).unwrap_or(parent.time),
                    root_chain: false,
                },
            };
        }
    }

    /// Take a plan update's clocks, at the swap: its tables, and the newest schedules of its
    /// generation (published before the swap was sent). A kept clock whose time was
    /// integrated here keeps it: its state carries over, anchored on its parent's time at the
    /// last tick (the same parent: a clock never moves), and stops reading an input the
    /// update removed. `swap` is left holding the old tables. Allocates and frees nothing.
    pub(crate) fn swap(&mut self, swap: &mut ClockSwap) {
        std::mem::swap(&mut self.parents, &mut swap.parents);
        std::mem::swap(&mut self.live, &mut swap.live);
        std::mem::swap(&mut self.table, &mut swap.table);
        self.generation = swap.generation;
        let (latest, _) = self.reader.latest();
        debug_assert_eq!(
            latest.generation, self.generation,
            "a swap's clocks are published before it is sent"
        );
        if latest.generation == self.generation {
            // The control side keeps the old set until it sees it let go
            self.current = Arc::clone(latest);
        }
        // `swap.live` and `swap.table` now hold the old states and the last tick's entries
        for (new, old) in swap.carried.iter().enumerate() {
            let Some(old) = *old else { continue };
            let Some(Some(was)) = swap.live.get(old) else {
                continue;
            };
            let parent = self.parents.get(new).map_or(0, |p| p.index());
            let parent_s = swap
                .carried
                .get(parent)
                .copied()
                .flatten()
                .and_then(|p| swap.table.get(p))
                .map_or(self.t, |entry| entry.time.s);
            let followed = swap.inputs.iter().any(|i| i.clock.index() == new);
            if let Some(Some(fresh)) = self.live.get_mut(new) {
                *fresh = Live {
                    fed: if followed { was.fed } else { None },
                    parent_s,
                    ..*was
                };
            }
        }
    }

    /// The generation of the clocks this show runs.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// The value a clock's live rate input read at the end of this tick, for the next:
    /// `None` when the input has nothing (its node disabled, failed, or not yet published).
    /// A non-finite value holds the rate as it is; a negative one is 0.
    pub(crate) fn feed(&mut self, clock: ClockId, value: Option<f64>) {
        if let Some(Some(live)) = self.live.get_mut(clock.index()) {
            live.fed = match value {
                Some(v) if v.is_finite() => Some(v.max(0.0)),
                Some(_) => Some(live.rel),
                None => None,
            };
        }
    }

    /// `clock`'s entry at this tick; the root's for a clock not in the table.
    pub(crate) fn entry(&self, clock: ClockId) -> TableEntry {
        self.table
            .get(clock.index())
            .copied()
            .unwrap_or(TableEntry::root(self.t))
    }
}

impl Live {
    pub(crate) const FRESH: Self = Self {
        fed: None,
        started: false,
        s: 0.0,
        rel: 1.0,
        parent_s: 0.0,
    };

    /// Its time at this tick, given its schedule's time and its parent's. With no input the
    /// clock runs at the schedule's relative rate (the config's, or a command's).
    fn advance(&mut self, scheduled: ClockTime, parent: ClockTime) -> ClockTime {
        let rel = match self.fed {
            Some(v) => v,
            None if parent.rate > 0.0 => scheduled.rate / parent.rate,
            None => self.rel,
        };
        let s = if self.started {
            self.s + 0.5 * (self.rel + rel) * (parent.s - self.parent_s).max(0.0)
        } else {
            self.started = true;
            scheduled.s
        };
        self.s = s;
        self.rel = rel;
        self.parent_s = parent.s;
        ClockTime {
            s,
            rate: rel * parent.rate,
        }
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
        assert_eq!(
            check_clock_inputs(&clocks, &[input(2)]),
            Err(ClockError::LiveParent("a".into()))
        );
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
        let (control, mut show) = ClockControl::new(&specs, &[]);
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

    #[test]
    fn test_start_runs_a_clock_configured_paused_and_returns_to_the_last_rate_set() {
        let (mut control, mut show) = ClockControl::new(&with_show(&[spec("a", 1, 0.0)]), &[]);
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
        let (mut control, mut show) = ClockControl::new(&with_show(&[spec("a", 1, 1.0)]), &[]);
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
        let (mut control, mut show) = ClockControl::new(&specs, &[]);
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
        let (mut control, mut show) = ClockControl::new(&specs, &[]);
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
        let (mut control, _show) = ClockControl::new(&specs, &[]);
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
        let mut specs = vec![ClockSpec::show(1.0)];
        for i in 0..1000u32 {
            let parent = if i < 500 { i + 1 } else { 1 };
            let rate = if i % 7 == 0 { 0.5 } else { 1.0 };
            specs.push(spec(&format!("g{i}"), parent, rate));
        }
        let inputs = [input(1001)];
        let (mut control, mut show) = ClockControl::new(&specs, &inputs);
        show.begin_tick(0.0);
        control.command(ClockId(3), ClockCommand::Stop { seconds: 2.0 }, 0.5);
        let calls = rasl_graph::testing::alloc::allocations(|| {
            for i in 0..100 {
                show.begin_tick(f64::from(i) * 0.05);
            }
        });
        assert_eq!(calls, 0, "begin_tick");
        // An update that adds a clock and keeps the live one
        let mut next = specs.clone();
        next.push(spec("new", 1, 0.5));
        let ready = control.reconfigure(&next, &inputs, 1.0, 5.0, 5.0);
        let mut swap = control.install(ready, &inputs);
        let calls = rasl_graph::testing::alloc::allocations(|| {
            show.swap(&mut swap);
            show.begin_tick(5.05);
        });
        assert_eq!(calls, 0, "swap");
        assert_eq!(show.entry(ClockId(1002)).time.rate, 0.5);
    }

    #[test]
    fn test_a_live_clock_integrates_its_input_holds_bad_values_and_falls_back_when_absent() {
        let (_, mut show) = ClockControl::new(&with_show(&[spec("live", 1, 0.5)]), &[input(2)]);
        // The first tick takes the schedule's time; with no input, the config's rate
        assert_eq!(tick(&mut show, 1.0, 2), time(0.5, 0.5));
        assert_eq!(tick(&mut show, 2.0, 2), time(1.0, 0.5));
        show.feed(ClockId(2), Some(2.0));
        assert_eq!(tick(&mut show, 3.0, 2), time(2.25, 2.0));
        show.feed(ClockId(2), Some(f64::NAN));
        assert_eq!(tick(&mut show, 4.0, 2), time(4.25, 2.0));
        show.feed(ClockId(2), Some(-3.0));
        assert_eq!(tick(&mut show, 5.0, 2), time(5.25, 0.0));
        show.feed(ClockId(2), None);
        assert_eq!(tick(&mut show, 6.0, 2), time(5.5, 0.5));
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
    ) -> Vec<Arc<str>> {
        let next = control.reconfigure(specs, inputs, transition, now, now);
        let dropped = next.live_dropped.clone();
        let mut swap = control.install(next, inputs);
        show.swap(&mut swap);
        control.commit();
        dropped
    }

    #[test]
    fn test_a_kept_live_clock_keeps_integrating_across_an_update() {
        let specs = with_show(&[spec("live", 1, 1.0)]);
        let (mut control, mut show) = ClockControl::new(&specs, &[input(2)]);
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
        let (mut control, mut show) = ClockControl::new(&specs, &[input(2)]);
        tick(&mut show, 1.0, 2);
        show.feed(ClockId(2), Some(3.0));
        assert_eq!(tick(&mut show, 2.0, 2), time(3.0, 3.0));
        assert_eq!(tick(&mut show, 3.0, 2), time(6.0, 3.0));
        // The `connect` goes: the clock carries on from 6 at its schedule's rate, not from
        // its schedule's time (3)
        reload(&mut control, &mut show, &specs, &[], 0.0, 3.0);
        assert!(control.is_live(ClockId(2)));
        assert_eq!(control.current().at(ClockId(2), 3.0), None, "integrated");
        assert_eq!(tick(&mut show, 4.0, 2), time(8.0, 1.0));
        assert_eq!(tick(&mut show, 5.0, 2), time(9.0, 1.0));
        // Unless the update puts a clock inside it: then it goes back to its schedule
        let holding = with_show(&[spec("live", 1, 1.0), spec("live/inner", 2, 1.0)]);
        let dropped = reload(&mut control, &mut show, &holding, &[], 0.0, 5.0);
        assert_eq!(dropped, vec![Arc::<str>::from("live")]);
        assert!(!control.is_live(ClockId(2)));
        assert_eq!(tick(&mut show, 6.0, 2), time(6.0, 1.0));
    }

    #[test]
    fn test_a_scheduled_clock_that_starts_following_a_live_input_starts_from_its_time() {
        let specs = with_show(&[spec("a", 1, 0.5)]);
        let (mut control, mut show) = ClockControl::new(&specs, &[]);
        assert_eq!(tick(&mut show, 4.0, 2), time(2.0, 0.5));
        reload(&mut control, &mut show, &specs, &[input(2)], 0.0, 4.0);
        assert_eq!(tick(&mut show, 5.0, 2), time(2.5, 0.5));
        show.feed(ClockId(2), Some(1.0));
        assert_eq!(tick(&mut show, 6.0, 2), time(3.25, 1.0));
    }

    #[test]
    fn test_a_new_clock_inherits_or_starts_at_its_parents_time() {
        let (mut control, mut show) = ClockControl::new(&with_show(&[spec("a", 1, 2.0)]), &[]);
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
        let (mut control, mut show) = ClockControl::new(&with_show(&[spec("a", 1, 1.0)]), &[]);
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
        let (mut control, mut show) = ClockControl::new(&specs, &[]);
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
        let (mut control, show) = ClockControl::new(&one, &[]);
        let next = control.reconfigure(&specs, &[], 0.0, 1.0, 1.0);
        let _lost = control.install(next, &[]);
        control.settle(show.generation());
        assert_eq!(control.id("b"), None);
        // It took it: kept
        let (mut control, mut show) = ClockControl::new(&one, &[]);
        let next = control.reconfigure(&specs, &[], 0.0, 1.0, 1.0);
        let mut swap = control.install(next, &[]);
        show.swap(&mut swap);
        control.settle(show.generation());
        assert_eq!(control.id("b"), Some(ClockId(2)));
        assert_eq!(control.current().generation, show.generation());
    }

    #[test]
    fn test_clocks_installed_but_never_swapped_in_are_rolled_back() {
        let (mut control, mut show) = ClockControl::new(&with_show(&[spec("a", 1, 1.0)]), &[]);
        tick(&mut show, 1.0, 2);
        let specs = with_show(&[spec("b", 1, 1.0), spec("a", 1, 0.5)]);
        let next = control.reconfigure(&specs, &[], 0.0, 1.0, 1.0);
        let swap = control.install(next, &[]);
        // Meanwhile the show runs the old clocks, which is what the runtime reports
        assert_eq!(control.shown().generation, 0);
        assert_eq!(control.id("b"), Some(ClockId(2)));
        drop(swap);
        control.rollback();
        assert_eq!(control.id("b"), None);
        assert_eq!(control.current().generation, 0);
        // Commands reach the clocks the show runs
        control.command(ClockId(2), ClockCommand::Stop { seconds: 0.0 }, 2.0);
        assert_eq!(tick(&mut show, 3.0, 2), time(2.0, 0.0));
    }
}
