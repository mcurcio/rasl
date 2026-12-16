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
}

/// The system's monotonic clock through tokio, so `tokio::time::pause` also pauses it.
#[derive(Debug, Clone, Copy)]
pub struct SystemClock {
    base: tokio::time::Instant,
}

impl SystemClock {
    /// A clock reading 0 now. Call inside a tokio runtime.
    pub fn new() -> Self {
        Self {
            base: tokio::time::Instant::now(),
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
        self.base.elapsed().as_secs_f64()
    }

    fn sleep_until(&self, deadline: f64) -> Sleep {
        let at = self.base + std::time::Duration::from_secs_f64(deadline.max(0.0));
        Box::pin(tokio::time::sleep_until(at))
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
