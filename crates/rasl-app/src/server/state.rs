//! What the web server reads: the runtime's published statistics, node states, node events
//! and clocks (through its [`RuntimeHandle`], which also takes clock commands) and the config
//! reload's STATUS and events ([`Changes`]), and the editor's preview service
//! ([`PreviewService`], off the show). A port of
//! `rasl/app/server/state.py`.
//!
//! Every read is of a copy the runtime has published (the statistics' triple buffer, the
//! node ledger) or of STATUS; nothing here waits on the show thread or touches what a tick
//! touches.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use rasl_config::edit::Authoring;
use rasl_config::reload::{Changes, RunningGraph};
use rasl_preview::PreviewService;
use rasl_runtime::{NodeState, RuntimeHandle, Stats};

use super::health::{assess, HealthReport, Snapshot};

/// The server's state. Cheap to clone: every request gets a copy.
#[derive(Debug, Clone)]
pub struct AppState {
    handle: RuntimeHandle,
    changes: Changes,
    authoring: Option<Authoring>,
    preview: Option<Previews>,
    started: Instant,
}

/// The preview service, shared by every request.
#[derive(Clone)]
struct Previews(Arc<PreviewService>);

impl std::fmt::Debug for Previews {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PreviewService")
    }
}

impl AppState {
    /// State for a server over the runtime `handle` steers, running the graph `changes`
    /// reports. Its uptime counts from now.
    pub fn new(handle: RuntimeHandle, changes: Changes) -> Self {
        Self {
            handle,
            changes,
            authoring: None,
            preview: None,
            started: Instant::now(),
        }
    }

    /// The same state, editing the watched config through `authoring` (the editor's
    /// mutations save through it); without it, nothing is editable (`--no-watch`).
    #[must_use]
    pub fn with_authoring(mut self, authoring: Authoring) -> Self {
        self.authoring = Some(authoring);
        self
    }

    /// The same state, previewing the watched config's outputs through `service`
    /// (`previewFrames`); without it, a preview is refused as edits are (`--no-watch`).
    #[must_use]
    pub fn with_preview(mut self, service: Arc<PreviewService>) -> Self {
        self.preview = Some(Previews(service));
        self
    }

    /// The preview service, or `None` when the config is not watched or the service did not
    /// start.
    pub fn preview(&self) -> Option<&PreviewService> {
        self.preview.as_ref().map(|p| &*p.0)
    }

    /// The edits of the watched config, or `None` when the config is not watched.
    pub fn authoring(&self) -> Option<&Authoring> {
        self.authoring.as_ref()
    }

    /// The graph running now (a config reload replaces it): STATUS's.
    pub fn running(&self) -> Arc<RunningGraph> {
        Arc::clone(&self.changes.status().graph)
    }

    /// The config reload's STATUS and events.
    pub fn changes(&self) -> &Changes {
        &self.changes
    }

    /// The runtime: its clocks, clock commands and node events, which the server passes on
    /// as they are.
    pub fn runtime(&self) -> &RuntimeHandle {
        &self.handle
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
        let status = self.changes.status();
        assess(Snapshot {
            rates: &status.graph.rates,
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
            last_reload: status.last_reload.clone(),
            uptime_seconds: self.uptime_seconds(),
            now: self.handle.now(),
        })
    }
}
