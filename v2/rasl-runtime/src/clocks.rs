//! Show clocks at run time (time model T1 and T3): the clocks a plan declares, the control
//! side that turns rate commands into closed-form schedules, and the show's table of each
//! clock's time at the current tick.
//!
//! A plan declares clocks ([`ClockSpec`], [`RunPlan::clocks`]) and puts nodes on them
//! ([`RunPlan::node_clocks`]); a node on no declared clock is on the root, whose show time
//! is the wall clock (`tick.t`) exactly. Each clock's own rate, relative to its parent,
//! eases on the wall clock and its show time is the exact integral
//! ([`rasl_signal::timewarp`]).
//!
//! - **Control side** ([`ClockControl`]): keeps each clock's rate curve, applies the rate
//!   commands sent through [`crate::RuntimeHandle`] (set a rate, start, stop, each eased
//!   over wall seconds), rebuilds the schedules of the clock and every clock below it, and
//!   publishes them as one immutable [`ClockSet`] through a latest-wins mailbox. It keeps
//!   every set it published until the show has let go of it, so nothing is freed on the
//!   show thread.
//! - **Show** ([`ShowClocks`]): at the start of each tick takes the newest set (one atomic
//!   swap, no allocation) and evaluates each clock once into a table sized for the most
//!   clocks a plan may declare. The executor reads a node's clock from it at each pull.
//!
//! - **Plan updates** ([`ClockControl::reconfigure`], [`ShowClocks::swap`]): an update may
//!   change the clocks (time model decision 2). Clocks are matched by name. A new clock
//!   starts at its parent's time; a kept clock keeps its time, even under another parent;
//!   a config rate edit eases over the update's transition and ends any command's hold on
//!   that clock (decision 9), while a clock whose config rate is unchanged keeps the rate a
//!   command gave it. The control side builds the new schedules and the show's per-clock
//!   tables, publishes the schedules under a new generation (which the show ignores until
//!   the swap), and hands the tables to the show in the swap; the old ones come back to be
//!   freed. A live rate input's state carries over for a kept clock that stays live.
//!
//! A command takes effect from a wall time a little ahead of now ([`ClockControl::lead`]),
//! so the show normally holds the new schedule before it starts and show time stays
//! continuous; a show that takes it late (past the lead) jumps by the rate difference over
//! the lateness. Inline (one task) the lead is 0.

use std::collections::BTreeMap;
use std::sync::Arc;

use rasl_graph::mailbox::{mailbox, Bell, Mailbox, MailboxReader};
use rasl_graph::{ClockId, ClockInput};
use rasl_signal::timewarp::{RateCurve, Schedule, MAX_DEPTH};

/// The most clocks one plan may declare (the root not counted).
pub const MAX_CLOCKS: usize = 255;

pub use rasl_graph::ClockSpec;

/// Why a plan's clocks are refused.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ClockError {
    /// More than [`MAX_CLOCKS`].
    #[error("a plan may declare at most {MAX_CLOCKS} clocks, got {0}")]
    TooMany(usize),
    /// Two clocks share a name.
    #[error("clock '{0}' is declared twice")]
    Duplicate(String),
    /// A parent that is not the root or an earlier clock.
    #[error("clock '{0}' has a parent that is not declared before it")]
    Parent(String),
    /// Nested deeper than [`MAX_DEPTH`].
    #[error("clock '{0}' is nested deeper than {MAX_DEPTH} clocks")]
    Depth(String),
    /// A negative or non-finite rate.
    #[error("clock '{name}': rate must be a finite number 0 or more, got {rate}")]
    Rate {
        /// The clock.
        name: String,
        /// The rate.
        rate: f64,
    },
    /// A node put on a clock the plan does not declare.
    #[error("node '{node}' is on clock {clock}, which the plan does not declare")]
    Unknown {
        /// The node.
        node: String,
        /// The clock's index.
        clock: u16,
    },
    /// A live rate input on a clock the plan does not declare, or the root, or one clock
    /// given two inputs.
    #[error("a live rate input names clock {0}, which is not a declared clock or already has one")]
    InputClock(u16),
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

