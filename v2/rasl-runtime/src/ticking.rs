//! Ticking a runtime by hand at given times, with no scheduler: for tests and for the parity
//! tracer. A port of `tests/runtime/ticking.py`.

use rasl_graph::TickContext;

use crate::runtime::{Runtime, RuntimeError};

/// Runs a runtime's ticks one at a time, at times the caller gives.
#[derive(Debug)]
pub struct Ticker<'a> {
    /// The runtime ticked.
    pub runtime: &'a mut Runtime,
    base: f64,
    n: u64,
    last: Option<f64>,
}

/// A tick time that is not after the previous one.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("tick at {at} s is not after the previous one at {previous} s")]
pub struct TickOrderError {
    /// The time asked for.
    pub at: f64,
    /// The previous tick's.
    pub previous: f64,
}

impl<'a> Ticker<'a> {
    /// Start `runtime`'s nodes and tick it by hand. Call [`Ticker::finish`] when done.
    ///
    /// # Errors
    /// If a node fails to start.
    pub async fn start(runtime: &'a mut Runtime) -> Result<Self, RuntimeError> {
        runtime.start_nodes().await?;
        let base = runtime.clock().now();
        Ok(Self {
            runtime,
            base,
            n: 0,
            last: None,
        })
    }

    /// One tick at `at` seconds, pulling every rate driver of the plan.
    ///
    /// `at` increases strictly from tick to tick (the first may be 0). The tick's wall time
    /// is a fixed base plus `at`; before the first tick every node's last run is set to that
    /// tick's time, so each node's dt is `at` minus its previous run (0 on the first tick).
    ///
    /// # Errors
    /// If `at` is not after the previous tick's.
    pub async fn tick(&mut self, at: f64) -> Result<(), TickOrderError> {
        if let Some(previous) = self.last {
            if at <= previous {
                return Err(TickOrderError { at, previous });
            }
        }
        let wall_time = self.base + at;
        if self.last.is_none() {
            for runtime in self.runtime.nodes_mut().values_mut() {
                runtime.last_invoke_time = wall_time;
            }
        }
        let dt = self.last.map_or(0.0, |last| at - last);
        let tick = TickContext {
            tick: self.n,
            t: at,
            dt,
            wall_time,
        };
        let drivers: Vec<String> = self
            .runtime
            .rate_drivers()
            .iter()
            .map(|(d, _)| d.clone())
            .collect();
        self.runtime.tick(&tick, &drivers).await;
        self.n += 1;
        self.last = Some(at);
        Ok(())
    }

    /// Stop every node and close every resource.
    pub async fn finish(self) {
        self.runtime.stop_nodes().await;
    }
}
