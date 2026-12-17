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
//!   freed. A kept clock moved under another parent keeps its rate against the wall clock
//!   too: its own rate eases from what keeps that rate to its target over the transition.
//!   The control side keeps the clocks it replaced until the show has taken the new ones
//!   ([`ClockControl::commit`]), and goes back to them if it never does
//!   ([`ClockControl::rollback`]); the runtime holds clock commands meanwhile.
//! - **Nodes moved to another clock:** a node whose new clock shows another time at the swap
//!   keeps running if it rebases ([`rasl_graph::Node::rebases_show_time`]: Waveform,
//!   Twinkle and Cycle shift their phase; Bands, Smooth and CueStack have nothing to shift)
//!   or is Pure or External; any other node restarts there. A rebased oscillator keeps its
//!   output continuous, so it runs on its new clock with the phase offset it brought: it is
//!   not in step with an identical oscillator built fresh on that clock until it restarts
//!   (Matt, 2026-12-17: continuity over alignment; a switch to snap to the clock's phase is
//!   a follow-up).
//! - **Live clocks across an update:** a kept clock whose time was integrated on the show
//!   (it followed a live rate input) keeps that time: its integrated state carries over,
//!   re-anchored on its parent's time at the swap. One whose input the update removes
//!   keeps integrating, at its schedule's rate as with an absent input, until a later
//!   update removes the clock; unless the update puts clocks inside it, when it goes back
//!   to its schedule's time (logged as `clock_live_time_dropped`).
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
    /// The plan's first clock is not the show's (named `""`, inside the root), or another
    /// clock sits in the root: every graph's clock sits inside its outer graph's. Checked
    /// from the graph-owned clocks' first slice on.
    #[error(
        "clock '{0}': a plan's first clock is the show's, named \"\" inside the root clock, \
         and every other clock sits inside another declared clock"
    )]
    Show(String),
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
        clock: u32,
    },
    /// A live rate input on a clock the plan does not declare, or the root, or one clock
    /// given two inputs.
    #[error("a live rate input names clock {0}, which is not a declared clock or already has one")]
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
        let parent = spec.parent.index();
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
        if clock.index() > clocks.len() {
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
        if id.is_root() || id.index() > clocks.len() || twice {
            return Err(ClockError::InputClock(id.0));
        }
        if clocks.iter().any(|c| c.parent == id) {
            return Err(ClockError::LiveParent(
                clocks[id.index() - 1].name.to_string(),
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
            .get(clock.index())
            .map_or((w, 1.0), |s| s.at(w))
    }

    /// Whether `clock`'s rate against the wall clock holds from wall time `w` on: no ease
    /// is running or due, on it or any clock above it. True for the root and an unknown
    /// clock.
    pub fn holds_from(&self, clock: ClockId, w: f64) -> bool {
        self.schedules
            .get(clock.index())
            .is_none_or(|s| s.holds_from(w))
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
    /// Per new clock (by id), whether its time is integrated on the show.
    live: Vec<bool>,
    /// Kept clocks whose integrated time is given up because the update puts clocks
    /// inside them.
    pub(crate) live_dropped: Vec<Arc<str>>,
    pub(crate) set: Arc<ClockSet>,
}

impl Reconfigured {
    /// Whether `clock`'s time is integrated on the show (a live rate input, or one it had).
    pub(crate) fn is_live(&self, clock: ClockId) -> bool {
        self.live.get(clock.index()).copied().unwrap_or(false)
    }
}

/// The control side's clocks as they were before an update installed new ones, kept until
/// the show takes them.
#[derive(Debug)]
struct Saved {
    specs: Vec<ClockSpec>,
    curves: Vec<RateCurve>,
    running: Vec<f64>,
    live: Vec<bool>,
    generation: u64,
    set: Arc<ClockSet>,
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
    /// Per clock by id: whether its time is integrated on the show (a live rate input, or
    /// one it had before an update removed it).
    live: Vec<bool>,
    /// The clocks an installed update replaced, until the show takes the new ones.
    saved: Option<Saved>,
    /// Whether rate commands wait: a plan update in flight kept a moved node running
    /// because two clocks showed the same time, which a command could undo before the swap.
    hold: bool,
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
            live: live.clone(),
            saved: None,
            hold: false,
        };
        let show = ShowClocks {
            reader,
            generation: 0,
            current: set,
            now: Vec::with_capacity(MAX_CLOCKS + 1),
            t: 0.0,
            parents: std::iter::once(ClockId::ROOT)
                .chain(specs.iter().map(|s| s.parent))
                .collect(),
            live: live.iter().map(|&l| l.then_some(Live::FRESH)).collect(),
        };
        (control, show)
    }

    /// The id of the clock named `name`.
    pub(crate) fn id(&self, name: &str) -> Option<ClockId> {
        let i = self.specs.iter().position(|s| &*s.name == name)?;
        Some(ClockId::from_index(i + 1))
    }

    /// The schedules now published.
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
    pub(crate) fn is_live(&self, clock: ClockId) -> bool {
        self.live.get(clock.index()).copied().unwrap_or(false)
    }

    /// The wall seconds ahead of now that a change takes effect.
    pub(crate) fn lead(&self) -> f64 {
        self.lead
    }

    /// Apply `command` to `clock` from wall time `now + lead` and publish the new
    /// schedules. `now` is the wall clock (`tick.t`) now.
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

    /// The clocks `specs` (checked by [`check_clocks`]), with the live rate inputs `inputs`
    /// (checked by [`check_clock_inputs`]), would have from wall time `at` if a plan update
    /// brought them now, with a config rate edit eased over `transition` wall seconds: see
    /// the module docs. Changes nothing; [`ClockControl::install`] applies it.
    pub(crate) fn reconfigure(
        &self,
        specs: &[ClockSpec],
        inputs: &[ClockInput],
        transition: f64,
        at: f64,
        now: f64,
    ) -> Reconfigured {
        let transition = transition.max(0.0);
        let mut curves = vec![RateCurve::hold(0.0, 1.0)];
        let mut running = vec![1.0];
        let mut carried = vec![Some(0)];
        let mut live = vec![false];
        let mut live_dropped = Vec::new();
        let mut schedules = vec![Schedule::Root];
        for (i, spec) in specs.iter().enumerate() {
            let id = i + 1;
            let old = self
                .specs
                .iter()
                .position(|o| o.name == spec.name)
                .map(|j| j + 1);
            let parent = &schedules[spec.parent.index()];
            let (curve, run, before) = match old {
                Some(j) => {
                    let mut curve = self.curves[j].clone();
                    let mut run = self.running[j];
                    let edited = spec.rate != self.specs[j - 1].rate;
                    let target = if edited {
                        // A config rate edit ends a command's hold (decision 9)
                        if spec.rate > 0.0 {
                            run = spec.rate;
                        }
                        spec.rate
                    } else {
                        curve.final_rate()
                    };
                    // Its rate against the wall clock at `at`, before and after: they
                    // differ when it moves under a parent running at another rate
                    let was = self.current.at(ClockId::from_index(j), at).1;
                    let parent_rate = parent.at(at).1;
                    let would = curve.rate_at(at) * parent_rate;
                    if parent_rate > 0.0 && (would - was).abs() > SAME_RATE * was.abs().max(1.0) {
                        curve.ease_to(at, was / parent_rate, 0.0);
                        curve.ease_to(at, target, transition);
                    } else if edited {
                        curve.ease_to(at, target, transition);
                    }
                    (curve, run, self.current.schedules.get(j))
                }
                None => (
                    RateCurve::hold(at, spec.rate),
                    if spec.rate > 0.0 { spec.rate } else { 1.0 },
                    None,
                ),
            };
            let followed = inputs.iter().any(|input| input.clock.index() == id);
            let was_live = old.is_some_and(|j| self.live[j]);
            let holds = specs.iter().any(|c| c.parent.index() == id);
            if was_live && !followed && holds {
                live_dropped.push(Arc::clone(&spec.name));
            }
            live.push(followed || (was_live && !holds));
            let mut curve = curve;
            curve.compact(now);
            let s_from = match before {
                Some(old) => old.at(at).0,
                // A new clock starts at its parent's time
                None => parent.at(at).0,
            };
            let schedule = Schedule::build(&curve, parent, at, s_from, before, now);
            schedules.push(schedule);
            curves.push(curve);
            running.push(run);
            carried.push(old);
        }
        Reconfigured {
            specs: specs.to_vec(),
            curves,
            running,
            carried,
            live,
            live_dropped,
            set: Arc::new(ClockSet {
                schedules,
                generation: self.generation + 1,
            }),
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
            generation: self.generation,
            set: Arc::clone(&self.current),
        };
        // Updates are serialized: each install is committed or rolled back before the next
        debug_assert!(self.saved.is_none(), "an install waits for the last swap");
        self.saved = Some(saved);
        self.generation = set.generation;
        self.publish(set);
        let mut swap_inputs = Vec::with_capacity(inputs.len());
        swap_inputs.extend_from_slice(inputs);
        ClockSwap {
            generation: self.generation,
            parents: std::iter::once(ClockId::ROOT)
                .chain(self.specs.iter().map(|s| s.parent))
                .collect(),
            live: self
                .live
                .iter()
                .map(|&l| l.then_some(Live::FRESH))
                .collect(),
            carried,
            inputs: swap_inputs,
        }
    }

    /// The show took the clocks last installed: forget the ones they replaced, and let
    /// commands through.
    pub(crate) fn commit(&mut self) {
        self.saved = None;
        self.hold = false;
    }

    /// Hold rate commands (`hold`) until the update in flight is swapped in or given up:
    /// set when its check kept a moved node running on another clock.
    pub(crate) fn hold_commands(&mut self, hold: bool) {
        self.hold = hold;
    }

    /// Whether rate commands wait for the update in flight.
    pub(crate) fn holding(&self) -> bool {
        self.hold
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
        self.hold = false;
        let Some(saved) = self.saved.take() else {
            return;
        };
        self.specs = saved.specs;
        self.curves = saved.curves;
        self.running = saved.running;
        self.live = saved.live;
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

/// How far apart two rates against the wall clock may be and count as the same: equal but
/// for the rounding of a product of nested rates (0.5 x 2 against 1, say). Relative to the
/// rate, or to 1 below 1.
pub(crate) const SAME_RATE: f64 = 4.0 * f64::EPSILON;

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
        let parent = &schedules[spec.parent.index()];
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
            .field("now", &self.now)
            .finish_non_exhaustive()
    }
}

impl Default for ShowClocks {
    /// The root clock alone.
    fn default() -> Self {
        ClockControl::new(&[], &[]).1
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
        self.t = t;
        self.now.clear();
        for clock in 0..self.current.len().min(self.now.capacity()) {
            let id = ClockId::from_index(clock);
            let scheduled = self.current.at(id, t);
            let now = match self.live.get_mut(clock).and_then(Option::as_mut) {
                None => scheduled,
                Some(live) => {
                    // Parents come first, so the parent's time at this tick is known
                    let parent = self.parents[clock].index();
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

    /// Take a plan update's clocks, at the swap: its tables, and the newest schedules of its
    /// generation (published before the swap was sent). A kept clock whose time was
    /// integrated here keeps it: its state carries over, re-anchored on its new parent's
    /// time at the last tick, and stops reading an input the update removed. `swap` is left
    /// holding the old tables. Allocates and frees nothing.
    pub(crate) fn swap(&mut self, swap: &mut ClockSwap) {
        std::mem::swap(&mut self.parents, &mut swap.parents);
        std::mem::swap(&mut self.live, &mut swap.live);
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
        // `swap.live` now holds the old states
        for (new, old) in swap.carried.iter().enumerate() {
            let Some(old) = *old else { continue };
            let Some(Some(was)) = swap.live.get(old) else {
                continue;
            };
            let parent = self.parents.get(new).copied().unwrap_or(ClockId::ROOT);
            // A live clock holds no clocks, so its parent's time is its schedule's
            let (parent_s, parent_rate) = self.current.at(parent, self.t);
            // Its last rate against the wall clock, now relative to the new parent (the old
            // parents and this tick's table are still the old plan's)
            let old_parent = swap.parents.get(old).map_or(0, |p| p.index());
            let old_rate = if old_parent == 0 {
                1.0
            } else {
                self.now.get(old_parent).map_or(1.0, |n| n.1)
            };
            let rel = if parent_rate > 0.0 {
                was.rel * old_rate / parent_rate
            } else {
                was.rel
            };
            let followed = swap.inputs.iter().any(|i| i.clock.index() == new);
            if let Some(Some(fresh)) = self.live.get_mut(new) {
                *fresh = Live {
                    fed: if followed { was.fed } else { None },
                    rel,
                    parent_s,
                    ..*was
                };
            }
        }
    }

    /// `clock`'s show time at the last tick, from this tick's table (the plan running
    /// before a swap): the root's is the wall time. `None` before the first tick.
    pub(crate) fn time_at_last_tick(&self, clock: ClockId) -> Option<f64> {
        if self.now.is_empty() {
            return None;
        }
        if clock.is_root() {
            return Some(self.t);
        }
        self.now.get(clock.index()).map(|n| n.0)
    }

    /// `clock`'s show time at the last tick's wall time as the clocks taken at a swap give
    /// it: a clock integrated here that carried its time, that time; else its schedule's.
    pub(crate) fn time_after_swap(&self, clock: ClockId) -> f64 {
        match self.live.get(clock.index()) {
            Some(Some(live)) if live.started => live.s,
            _ => self.current.at(clock, self.t).0,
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

    /// (show time, rate) of `clock` at this tick; `None` for the root or a clock not in
    /// the table.
    pub(crate) fn get(&self, clock: ClockId) -> Option<(f64, f64)> {
        if clock.is_root() {
            return None;
        }
        self.now.get(clock.index()).copied()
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

    fn spec(name: &str, parent: u32, rate: f64) -> ClockSpec {
        ClockSpec {
            name: name.into(),
            parent: ClockId(parent),
            rate,
        }
    }

    fn input(clock: u32) -> ClockInput {
        ClockInput {
            clock: ClockId(clock),
            node: "n".into(),
            port: "out".into(),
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
        let deep: Vec<ClockSpec> = (0..=MAX_DEPTH as u32)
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
        let (mut control, mut show) = ClockControl::new(&[spec("a", 0, 0.0)], &[]);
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
        let (mut control, mut show) = ClockControl::new(&[spec("a", 0, 1.0)], &[]);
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
        let (mut control, mut show) =
            ClockControl::new(&[spec("a", 0, 1.0), spec("b", 1, 0.5)], &[]);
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
        let (mut control, mut show) =
            ClockControl::new(&[spec("a", 0, 1.0), spec("b", 1, 0.5)], &[]);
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
        let (_, mut show) = ClockControl::new(&[spec("live", 0, 0.5)], &[input(1)]);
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

    fn tick(show: &mut ShowClocks, t: f64, clock: u32) -> (f64, f64) {
        show.begin_tick(t);
        show.get(ClockId(clock)).unwrap()
    }

    #[test]
    fn test_a_kept_live_clock_keeps_integrating_across_an_update() {
        let (mut control, mut show) = ClockControl::new(&[spec("live", 0, 1.0)], &[input(1)]);
        assert_eq!(tick(&mut show, 1.0, 1), (1.0, 1.0));
        show.feed(ClockId(1), Some(2.0));
        assert_eq!(tick(&mut show, 2.0, 1), (2.5, 2.0));
        // An unrelated clock is added: `live` keeps its integrated time and its input
        let specs = [spec("live", 0, 1.0), spec("other", 0, 1.0)];
        reload(&mut control, &mut show, &specs, &[input(1)], 0.0, 2.0);
        assert_eq!(tick(&mut show, 3.0, 1), (4.5, 2.0));
    }

    #[test]
    fn test_a_kept_live_clock_moved_under_another_parent_keeps_its_time() {
        // `live` runs on the root at 1 while `a` runs at 2; then `live` moves inside `a`
        let specs = [spec("a", 0, 2.0), spec("live", 0, 1.0)];
        let (mut control, mut show) = ClockControl::new(&specs, &[input(2)]);
        for t in 1..=10 {
            tick(&mut show, f64::from(t), 2);
        }
        assert_eq!(show.get(ClockId(2)), Some((10.0, 1.0)));
        let moved = [spec("a", 0, 2.0), spec("live", 1, 1.0)];
        reload(&mut control, &mut show, &moved, &[input(2)], 0.0, 10.0);
        // Re-anchored on `a` at the swap (20), not the root's 10: no jump. The trapezoid
        // takes the wall rate from 1 to 2 over that second
        assert_eq!(tick(&mut show, 11.0, 2), (11.5, 2.0));
        assert_eq!(tick(&mut show, 12.0, 2), (13.5, 2.0));
    }

    #[test]
    fn test_a_clock_whose_live_input_is_removed_keeps_its_integrated_time() {
        let (mut control, mut show) = ClockControl::new(&[spec("live", 0, 1.0)], &[input(1)]);
        tick(&mut show, 1.0, 1);
        show.feed(ClockId(1), Some(3.0));
        assert_eq!(tick(&mut show, 2.0, 1), (3.0, 3.0));
        assert_eq!(tick(&mut show, 3.0, 1), (6.0, 3.0));
        // The `connect` goes: the clock carries on from 6 at its schedule's rate, not from
        // its schedule's time (3)
        reload(
            &mut control,
            &mut show,
            &[spec("live", 0, 1.0)],
            &[],
            0.0,
            3.0,
        );
        assert!(control.is_live(ClockId(1)));
        assert_eq!(tick(&mut show, 4.0, 1), (8.0, 1.0));
        assert_eq!(tick(&mut show, 5.0, 1), (9.0, 1.0));
        // Unless the update puts a clock inside it: then it goes back to its schedule
        let holding = [spec("live", 0, 1.0), spec("inner", 1, 1.0)];
        let dropped = reload(&mut control, &mut show, &holding, &[], 0.0, 5.0);
        assert_eq!(dropped, vec![Arc::<str>::from("live")]);
        assert!(!control.is_live(ClockId(1)));
        assert_eq!(tick(&mut show, 6.0, 1), (6.0, 1.0));
    }

    #[test]
    fn test_a_scheduled_clock_that_starts_following_a_live_input_starts_from_its_time() {
        let (mut control, mut show) = ClockControl::new(&[spec("a", 0, 0.5)], &[]);
        assert_eq!(tick(&mut show, 4.0, 1), (2.0, 0.5));
        reload(
            &mut control,
            &mut show,
            &[spec("a", 0, 0.5)],
            &[input(1)],
            0.0,
            4.0,
        );
        assert_eq!(tick(&mut show, 5.0, 1), (2.5, 0.5));
        show.feed(ClockId(1), Some(1.0));
        assert_eq!(tick(&mut show, 6.0, 1), (3.25, 1.0));
    }

    #[test]
    fn test_the_show_side_of_an_update_allocates_nothing() {
        let (mut control, mut show) = ClockControl::new(&[spec("live", 0, 1.0)], &[input(1)]);
        tick(&mut show, 1.0, 1);
        let specs = [spec("a", 0, 2.0), spec("live", 1, 1.0), spec("b", 0, 0.5)];
        let next = control.reconfigure(&specs, &[input(2)], 1.0, 1.0, 1.0);
        let mut swap = control.install(next, &[input(2)]);
        let calls = rasl_graph::testing::alloc::allocations(|| show.swap(&mut swap));
        assert_eq!(calls, 0);
    }

    #[test]
    fn test_a_clock_moved_under_a_parent_at_another_rate_eases_to_its_new_rate() {
        // `c` runs inside `a` (2x), so at 2 against the wall; moved inside `b` (1x)
        let specs = [spec("a", 0, 2.0), spec("b", 0, 1.0), spec("c", 1, 1.0)];
        let (mut control, mut show) = ClockControl::new(&specs, &[]);
        assert_eq!(tick(&mut show, 10.0, 3), (20.0, 2.0));
        let moved = [spec("a", 0, 2.0), spec("b", 0, 1.0), spec("c", 2, 1.0)];
        reload(&mut control, &mut show, &moved, &[], 2.0, 10.0);
        let set = control.current();
        // Same time and rate at the swap, easing to 1x over the transition
        assert_eq!(set.at(ClockId(3), 10.0), (20.0, 2.0));
        let (s, rate) = set.at(ClockId(3), 11.0);
        assert!((rate - 1.5).abs() < 1e-12, "{rate}");
        assert!(s > 21.0 && s < 22.0, "{s}");
        assert!((set.at(ClockId(3), 12.0).1 - 1.0).abs() < 1e-12);
        assert!(!set.holds_from(ClockId(3), 11.0));
        assert!(set.holds_from(ClockId(3), 12.0));
        // With no transition the rate steps, the time still continuous
        let (mut control, mut show) = ClockControl::new(&specs, &[]);
        tick(&mut show, 10.0, 3);
        reload(&mut control, &mut show, &moved, &[], 0.0, 10.0);
        assert_eq!(tick(&mut show, 11.0, 3), (21.0, 1.0));
    }

    #[test]
    fn test_a_config_rate_edit_after_a_stop_runs_the_clock_again() {
        // Decision 9 to the letter: the edit ends the stop's hold, easing from 0
        let (mut control, mut show) = ClockControl::new(&[spec("a", 0, 1.0)], &[]);
        let a = ClockId(1);
        control.command(a, ClockCommand::Stop { seconds: 0.0 }, 1.0);
        assert_eq!(tick(&mut show, 5.0, 1), (1.0, 0.0));
        reload(&mut control, &mut show, &[spec("a", 0, 2.0)], &[], 0.0, 5.0);
        assert_eq!(tick(&mut show, 6.0, 1), (3.0, 2.0));
        // An update that leaves the rate alone keeps a stop
        control.command(a, ClockCommand::Stop { seconds: 0.0 }, 6.0);
        let specs = [spec("a", 0, 2.0), spec("b", 0, 1.0)];
        reload(&mut control, &mut show, &specs, &[], 0.0, 7.0);
        assert_eq!(tick(&mut show, 8.0, 1), (3.0, 0.0));
    }

    #[test]
    fn test_a_rebase_reads_a_kept_live_clocks_integrated_time_not_its_schedule() {
        let (mut control, mut show) = ClockControl::new(&[spec("live", 0, 1.0)], &[input(1)]);
        tick(&mut show, 1.0, 1);
        show.feed(ClockId(1), Some(3.0));
        tick(&mut show, 2.0, 1);
        assert_eq!(tick(&mut show, 3.0, 1), (6.0, 3.0));
        assert_eq!(show.time_at_last_tick(ClockId::ROOT), Some(3.0));
        let specs = [spec("live", 0, 1.0), spec("other", 0, 0.5)];
        let next = control.reconfigure(&specs, &[input(1)], 0.0, 3.0, 3.0);
        let mut swap = control.install(next, &[input(1)]);
        let calls = rasl_graph::testing::alloc::allocations(|| {
            assert_eq!(show.time_at_last_tick(ClockId(1)), Some(6.0));
            show.swap(&mut swap);
            // The integrated 6, not the schedule's 3; a scheduled clock from its schedule
            assert_eq!(show.time_after_swap(ClockId(1)), 6.0);
            assert_eq!(show.time_after_swap(ClockId(2)), 3.0);
        });
        assert_eq!(calls, 0);
    }

    #[test]
    fn test_at_the_end_of_a_run_the_clocks_are_the_ones_the_show_stopped_on() {
        let specs = [spec("b", 0, 1.0), spec("a", 0, 0.5)];
        // The show never took the swap (it failed with the swap in its queue): back
        let (mut control, show) = ClockControl::new(&[spec("a", 0, 1.0)], &[]);
        let next = control.reconfigure(&specs, &[], 0.0, 1.0, 1.0);
        let _lost = control.install(next, &[]);
        control.hold_commands(true);
        control.settle(show.generation());
        assert_eq!(control.id("b"), None);
        assert!(!control.holding());
        // It took it: kept
        let (mut control, mut show) = ClockControl::new(&[spec("a", 0, 1.0)], &[]);
        let next = control.reconfigure(&specs, &[], 0.0, 1.0, 1.0);
        let mut swap = control.install(next, &[]);
        show.swap(&mut swap);
        control.settle(show.generation());
        assert_eq!(control.id("b"), Some(ClockId(1)));
        assert_eq!(control.current().generation, show.generation());
    }

    #[test]
    fn test_clocks_installed_but_never_swapped_in_are_rolled_back() {
        let (mut control, mut show) = ClockControl::new(&[spec("a", 0, 1.0)], &[]);
        tick(&mut show, 1.0, 1);
        let specs = [spec("b", 0, 1.0), spec("a", 0, 0.5)];
        let next = control.reconfigure(&specs, &[], 0.0, 1.0, 1.0);
        let swap = control.install(next, &[]);
        // Meanwhile the show runs the old clocks, which is what the runtime reports
        assert_eq!(control.shown().generation, 0);
        assert_eq!(control.id("b"), Some(ClockId(1)));
        drop(swap);
        control.rollback();
        assert_eq!(control.id("b"), None);
        assert_eq!(control.current().generation, 0);
        // Commands reach the clocks the show runs
        control.command(ClockId(1), ClockCommand::Stop { seconds: 0.0 }, 2.0);
        assert_eq!(tick(&mut show, 3.0, 1), (2.0, 0.0));
    }
}