/// Check a plan's clocks and node placements.
///
/// # Errors
/// The first problem found, as a [`ClockError`].
pub fn check_clocks(
    clocks: &[ClockSpec],
    node_clocks: &BTreeMap<Arc<str>, ClockId>,
) -> Result<(), ClockError> {
    if clocks.len() > MAX_CLOCKS {
        return Err(ClockError::TooMany(clocks.len()));
    }
    let mut depth = vec![0usize; clocks.len() + 1];
    for (i, spec) in clocks.iter().enumerate() {
        let id = i + 1;
        if clocks[..i].iter().any(|c| c.name == spec.name) {
            return Err(ClockError::Duplicate(spec.name.to_string()));
        }
        let parent = usize::from(spec.parent.0);
        if parent >= id {
            return Err(ClockError::Parent(spec.name.to_string()));
        }
        depth[id] = depth[parent] + 1;
        if depth[id] > MAX_DEPTH {
            return Err(ClockError::Depth(spec.name.to_string()));
        }
        if !(spec.rate.is_finite() && spec.rate >= 0.0) {
            return Err(ClockError::Rate {
                name: spec.name.to_string(),
                rate: spec.rate,
            });
        }
    }
    for (node, clock) in node_clocks {
        if usize::from(clock.0) > clocks.len() {
            return Err(ClockError::Unknown {
                node: node.to_string(),
                clock: clock.0,
            });
        }
    }
    Ok(())
}

/// Check a plan's live rate inputs against its clocks: each names a declared clock (not the
/// root), at most one per clock, and a clock with one holds no other clock.
///
/// # Errors
/// [`ClockError::InputClock`] or [`ClockError::LiveParent`].
pub fn check_clock_inputs(clocks: &[ClockSpec], inputs: &[ClockInput]) -> Result<(), ClockError> {
    for (i, input) in inputs.iter().enumerate() {
        let id = input.clock;
        let twice = inputs[..i].iter().any(|other| other.clock == id);
        if id.is_root() || usize::from(id.0) > clocks.len() || twice {
            return Err(ClockError::InputClock(id.0));
        }
        if clocks.iter().any(|c| c.parent == id) {
            return Err(ClockError::LiveParent(
                clocks[usize::from(id.0) - 1].name.to_string(),
            ));
        }
    }
    Ok(())
}

/// Every clock's schedule, by [`ClockId`] (index 0 is the root). Immutable once published.
#[derive(Debug)]
pub struct ClockSet {
    schedules: Vec<Schedule>,
    /// Which plan's clocks these are: a plan update that changes the clocks starts a new
    /// generation, which the show takes only at the swap.
    generation: u64,
}

impl ClockSet {
    /// (show time, rate against the wall clock) of `clock` at wall time `w`; the root's
    /// for an unknown clock.
    pub fn at(&self, clock: ClockId, w: f64) -> (f64, f64) {
        self.schedules
            .get(usize::from(clock.0))
            .map_or((w, 1.0), |s| s.at(w))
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

/// New clocks for a plan update, worked out on the control side
/// ([`ClockControl::reconfigure`]) and installed when the update is about to swap
/// ([`ClockControl::install`]).
#[derive(Debug)]
pub(crate) struct Reconfigured {
    specs: Vec<ClockSpec>,
    curves: Vec<RateCurve>,
    running: Vec<f64>,
    /// Per new clock (by id; 0 the root), the id of the clock it keeps, if any.
    carried: Vec<Option<usize>>,
    pub(crate) set: Arc<ClockSet>,
}

/// The show's per-clock tables for a plan update's clocks, made on the control side and
/// swapped in by the show ([`ShowClocks::swap`]); after the swap it holds the old tables,
/// carried back to the control side to be freed.
#[derive(Debug)]
pub(crate) struct ClockSwap {
    generation: u64,
    parents: Vec<ClockId>,
    live: Vec<Option<Live>>,
    carried: Vec<Option<usize>>,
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
}

impl std::fmt::Debug for ClockControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClockControl")
            .field("clocks", &self.specs.len())
            .finish_non_exhaustive()
    }
}

