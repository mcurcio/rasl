//! The change events and STATUS: the system page's `ChangeEvent`, in Rust.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use rasl_graph::GraphView;
use rasl_runtime::{PlanUpdate, Rates, UpdateRefused};

use crate::error::ConfigError;
use crate::load::{FilesVersion, ReadError};

/// One step of a change, as every subscriber sees it. `Status` comes first on every
/// subscription, again after a subscriber falls behind, and when the root file becomes
/// unreadable (STATUS `files` becomes `None`, which no other event says before that load's
/// `ReloadFailed`); the rest in the order they happened.
#[derive(Debug, Clone, PartialEq)]
pub enum ChangeEvent {
    /// The whole current picture.
    Status(Arc<Status>),
    /// A load of new files (knobly's watch). Also for files that do not build.
    Saved {
        /// Their version.
        files: FilesVersion,
    },
    /// The show now runs `running` (also when nothing in the graph changed).
    Reloaded {
        /// The version now running.
        running: FilesVersion,
        /// What the update changed.
        update: Arc<UpdateSummary>,
    },
    /// The files did not build, or the runtime refused the update; the show runs `running`.
    ReloadFailed {
        /// The files that failed; `None` when the root file could not be read.
        files: Option<FilesVersion>,
        /// The version still running.
        running: FilesVersion,
        /// Why.
        problem: Arc<ReloadProblem>,
    },
    /// A version replaced in the handoff slot before the reload task took it (or handed
    /// over after the reload task ended): it is never applied. Sent before the newer
    /// load's own events.
    Superseded {
        /// The version never applied.
        files: FilesVersion,
    },
    /// Slice 3d. The restart set changed (empty again after a revert).
    NeedsRestart {
        /// The files whose load changed it.
        files: FilesVersion,
        /// `changed <block> <setting>`, as `settings::needs_restart` words them.
        changes: Arc<[String]>,
    },
    /// Slice 3c. Every ease the latest update started has finished.
    Settled {
        /// The version running, the newest the reload task sent.
        running: FilesVersion,
    },
}

/// The whole current picture: a copy of facts each kept by its one writer.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    /// The root file the reload task follows; `None` when rasl runs with `--no-watch`
    /// (then a subscription yields nothing: [`crate::reload::Changes::fixed`]), or once the
    /// config's watch stopped on a fault (written then by the watch side, `FilesWriter`).
    pub watching: Option<PathBuf>,
    /// The files version last loaded; `None` when the root file could not be read. Written
    /// only by the watch side (`FilesWriter`).
    pub files: Option<FilesVersion>,
    /// The files version the show runs.
    pub running: FilesVersion,
    /// How the last reload ended; `None` until one is attempted.
    pub last_reload: Option<ReloadEnd>,
    /// The restart set: start-time settings changed since rasl started (3d fills it).
    pub restart_changes: Vec<String>,
    /// The graph running and its rate drivers, for the web views and `/health`.
    pub graph: Arc<RunningGraph>,
    // 3c adds `settled` (with the settle reply that makes it true); unit 4 adds `overrides`:
    // the clocks a live command holds, read from the runtime.
}

/// How one reload attempt ended.
#[derive(Debug, Clone, PartialEq)]
pub struct ReloadEnd {
    /// When.
    pub at: SystemTime,
    /// Why it failed; `None` when it succeeded.
    pub problem: Option<Arc<ReloadProblem>>,
}

/// Why a reload changed nothing.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ReloadProblem {
    /// The root file could not be read.
    #[error(transparent)]
    Unreadable(#[from] ReadError),
    /// A problem in the files, placed where it is written.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// The runtime refused the update.
    #[error(transparent)]
    Refused(#[from] UpdateRefused),
    /// 3a only (deleted in 3b, when the updater is the only sender): another update was
    /// still being applied.
    #[error("an earlier update is still being applied")]
    Busy,
    /// The run stopped before the update was applied.
    #[error("the runtime stopped")]
    RuntimeStopped,
}

/// What an update changed, by node id (the system page's `UpdateSummary`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UpdateSummary {
    /// Nodes started new.
    pub added: Vec<Arc<str>>,
    /// Nodes stopped.
    pub removed: Vec<Arc<str>>,
    /// Nodes stopped and started new.
    pub restarted: Vec<Arc<str>>,
    /// Nodes that took new settings while running. 3a: every node whose settings changed;
    /// 3b: only those the runtime's report says it updated in place (the rest are
    /// `restarted`).
    pub updated_in_place: Vec<Arc<str>>,
    /// Nodes whose incoming connections alone changed.
    pub rerouted: Vec<Arc<str>>,
    /// The fade the update used, in seconds (`runtime { transition }`).
    pub fade_seconds: f64,
}

impl UpdateSummary {
    /// The summary of `update` as sent (3a). Replaced in 3b by the runtime's report.
    pub fn of(update: &PlanUpdate) -> Self {
        Self {
            added: update.added.clone(),
            removed: update.removed.clone(),
            restarted: update.restarted.clone(),
            updated_in_place: update.updated.iter().map(|u| Arc::clone(&u.id)).collect(),
            rerouted: update.rerouted.clone(),
            fade_seconds: update.transition,
        }
    }
}

/// The graph the show runs, as the web views read it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunningGraph {
    /// Its structure.
    pub graph: GraphView,
    /// Its rate drivers and their rates in Hz.
    pub rates: Rates,
}
