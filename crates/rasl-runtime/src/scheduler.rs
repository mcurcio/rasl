//! The scheduler's state: when ticks happen. A port of `runtime/scheduler.py`; its loop is
//! [`crate::Runtime`]'s, which owns what a tick does.
//!
//! Sinks drive the rates: each rate driver is due at `t0 + n / hz`, and drivers due at the
//! same instant share a tick. A driver that falls more than one period behind jumps to its
//! next due time; missed ticks are not replayed. Nothing wakes it early but a wake (a plan
//! update or a stop).

use std::sync::Arc;

use tokio::sync::Notify;

use crate::clock::Clock;

/// When the scheduler started and last ticked.
#[derive(Debug, Clone, Default)]
pub struct Scheduler {
    /// The instant every rate driver counts from, on the runtime's clock.
    pub t0: f64,
    /// Ticks run since the runtime started.
    pub tick_count: u64,
    /// When the current run began, or 0 before the first one.
    pub run_started_at: f64,
    /// When the last tick finished, or `None` if none has.
    pub last_tick_at: Option<f64>,
}

impl Scheduler {
    /// Start counting time at `now`.
    pub fn start(&mut self, now: f64) {
        self.t0 = now;
        self.tick_count = 0;
        self.run_started_at = 0.0;
        self.last_tick_at = None;
    }
}

/// Sleep until `target` on `clock`, or until `wake` is notified and `should_stop` says so.
/// Returns false if the time had already passed and nothing was awaited.
pub(crate) async fn sleep_until(
    clock: &Arc<dyn Clock>,
    wake: &Notify,
    target: f64,
    should_stop: impl Fn() -> bool,
) -> bool {
    let mut now = clock.now();
    if now >= target {
        return false;
    }
    while now < target && !should_stop() {
        tokio::select! {
            () = clock.sleep_until(target) => {}
            () = wake.notified() => {}
        }
        now = clock.now();
    }
    true
}