impl ClockControl {
    /// The clocks of a plan starting at wall time 0, and the show's end. `specs` must have
    /// passed [`check_clocks`].
    pub(crate) fn new(specs: &[ClockSpec]) -> (Self, ShowClocks) {
        let curves: Vec<RateCurve> = std::iter::once(RateCurve::hold(0.0, 1.0))
            .chain(specs.iter().map(|s| RateCurve::hold(0.0, s.rate)))
            .collect();
        let set = Arc::new(build_all(specs, &curves, &[], 0.0, 0.0, 0));
        let (writer, reader) = mailbox(Arc::clone(&set), &Bell::immediate());
        let control = Self {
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
        };
        let show = ShowClocks {
            reader,
            generation: 0,
            current: set,
            now: Vec::with_capacity(MAX_CLOCKS + 1),
            parents: std::iter::once(ClockId::ROOT)
                .chain(specs.iter().map(|s| s.parent))
                .collect(),
            live: vec![None; specs.len() + 1],
        };
        (control, show)
    }

    /// The id of the clock named `name`.
    pub(crate) fn id(&self, name: &str) -> Option<ClockId> {
        let i = self.specs.iter().position(|s| &*s.name == name)?;
        u16::try_from(i + 1).ok().map(ClockId)
    }

    /// The schedules now published.
    pub(crate) fn current(&self) -> &Arc<ClockSet> {
        &self.current
    }

    /// The wall seconds ahead of now that a change takes effect.
    pub(crate) fn lead(&self) -> f64 {
        self.lead
    }

    /// Apply `command` to `clock` from wall time `now + lead` and publish the new
    /// schedules. `now` is the wall clock (`tick.t`) now.
    pub(crate) fn command(&mut self, clock: ClockId, command: ClockCommand, now: f64) {
        let id = usize::from(clock.0);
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
        // The curves keep what the oldest schedule still in use needs
        for curve in &mut self.curves {
            curve.compact(now);
        }
        let before: Vec<Option<&Schedule>> = (1..=self.specs.len())
            .map(|i| self.current.schedules.get(i))
            .collect();
        let set = build_all(&self.specs, &self.curves, &before, at, now, self.generation);
        self.publish(Arc::new(set));
    }

    /// The clocks `specs` (checked by [`check_clocks`]) would have from wall time `at` if a
    /// plan update brought them now, with a config rate edit eased over `transition` wall
    /// seconds: see the module docs. Changes nothing; [`ClockControl::install`] applies it.
    pub(crate) fn reconfigure(
        &self,
        specs: &[ClockSpec],
        transition: f64,
        at: f64,
        now: f64,
    ) -> Reconfigured {
        let mut curves = vec![RateCurve::hold(0.0, 1.0)];
        let mut running = vec![1.0];
        let mut carried = vec![Some(0)];
        for spec in specs {
            let old = self.specs.iter().position(|o| o.name == spec.name);
            match old {
                Some(j) => {
                    let mut curve = self.curves[j + 1].clone();
                    let mut run = self.running[j + 1];
                    if spec.rate != self.specs[j].rate {
                        // A config rate edit ends a command's hold (decision 9)
                        curve.ease_to(at, spec.rate, transition.max(0.0));
                        if spec.rate > 0.0 {
                            run = spec.rate;
                        }
                    }
                    curves.push(curve);
                    running.push(run);
                }
                None => {
                    curves.push(RateCurve::hold(at, spec.rate));
                    running.push(if spec.rate > 0.0 { spec.rate } else { 1.0 });
                }
            }
            carried.push(old.map(|j| j + 1));
        }
        for curve in &mut curves {
            curve.compact(now);
        }
        let before: Vec<Option<&Schedule>> = carried[1..]
            .iter()
            .map(|old| old.and_then(|j| self.current.schedules.get(j)))
            .collect();
        let set = build_all(specs, &curves, &before, at, now, self.generation + 1);
        Reconfigured {
            specs: specs.to_vec(),
            curves,
            running,
            carried,
            set: Arc::new(set),
        }
    }

