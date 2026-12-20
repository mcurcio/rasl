//! [`TickContext`]: timing for one pull. A port of `graph/node/tick.py`, plus the node's show
//! clock ([`ShowTime`]), which Python does not have.

/// A show clock: the root clock, or one a plan declares, by its index in the runtime's clock
/// table (a plan's `n`-th clock, from 0, is `ClockId(n + 1)`). No limit on how many: the
/// table is sized when a plan is installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct ClockId(pub u32);

impl ClockId {
    /// The root show clock, always equal to the wall clock (`tick.t`). Hidden: no graph owns
    /// it, and it takes no commands.
    pub const ROOT: Self = Self(0);

    /// The show's clock (the running graph's), the root's one child: a plan's first clock,
    /// named `""`.
    pub const SHOW: Self = Self(1);

    /// Whether this is the root clock.
    pub fn is_root(self) -> bool {
        self == Self::ROOT
    }

    /// Its index in a clock table (the root's is 0).
    pub fn index(self) -> usize {
        // A u32 always fits the usize of every target rasl builds for (32 bits or more)
        self.0 as usize
    }

    /// The clock at table index `index`.
    ///
    /// # Panics
    /// Past `u32::MAX` clocks, which no plan can hold (each clock is a graph in memory).
    pub fn from_index(index: usize) -> Self {
        Self(u32::try_from(index).expect("a clock table holds at most u32::MAX clocks"))
    }
}

/// A clock whose rate follows a node's output live (time model T7): the first value of
/// `node`'s output `port`, read each tick, is the clock's rate relative to its parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockInput {
    /// The clock.
    pub clock: ClockId,
    /// The node whose output drives it.
    pub node: std::sync::Arc<str>,
    /// That node's output port.
    pub port: std::sync::Arc<str>,
}

/// A graph's show clock, as a plan declares it (see `rasl_runtime::clocks`).
#[derive(Debug, Clone, PartialEq)]
pub struct ClockSpec {
    /// Its name, unique in the plan: its graph's path, `""` for the show (the running
    /// graph), a nested graph's path id (`left`, `left/inner`) for the others.
    pub name: std::sync::Arc<str>,
    /// The clock it runs inside: [`ClockId::ROOT`] for the show's, else its outer graph's,
    /// declared before it. A plan's `n`-th clock (from 0) is `ClockId(n + 1)`.
    pub parent: ClockId,
    /// Its rate relative to its parent when the plan starts: show seconds per parent
    /// second, 0 or more (0 starts it paused).
    pub rate: f64,
}

impl ClockSpec {
    /// The rate of a graph whose config sets none: its clock runs as its outer graph's.
    /// A clock at this rate with no live input, never commanded, inherits its parent's
    /// time bit for bit.
    pub const DEFAULT_RATE: f64 = 1.0;

    /// The show's clock at config rate `rate`: named `""`, inside the root.
    pub fn show(rate: f64) -> Self {
        Self {
            name: std::sync::Arc::from(""),
            parent: ClockId::ROOT,
            rate,
        }
    }
}

/// Per clock, by [`ClockId`] index (0 the root), of a plan with `count` clocks: whether one
/// of `inputs` drives it live. Linear.
pub fn followed_clocks(count: usize, inputs: &[ClockInput]) -> Vec<bool> {
    let mut followed = vec![false; count + 1];
    for input in inputs {
        if let Some(slot) = followed.get_mut(input.clock.index()) {
            *slot = true;
        }
    }
    followed
}

/// Per clock of `clocks` (parents first), by [`ClockId`] index (0 the root): whether its
/// time is integrated on the show (time model rules 2 and 3), so it and every node on it run
/// only forward. A clock is integrated when one of `inputs` drives it, when `was` says it
/// already was (a running show's record, by its index in `clocks` plus one: once
/// integrated, a clock stays so until it is removed or the show restarts; a plan alone knows
/// no history and passes `|_| false`), or when the clock it sits in is. The one home of this
/// rule: the plan's seekability and the runtime's clocks both read it. Linear.
pub fn integrated_clocks(
    clocks: &[ClockSpec],
    inputs: &[ClockInput],
    was: impl Fn(usize) -> bool,
) -> Vec<bool> {
    let mut integrated = followed_clocks(clocks.len(), inputs);
    // Parents come before the clocks they hold
    for (i, clock) in clocks.iter().enumerate() {
        let id = i + 1;
        let parent = integrated
            .get(clock.parent.index())
            .copied()
            .unwrap_or(false);
        integrated[id] |= parent || was(id);
    }
    integrated
}

/// A node's show clock at one pull: the time content (phase, motion, envelopes) follows. It
/// can run slower or faster than the wall clock, pause and ramp; transitions (fades, eases)
/// stay on the wall clock (`tick.t`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShowTime {
    /// Seconds of show time. On a clock whose chain inherits to the root (no clock from it
    /// up to the show's has had its rate set, by config or a command), `t == tick.t`, bit
    /// for bit.
    pub t: f64,
    /// Show seconds since this node was last pulled, never negative. On a clock whose chain
    /// inherits to the root, `dt == tick.dt`, bit for bit; on any other it is the
    /// difference of two show times.
    pub dt: f64,
    /// Show seconds per wall second at this tick, never negative (1 on a clock whose chain
    /// inherits to the root).
    pub rate: f64,
    /// The clock.
    pub clock: ClockId,
}

impl ShowTime {
    /// The show's clock while it runs as the wall clock (rate 1, never commanded): wall time
    /// `t`, `dt` since the node's last pull, as the executor stamps a node on it.
    pub const fn show(t: f64, dt: f64) -> Self {
        Self {
            t,
            dt,
            rate: 1.0,
            clock: ClockId::SHOW,
        }
    }
}

/// Timing for one pull.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TickContext {
    /// Ticks since the scheduler started.
    pub tick: u64,
    /// Seconds since the scheduler started: the wall clock, which never stretches.
    pub t: f64,
    /// Seconds since this node was last pulled; never negative (Python clamps it at 0).
    pub dt: f64,
    /// The runtime's monotonic clock at this tick, seconds ([`crate::NodeContext::now`]); the
    /// clock every frame is stamped on.
    pub wall_time: f64,
    /// The node's show clock at this tick. A node reads it for what should stretch, shrink
    /// or pause with its show; on a clock whose chain inherits to the root it equals `t`
    /// and `dt`.
    pub show: ShowTime,
}

impl TickContext {
    /// A tick on the show's clock running as the wall clock ([`ShowTime::show`]): `show`
    /// equals `t` and `dt`.
    pub const fn new(tick: u64, t: f64, dt: f64, wall_time: f64) -> Self {
        Self {
            tick,
            t,
            dt,
            wall_time,
            show: ShowTime::show(t, dt),
        }
    }

    /// This tick with the node's own wall `dt` and show time.
    pub fn for_node(&self, dt: f64, show: ShowTime) -> Self {
        Self { dt, show, ..*self }
    }
}
