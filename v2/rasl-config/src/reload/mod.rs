//! Applying: a change to the config's files, taken to the running show and reported as
//! change events (Python's `rasl.config.reload` and `rasl.config.watch`). Moved here from
//! `rasl-app/src/reload.rs` and `session.rs`.
//!
//! ```text
//! file check (3a) / knobly's watch (3e)
//!   -> WatchThread::hand_over   SAVED; the load into the handoff slot
//!   -> ReloadTask::run          build (crate::build), diff (plan_update), send (RuntimeHandle)
//!   -> RunningWriter            RELOADED | RELOAD_FAILED; STATUS kept current
//!   -> Changes                  read by the server: status(), subscribe()
//! ```
//!
//! One writer per fact: the watch side writes the files version, the reload task the
//! running version and the running graph. Latest wins, nothing queues. A reload that fails,
//! or that the runtime refuses, changes nothing: the graph keeps running as it was. A
//! running show applies an update between two ticks with the new config's
//! `runtime { transition }`: a kept sink whose input changes crossfades, and a node that
//! takes new settings in place eases those that vary continuously ([`plan_update`]).

mod diff;
mod event;
mod file_check;
mod publisher;
mod task;

pub use diff::{plan_update, NextPlan};
pub use event::{ChangeEvent, ReloadEnd, ReloadProblem, RunningGraph, Status, UpdateSummary};
pub use file_check::{file_check, INTERVAL};
pub use publisher::{publisher, ChangeStream, Changes, FilesWriter, RunningWriter, EVENT_BACKLOG};
pub use task::{ReloadTask, Started, WatchThread};

use std::future::Future;
use std::pin::Pin;

use rasl_graph::handoff::handoff;
use rasl_graph::mailbox::Bell;
use rasl_runtime::RuntimeHandle;

/// Applying, assembled and not yet running: what the composition root wires.
pub struct Applying {
    /// The reader every consumer gets (the server, `/health`).
    pub changes: Changes,
    /// What the feed calls with each load: the file check in 3a, knobly's watch in 3e.
    pub watch: WatchThread,
    /// The reload task; the caller spawns it on its tokio runtime. Ends when `watch` is
    /// dropped and the last load is handled.
    pub reload: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
}

/// Assemble Applying for a config that started as `started`, building through
/// [`crate::build()`] and sending updates through `handle` (3b: an `Updater`, the only
/// sender). STATUS starts with `started`'s version as both the files and the running
/// version, and no reload. The slot between `watch` and `reload` is a
/// `rasl_graph::handoff` on `Bell::immediate()`: both ends are on the control side.
pub fn applying(started: Started, handle: RuntimeHandle) -> Applying {
    let status = Status {
        watching: Some(started.root.clone()),
        files: Some(started.version.clone()),
        running: started.version.clone(),
        last_reload: None,
        restart_changes: Vec::new(),
        graph: std::sync::Arc::clone(&started.graph),
    };
    let (files, running, changes) = publisher(status);
    let (slot, loads) = handoff(&Bell::immediate());
    let task = ReloadTask::new(started, handle, running);
    Applying {
        changes,
        watch: WatchThread::new(files, slot),
        reload: Box::pin(task.run(loads)),
    }
}
