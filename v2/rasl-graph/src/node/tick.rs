//! [`TickContext`]: timing for one pull. A port of `graph/node/tick.py`.

/// Timing for one pull.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TickContext {
    /// Ticks since the scheduler started.
    pub tick: u64,
    /// Seconds since the scheduler started.
    pub t: f64,
    /// Seconds since this node was last pulled.
    pub dt: f64,
    /// The monotonic clock at this tick, seconds.
    pub wall_time: f64,
}