    /// Take the clocks `reconfigured` worked out, with the live rate inputs `inputs`
    /// (checked by [`check_clock_inputs`]): publish their schedules under a new generation,
    /// and give back the show's tables for them, for the swap.
    pub(crate) fn install(
        &mut self,
        reconfigured: Reconfigured,
        inputs: &[ClockInput],
    ) -> ClockSwap {
        let Reconfigured {
            specs,
            curves,
            running,
            carried,
            set,
        } = reconfigured;
        self.specs = specs;
        self.curves = curves;
        self.running = running;
        self.generation = set.generation;
        self.publish(set);
        let mut live: Vec<Option<Live>> = vec![None; self.specs.len() + 1];
        for input in inputs {
            if let Some(slot) = live.get_mut(usize::from(input.clock.0)) {
                *slot = Some(Live::FRESH);
            }
        }
        let mut swap_inputs = Vec::with_capacity(inputs.len());
        swap_inputs.extend_from_slice(inputs);
        ClockSwap {
            generation: self.generation,
            parents: std::iter::once(ClockId::ROOT)
                .chain(self.specs.iter().map(|s| s.parent))
                .collect(),
            live,
            carried,
            inputs: swap_inputs,
        }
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

/// Every clock's schedule from `curves`: unchanged before wall time `from` (taken from
/// `before`, each clock's old schedule by index, `None` for a clock new at `from`), rebuilt
/// from there; pieces that ended by `keep_from` dropped.
fn build_all(
    specs: &[ClockSpec],
    curves: &[RateCurve],
    before: &[Option<&Schedule>],
    from: f64,
    keep_from: f64,
    generation: u64,
) -> ClockSet {
    let mut schedules = vec![Schedule::Root];
    for (i, spec) in specs.iter().enumerate() {
        let parent = &schedules[usize::from(spec.parent.0)];
        let old = before.get(i).copied().flatten();
        let s_from = match old {
            Some(old) => old.at(from).0,
            // A new clock starts at its parent's time
            None => parent.at(from).0,
        };
        let schedule = Schedule::build(&curves[i + 1], parent, from, s_from, old, keep_from);
        schedules.push(schedule);
    }
    ClockSet {
        schedules,
        generation,
    }
}

/// The show's clocks: the newest published set, and each clock's time at this tick.
pub(crate) struct ShowClocks {
    reader: MailboxReader<Arc<ClockSet>>,
    /// The generation of the plan's clocks: a newer set waits for the swap.
    generation: u64,
    current: Arc<ClockSet>,
    /// (show time, rate) per clock at this tick; capacity for every clock a plan may have.
    now: Vec<(f64, f64)>,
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
            .field("now", &self.now)
            .finish_non_exhaustive()
    }
}

impl Default for ShowClocks {
    /// The root clock alone.
    fn default() -> Self {
        ClockControl::new(&[]).1
    }
}

impl ShowClocks {
    /// At the start of a tick at wall time `t`: take the newest schedules and evaluate every
    /// clock once. Allocates and frees nothing.
    pub(crate) fn begin_tick(&mut self, t: f64) {
        let (latest, fresh) = self.reader.latest();
        if fresh && latest.generation == self.generation {
            // The control side keeps the old set until it sees it let go: not freed here
            self.current = Arc::clone(latest);
        }
        self.now.clear();
        for clock in 0..self.current.len().min(self.now.capacity()) {
            let id = ClockId(u16::try_from(clock).unwrap_or(u16::MAX));
            let scheduled = self.current.at(id, t);
            let now = match self.live.get_mut(clock).and_then(Option::as_mut) {
                None => scheduled,
                Some(live) => {
                    // Parents come first, so the parent's time at this tick is known
                    let parent = usize::from(self.parents[clock].0);
                    let (parent_s, parent_rate) = if parent == 0 {
                        (t, 1.0)
                    } else {
                        self.now[parent]
                    };
                    live.advance(scheduled, parent_s, parent_rate)
                }
            };
            self.now.push(now);
        }
    }

    /// Follow live rate inputs on `clocks` (checked by [`check_clock_inputs`]).
    pub(crate) fn follow(&mut self, clocks: impl IntoIterator<Item = ClockId>) {
        for clock in clocks {
            if let Some(slot) = self.live.get_mut(usize::from(clock.0)) {
                *slot = Some(Live::FRESH);
            }
        }
    }

