//! What the web server reads: the runtime's published statistics and node states (through
//! its [`RuntimeHandle`]) and the config [`Session`]. A port of `rasl/app/server/state.py`.
//!
//! Every read is of a copy the runtime has published (the statistics' triple buffer, the
//! node ledger) or of the session; nothing here waits on the show thread or touches what a
//! tick touches.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use rasl_runtime::{NodeState, RuntimeHandle, Stats};

use super::health::{assess, HealthReport, Snapshot};
use crate::session::{Running, Session};

/// The server's state. Cheap to clone: every request gets a copy.
#[derive(Debug, Clone)]
pub struct AppState {
    handle: RuntimeHandle,
    session: Arc<Session>,
    started: Instant,
}

impl AppState {
    /// State for a server over the runtime `handle` steers, running the graph `session`
    /// describes. Its uptime counts from now.
    pub fn new(handle: RuntimeHandle, session: Arc<Session>) -> Self {
        Self {
            handle,
            session,
            started: Instant::now(),
        }
    }

    /// The graph running now (a config reload replaces it).
    pub fn running(&self) -> Arc<Running> {
        self.session.running()
    }

    /// The config's state while it runs: the graph running, and the reloads.
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// The statistics the show last published.
    pub fn stats(&self) -> Stats {
        self.handle.stats()
    }

    /// Seconds since the server was created.
    pub fn uptime_seconds(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    /// Judge the server's health now ([`super::health`]).
    ///
    /// The tick count and the last tick's time come from the statistics the show publishes
    /// (every 0.1 s while it ticks): the count
    /// of ticks run, and the latest moment a rate driver was pulled. The disabled and
    /// unstarted nodes are those the node ledger says are `disabled` or `start_failed`.
    pub fn health(&self) -> HealthReport {
        let stats = self.handle.stats();
        let mut disabled = BTreeSet::new();
        let mut unstarted = BTreeSet::new();
        for event in self.handle.node_states() {
            match event.state {
                NodeState::Disabled => {
                    disabled.insert(event.node.to_string());
                }
                NodeState::StartFailed => {
                    unstarted.insert(event.node.to_string());
                }
                _ => {}
            }
        }
        let running = self.running();
        assess(Snapshot {
            rates: &running.rates,
            tick_count: stats.timing.total_ticks,
            last_tick_at: stats
                .timing
                .sink_last_pull
                .values()
                .copied()
                .reduce(f64::max),
            run_started_at: self.handle.run_started_at(),
            disabled_nodes: disabled.into_iter().collect(),
            unstarted_nodes: unstarted.into_iter().collect(),
            last_reload: self.session.last_reload(),
            uptime_seconds: self.uptime_seconds(),
            now: self.handle.now(),
        })
    }
}
