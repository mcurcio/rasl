//! The change events and STATUS: the system page's `ChangeEvent`, in Rust.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use rasl_graph::GraphView;
use rasl_runtime::{Generation, Rates, UpdateError, UpdateRefused};

/// What an update changed, as the runtime applied it: the one home of these lists is
/// rasl-runtime's report.
pub use rasl_runtime::UpdateSummary;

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
        /// What the update changed, as the runtime applied it (empty when no update was
        /// sent: nothing in the graph changed).
        update: Arc<UpdateSummary>,
        /// The update generation the show runs: the report's, or, when no update was sent,
        /// the one already running.
        generation: Generation,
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
    /// The restart set changed (empty again after a revert).
    NeedsRestart {
        /// The files whose load changed it.
        files: FilesVersion,
        /// `changed <block> <setting>`, as `settings::needs_restart` words them.
        changes: Arc<[String]>,
    },
    /// Every ease a plan update started has ended, and every running sink has shown the
    /// result: the lights show `running` at rest, but for live input and live clock
    /// commands. (Q1, option B; under option A it would read: "every ease the latest
    /// update started has ended, and every running sink has shown it".)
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
    /// The restart set: start-time settings changed since rasl started (the reload task keeps it).
    pub restart_changes: Vec<String>,
    /// The graph running and its rate drivers, for the web views and `/health`.
    pub graph: Arc<RunningGraph>,
    /// Whether the show has finished easing into `running`: false from its RELOADED, true
    /// from its SETTLED. True at start. Written only by the reload task (`RunningWriter`).
    pub settled: bool,
    // Unit 4 adds `overrides`: the clocks a live command holds, read from the runtime.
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
    /// The run ended, or the runtime was dropped, before the update was applied.
    #[error("the runtime stopped")]
    RuntimeStopped,
}

impl From<UpdateError> for ReloadProblem {
    /// A refusal is `Refused`; a run that ended first, or a dropped runtime, is
    /// `RuntimeStopped`.
    fn from(error: UpdateError) -> Self {
        match error {
            UpdateError::Refused(refused) => Self::Refused(refused),
            UpdateError::Stopped => Self::RuntimeStopped,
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