    /// Take a plan update's clocks, at the swap: its tables, and the newest schedules of its
    /// generation (published before the swap was sent). A kept clock that follows a live
    /// input on both sides keeps its integrated state. `swap` is left holding the old
    /// tables. Allocates and frees nothing.
    pub(crate) fn swap(&mut self, swap: &mut ClockSwap) {
        std::mem::swap(&mut self.parents, &mut swap.parents);
        std::mem::swap(&mut self.live, &mut swap.live);
        // `swap.live` now holds the old states
        for (new, old) in swap.carried.iter().enumerate() {
            let Some(old) = *old else { continue };
            if let (Some(Some(fresh)), Some(Some(was))) =
                (self.live.get_mut(new), swap.live.get(old))
            {
                *fresh = *was;
            }
        }
        self.generation = swap.generation;
        let (latest, _) = self.reader.latest();
        if latest.generation == self.generation {
            // The control side keeps the old set until it sees it let go
            self.current = Arc::clone(latest);
        }
    }

    /// The value a clock's live rate input read at the end of this tick, for the next:
    /// `None` when the input has nothing (its node disabled, failed, or not yet published).
    /// A non-finite value holds the rate as it is; a negative one is 0.
    pub(crate) fn feed(&mut self, clock: ClockId, value: Option<f64>) {
        if let Some(Some(live)) = self.live.get_mut(usize::from(clock.0)) {
            live.fed = match value {
                Some(v) if v.is_finite() => Some(v.max(0.0)),
                Some(_) => Some(live.rel),
                None => None,
            };
        }
    }

    /// (show time, rate) of `clock` at this tick; `None` for the root or a clock not in
    /// the table.
    pub(crate) fn get(&self, clock: ClockId) -> Option<(f64, f64)> {
        if clock.is_root() {
            return None;
        }
        self.now.get(usize::from(clock.0)).copied()
    }
}

impl Live {
    const FRESH: Self = Self {
        fed: None,
        started: false,
        s: 0.0,
        rel: 1.0,
        parent_s: 0.0,
    };

