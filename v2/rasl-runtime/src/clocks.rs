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
//! A command takes effect from a wall time a little ahead of now ([`ClockControl::lead`]),
//! so the show normally holds the new schedule before it starts and show time stays
//! continuous; a show that takes it late (past the lead) jumps by the rate difference over
//! the lateness. Inline (one task) the lead is 0.

use std::collections::BTreeMap;
use std::sync::Arc;

use rasl_graph::mailbox::{mailbox, Bell, Mailbox, MailboxReader};
use rasl_graph::ClockId;
use rasl_signal::timewarp::{RateCurve, Schedule, MAX_DEPTH};

/// The most clocks one plan may declare (the root not counted).
pub const MAX_CLOCKS: usize = 255;

/// A clock a plan declares.
#[derive(Debug, Clone, PartialEq)]
pub struct ClockSpec {
    /// Its name, unique in the plan.
    pub name: Arc<str>,
    /// The clock it runs inside: [`ClockId::ROOT`] or a clock declared before it.
    pub parent: ClockId,
    /// Its rate relative to its parent when the plan starts: show seconds per parent
    /// second, 0 or more (0 starts it paused).
    pub rate: f64,
}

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

/// Every clock's schedule, by [`ClockId`] (index 0 is the root). Immutable once published.
#[derive(Debug)]
pub struct ClockSet {
    schedules: Vec<Schedule>,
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
    /// Ease the rate from where it is to the clock's configured rate over `seconds`.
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
        let set = Arc::new(build_all(specs, &curves, None, 0.0, 0.0));
        let (writer, reader) = mailbox(Arc::clone(&set), &Bell::immediate());
        let control = Self {
            specs: specs.to_vec(),
            curves,
            current: Arc::clone(&set),
            history: Vec::new(),
            writer,
            lead: 0.0,
        };
        let show = ShowClocks {
            reader,
            current: set,
            now: Vec::with_capacity(MAX_CLOCKS + 1),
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
            ClockCommand::Start { seconds } => (self.specs[id - 1].rate, seconds),
            ClockCommand::Stop { seconds } => (0.0, seconds),
        };
        let seconds = if seconds.is_finite() {
            seconds.max(0.0)
        } else {
            0.0
        };
        let rate = if rate.is_finite() { rate } else { return };
        self.curves[id].ease_to(at, rate, seconds);
        // The curves keep what the oldest schedule still in use needs
        for curve in &mut self.curves {
            curve.compact(now);
        }
        let set = build_all(&self.specs, &self.curves, Some(&self.current), at, now);
        self.publish(Arc::new(set));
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
/// `before`), rebuilt from there; pieces that ended by `keep_from` dropped.
fn build_all(
    specs: &[ClockSpec],
    curves: &[RateCurve],
    before: Option<&ClockSet>,
    from: f64,
    keep_from: f64,
) -> ClockSet {
    let mut schedules = vec![Schedule::Root];
    for (i, spec) in specs.iter().enumerate() {
        let parent = &schedules[usize::from(spec.parent.0)];
        let old = before.and_then(|b| b.schedules.get(i + 1));
        let s_from = match old {
            Some(old) => old.at(from).0,
            // A new clock starts at its parent's time
            None => parent.at(from).0,
        };
        let schedule = Schedule::build(&curves[i + 1], parent, from, s_from, old, keep_from);
        schedules.push(schedule);
    }
    ClockSet { schedules }
}

/// The show's clocks: the newest published set, and each clock's time at this tick.
pub(crate) struct ShowClocks {
    reader: MailboxReader<Arc<ClockSet>>,
    current: Arc<ClockSet>,
    /// (show time, rate) per clock at this tick; capacity for every clock a plan may have.
    now: Vec<(f64, f64)>,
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
        if fresh {
            // The control side keeps the old set until it sees it let go: not freed here
            self.current = Arc::clone(latest);
        }
        self.now.clear();
        for clock in 0..self.current.len().min(self.now.capacity()) {
            let id = ClockId(u16::try_from(clock).unwrap_or(u16::MAX));
            self.now.push(self.current.at(id, t));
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
            control.command(a, ClockCommand::SetRate { rate: 1.0, seconds: 0.5 }, at);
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
}
