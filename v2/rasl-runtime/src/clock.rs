//! The runtime's clock, injected so a run can go on simulated time ([`SimClock`]) as well as
//! on the system's monotonic clock ([`SystemClock`]).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

/// A sleep on a [`Clock`].
pub type Sleep = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// Monotonic seconds, and sleeping until a time.
pub trait Clock: Send + Sync + 'static {
    /// The current time, seconds.
    fn now(&self) -> f64;

    /// A future that finishes at `deadline` (at once if it has passed).
    fn sleep_until(&self, deadline: f64) -> Sleep;

    /// Whether this is the system's monotonic clock, read the same from any thread: the
    /// clock a show thread ([`crate::ShowMode::Thread`]) can time ticks on.
    fn realtime(&self) -> bool {
        false
    }
}

/// The system's monotonic clock: [`rasl_signal::monotonic`], the clock frames are stamped
/// on (Python's `time.monotonic()`), read through tokio so `tokio::time::pause` also pauses
/// it in tests.
///
/// tokio's timer fires on whole milliseconds, late by up to one. So a sleep ends
/// [`SystemClock::spin`] early on the timer and waits out the rest yielding to other tasks.
/// With the default spin a 60 Hz sink's ticks start about 0.05 ms late on average instead of
/// about 1.25 ms, for about 3% of a core instead of under 1% (`examples/jitter.rs`, one
/// shared 4-core container). The cost is per distinct tick time, so sinks at several rates
/// spin for each (bead rasl-t9q). A spin of zero sleeps on the timer alone.
#[derive(Debug, Clone, Copy)]
pub struct SystemClock {
    base: tokio::time::Instant,
    /// [`rasl_signal::monotonic`] at `base`.
    base_reading: f64,
    spin: std::time::Duration,
}

impl SystemClock {
    /// How long before a deadline the timer hands over to yielding, by default.
    pub const DEFAULT_SPIN: std::time::Duration = std::time::Duration::from_micros(1500);

    /// The clock. Call inside a tokio runtime.
    pub fn new() -> Self {
        Self::with_spin(Self::DEFAULT_SPIN)
    }

    /// A clock whose sleeps yield for their last `spin` instead of trusting the timer.
    pub fn with_spin(spin: std::time::Duration) -> Self {
        Self {
            base: tokio::time::Instant::now(),
            base_reading: rasl_signal::monotonic(),
            spin,
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> f64 {
        self.base_reading + self.base.elapsed().as_secs_f64()
    }

    fn realtime(&self) -> bool {
        true
    }

    fn sleep_until(&self, deadline: f64) -> Sleep {
        let at =
            self.base + std::time::Duration::from_secs_f64((deadline - self.base_reading).max(0.0));
        let spin = self.spin;
        Box::pin(async move {
            if spin.is_zero() {
                return tokio::time::sleep_until(at).await;
            }
            if let Some(early) = at.checked_sub(spin) {
                tokio::time::sleep_until(early).await;
            }
            let mut before = tokio::time::Instant::now();
            while before < at {
                tokio::task::yield_now().await;
                let now = tokio::time::Instant::now();
                if now == before {
                    // A paused clock (tokio's test time) moves only by sleeping
                    return tokio::time::sleep_until(at).await;
                }
                before = now;
            }
        })
    }
}

/// Simulated time: it moves only when something sleeps (to the sleep's deadline) or calls
/// [`SimClock::advance`], so a run is the same every time and takes no wall time. A node's
/// "work" in a test is an `advance`.
#[derive(Debug, Clone, Default)]
pub struct SimClock {
    now: Arc<Mutex<f64>>,
}

impl SimClock {
    /// A clock at 0.
    pub fn new() -> Self {
        Self::default()
    }

    /// Move time on by `seconds`.
    pub fn advance(&self, seconds: f64) {
        *self.now.lock().expect("clock lock") += seconds;
    }

    /// Set the time, if it is later than now.
    pub fn set(&self, at: f64) {
        let mut now = self.now.lock().expect("clock lock");
        if at > *now {
            *now = at;
        }
    }
}

impl Clock for SimClock {
    fn now(&self) -> f64 {
        *self.now.lock().expect("clock lock")
    }

    fn sleep_until(&self, deadline: f64) -> Sleep {
        let clock = self.clone();
        Box::pin(async move {
            // Let every other ready task run first, as a real sleep would
            tokio::task::yield_now().await;
            clock.set(deadline);
        })
    }
}