    /// (show time, rate) at this tick, given the schedule's (show time, rate) for the clock
    /// and its parent's. With no input the clock runs at the schedule's relative rate (the
    /// config's, or a command's).
    fn advance(&mut self, scheduled: (f64, f64), parent_s: f64, parent_rate: f64) -> (f64, f64) {
        let rel = match self.fed {
            Some(v) => v,
            None if parent_rate > 0.0 => scheduled.1 / parent_rate,
            None => self.rel,
        };
        let s = if self.started {
            self.s + 0.5 * (self.rel + rel) * (parent_s - self.parent_s).max(0.0)
        } else {
            self.started = true;
            scheduled.0
        };
        self.s = s;
        self.rel = rel;
        self.parent_s = parent_s;
        (s, rel * parent_rate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str, parent: u16, rate: f64) -> ClockSpec {
        ClockSpec {
            name: name.into(),
            parent: ClockId(parent),
            rate,
        }
    }

    #[test]
    fn test_clocks_are_checked() {
        let none = BTreeMap::new();
        assert!(check_clocks(&[spec("a", 0, 0.5), spec("b", 1, 2.0)], &none).is_ok());
        assert_eq!(
            check_clocks(&[spec("a", 0, 1.0), spec("a", 0, 1.0)], &none),
            Err(ClockError::Duplicate("a".into()))
        );
        assert!(matches!(
            check_clocks(&[spec("a", 1, 1.0)], &none),
            Err(ClockError::Parent(_))
        ));
        assert!(matches!(
            check_clocks(&[spec("a", 0, -1.0)], &none),
            Err(ClockError::Rate { .. })
        ));
        let deep: Vec<ClockSpec> = (0..=MAX_DEPTH as u16)
            .map(|i| spec(&format!("c{i}"), i, 1.0))
            .collect();
        assert!(matches!(
            check_clocks(&deep, &none),
            Err(ClockError::Depth(_))
        ));
        let mut nodes = BTreeMap::new();
        nodes.insert(Arc::from("n"), ClockId(2));
        assert!(matches!(
            check_clocks(&[spec("a", 0, 1.0)], &nodes),
            Err(ClockError::Unknown { .. })
        ));
    }

    #[test]
    fn test_start_runs_a_clock_configured_paused_and_returns_to_the_last_rate_set() {
        let (mut control, mut show) = ClockControl::new(&[spec("a", 0, 0.0)]);
        let a = control.id("a").unwrap();
        control.command(a, ClockCommand::Start { seconds: 0.0 }, 1.0);
        show.begin_tick(2.0);
        assert_eq!(show.get(a), Some((1.0, 1.0)));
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
        show.begin_tick(5.0);
        assert_eq!(show.get(a), Some((1.0 + 2.0 + 2.0, 2.0)));
    }

    #[test]
    fn test_a_command_reaches_the_show_and_old_sets_are_freed_on_the_control_side() {
        let (mut control, mut show) = ClockControl::new(&[spec("a", 0, 1.0)]);
        let a = control.id("a").unwrap();
        show.begin_tick(1.0);
        assert_eq!(show.get(a), Some((1.0, 1.0)));
        control.command(a, ClockCommand::Stop { seconds: 1.0 }, 1.0);
        show.begin_tick(3.0);
        assert_eq!(show.get(a), Some((1.5, 0.0)));
        control.command(a, ClockCommand::Start { seconds: 0.0 }, 4.0);
        show.begin_tick(5.0);
        assert_eq!(show.get(a), Some((2.5, 1.0)));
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
        let (mut control, mut show) = ClockControl::new(&[spec("a", 0, 1.0), spec("b", 1, 0.5)]);
        let (a, b) = (control.id("a").unwrap(), control.id("b").unwrap());
        control.command(
            a,
            ClockCommand::SetRate {
                rate: 2.0,
                seconds: 0.0,
            },
            2.0,
        );
        show.begin_tick(4.0);
        assert_eq!(show.get(a), Some((6.0, 2.0)));
        assert_eq!(show.get(b), Some((3.0, 1.0)));
        assert_eq!(show.get(ClockId::ROOT), None);
    }

    #[test]
    fn test_the_show_side_allocates_nothing() {
        let (mut control, mut show) = ClockControl::new(&[spec("a", 0, 1.0), spec("b", 1, 0.5)]);
        let a = control.id("a").unwrap();
        show.begin_tick(0.0);
        control.command(a, ClockCommand::Stop { seconds: 2.0 }, 0.5);
        let calls = rasl_graph::testing::alloc::allocations(|| {
            for i in 0..100 {
                show.begin_tick(f64::from(i) * 0.05);
            }
        });
        assert_eq!(calls, 0);
    }

    #[test]
    fn test_a_live_clock_integrates_its_input_holds_bad_values_and_falls_back_when_absent() {
        let (_, mut show) = ClockControl::new(&[spec("live", 0, 0.5)]);
        show.follow([ClockId(1)]);
        let at = |show: &mut ShowClocks, t: f64| {
            show.begin_tick(t);
            show.get(ClockId(1)).unwrap()
        };
        // The first tick takes the schedule's time; with no input, the config's rate
        assert_eq!(at(&mut show, 1.0), (0.5, 0.5));
        assert_eq!(at(&mut show, 2.0), (1.0, 0.5));
        show.feed(ClockId(1), Some(2.0));
        assert_eq!(at(&mut show, 3.0), (2.25, 2.0));
        show.feed(ClockId(1), Some(f64::NAN));
        assert_eq!(at(&mut show, 4.0), (4.25, 2.0));
        show.feed(ClockId(1), Some(-3.0));
        assert_eq!(at(&mut show, 5.0), (5.25, 0.0));
        show.feed(ClockId(1), None);
        assert_eq!(at(&mut show, 6.0), (5.5, 0.5));
    }

    #[test]
    fn test_live_inputs_are_checked() {
        let clocks = [spec("a", 0, 1.0), spec("b", 1, 1.0)];
        let input = |clock: u16| ClockInput {
            clock: ClockId(clock),
            node: "n".into(),
            port: "out".into(),
        };
        assert!(check_clock_inputs(&clocks, &[input(2)]).is_ok());
        assert_eq!(
            check_clock_inputs(&clocks, &[input(1)]),
            Err(ClockError::LiveParent("a".into()))
        );
        assert_eq!(
            check_clock_inputs(&clocks, &[input(0)]),
            Err(ClockError::InputClock(0))
        );
        assert_eq!(
            check_clock_inputs(&clocks, &[input(3)]),
            Err(ClockError::InputClock(3))
        );
        assert_eq!(
            check_clock_inputs(&clocks, &[input(2), input(2)]),
            Err(ClockError::InputClock(2))
        );
    }
}
