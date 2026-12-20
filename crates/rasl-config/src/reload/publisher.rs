//! The publisher: STATUS and the event stream. Replaces `rasl-app`'s `Session`.
//!
//! Every write updates STATUS and sends its event under one lock, and a subscription takes
//! STATUS and its receiver under the same lock, so a subscriber sees STATUS, then every
//! later event, none twice. Prior art: publish-subscribe with a snapshot on subscribe
//! (`tokio::sync::broadcast` for the events, a copy of STATUS for the snapshot).
//!
//! A control-side lock: no show-thread or preview-worker code touches the publisher.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use rasl_runtime::Generation;
use tokio::sync::broadcast;

use crate::load::FilesVersion;
use crate::reload::event::{
    ChangeEvent, ReloadEnd, ReloadProblem, RunningGraph, Status, UpdateSummary,
};

/// Events a subscriber may fall behind by before it is given STATUS again.
pub const EVENT_BACKLOG: usize = 64;

struct State {
    status: Arc<Status>,
    /// `None` once both writers are gone (or for [`Changes::fixed`], which never had one).
    events: Option<broadcast::Sender<ChangeEvent>>,
    /// Writers still alive.
    writers: usize,
}

struct Inner {
    state: Mutex<State>,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Change STATUS with `change` and send `event`, under the one lock.
    fn publish(&self, change: impl FnOnce(&mut Status), event: ChangeEvent) {
        let mut state = self.lock();
        change(state.status_mut());
        state.send(event);
    }

    /// STATUS now and a receiver of every later event, under the one lock; no receiver
    /// once both writers are gone.
    fn subscribe(&self) -> (Arc<Status>, Option<broadcast::Receiver<ChangeEvent>>) {
        let state = self.lock();
        (
            Arc::clone(&state.status),
            state.events.as_ref().map(broadcast::Sender::subscribe),
        )
    }

    fn writer_dropped(&self) {
        let mut state = self.lock();
        state.writers -= 1;
        if state.writers == 0 {
            // Every receiver ends once it has read what was sent
            state.events = None;
        }
    }
}

/// A publisher starting from `start`: its two writers, each the only writer of its facts,
/// and the reader. When both writers are dropped every stream ends.
pub fn publisher(start: Status) -> (FilesWriter, RunningWriter, Changes) {
    let (events, _) = broadcast::channel(EVENT_BACKLOG);
    let inner = Arc::new(Inner {
        state: Mutex::new(State {
            status: Arc::new(start),
            events: Some(events),
            writers: 2,
        }),
    });
    (
        FilesWriter {
            inner: Arc::clone(&inner),
        },
        RunningWriter {
            inner: Arc::clone(&inner),
        },
        Changes { inner },
    )
}

/// The watch side's writer: the files version. Not `Clone`.
pub struct FilesWriter {
    inner: Arc<Inner>,
}

impl FilesWriter {
    /// knobly loaded `files`: STATUS `files` becomes it; sends SAVED.
    pub fn saved(&self, files: FilesVersion) {
        self.inner.lock().saved(files);
    }

    /// The root file could not be read, so there is no files version: STATUS `files`
    /// becomes `None`, and STATUS is sent with it (the system page has no event of its own
    /// for this). The unreadable load goes on through the slot, and the reload task's
    /// RELOAD_FAILED with `files: None` follows, unless a newer load pushes it out first
    /// (whose own events follow instead).
    pub fn unreadable(&self) {
        self.inner.lock().unreadable();
    }

    /// The config's watch stopped on a fault, so no later save is seen: STATUS `watching`
    /// becomes `None`, and STATUS is sent with it. The streams end soon after, with the watch
    /// step and then the reload task, as for a config that is not watched.
    pub fn stopped(&self) {
        self.inner.lock().stopped();
    }

    /// `files` will never be applied (a newer load pushed it out of the slot): sends
    /// SUPERSEDED. STATUS does not change: `files` is already the newer load's.
    pub fn superseded(&self, files: FilesVersion) {
        self.inner.lock().send(ChangeEvent::Superseded { files });
    }

    /// One watch step, whole, under the publisher's one lock: `put` hands the load on and
    /// returns the version of the load it pushed out, if that had one; then SUPERSEDED for
    /// it, then the load's own event (`files`: SAVED, or `None`: as [`Self::unreadable`]).
    /// No reload event comes between them, and none for the load handed on comes before
    /// them (the reload task's writer waits for the lock).
    pub(crate) fn hand_over(
        &self,
        files: Option<FilesVersion>,
        put: impl FnOnce() -> Option<FilesVersion>,
    ) {
        let mut state = self.inner.lock();
        if let Some(pushed) = put() {
            state.send(ChangeEvent::Superseded { files: pushed });
        }
        match files {
            Some(files) => state.saved(files),
            None => state.unreadable(),
        }
    }
}

impl Drop for FilesWriter {
    fn drop(&mut self) {
        self.inner.writer_dropped();
    }
}

impl State {
    fn status_mut(&mut self) -> &mut Status {
        Arc::make_mut(&mut self.status)
    }

    /// Send `event` to every subscriber. No subscriber is not an error: STATUS still holds
    /// the change.
    fn send(&self, event: ChangeEvent) {
        if let Some(events) = &self.events {
            let _ = events.send(event);
        }
    }

    fn saved(&mut self, files: FilesVersion) {
        self.status_mut().files = Some(files.clone());
        self.send(ChangeEvent::Saved { files });
    }

    fn unreadable(&mut self) {
        self.status_mut().files = None;
        self.send(ChangeEvent::Status(Arc::clone(&self.status)));
    }

    fn stopped(&mut self) {
        self.status_mut().watching = None;
        self.send(ChangeEvent::Status(Arc::clone(&self.status)));
    }
}

/// The reload task's writer: the running version, the running graph, the last reload,
/// settled and the restart set. Never writes the files version. Not `Clone`.
pub struct RunningWriter {
    inner: Arc<Inner>,
}

impl RunningWriter {
    /// The show runs `running` now, as update generation `generation`: STATUS `running`,
    /// `graph` and `last_reload` (succeeded, now) change, and `settled` becomes false;
    /// sends RELOADED.
    pub fn reloaded(
        &self,
        running: FilesVersion,
        update: UpdateSummary,
        generation: Generation,
        graph: Arc<RunningGraph>,
    ) {
        let event = ChangeEvent::Reloaded {
            running: running.clone(),
            update: Arc::new(update),
            generation,
        };
        self.inner.publish(
            |status| {
                status.running = running;
                status.graph = graph;
                status.settled = false;
                status.last_reload = Some(ReloadEnd {
                    at: SystemTime::now(),
                    problem: None,
                });
            },
            event,
        );
    }

    /// The load of `files` changed nothing (`None`: the root file could not be read): STATUS
    /// `last_reload` (failed, now) changes, and nothing else (`files` is the watch side's);
    /// sends RELOAD_FAILED with `files` as given and the running version.
    pub fn reload_failed(&self, files: Option<FilesVersion>, problem: ReloadProblem) {
        let problem = Arc::new(problem);
        let mut state = self.inner.lock();
        let event = ChangeEvent::ReloadFailed {
            files,
            running: state.status.running.clone(),
            problem: Arc::clone(&problem),
        };
        state.status_mut().last_reload = Some(ReloadEnd {
            at: SystemTime::now(),
            problem: Some(problem),
        });
        state.send(event);
    }

    /// The show has finished easing into `running`, the version of the last RELOADED:
    /// STATUS `settled` becomes true; sends SETTLED. Called once per RELOADED at most, by
    /// the reload task only, and never for a version a newer RELOADED replaced.
    pub fn settled(&self, running: FilesVersion) {
        self.inner.publish(
            |status| status.settled = true,
            ChangeEvent::Settled { running },
        );
    }

    /// The load of `files` changed the restart set (the settings changed since rasl started
    /// that apply only at the next start) to `changes`: STATUS `restart_changes` becomes it;
    /// sends NEEDS_RESTART. The reload task calls it only when the set changed, after that
    /// load's RELOADED.
    pub fn needs_restart(&self, files: FilesVersion, changes: Vec<String>) {
        let event = ChangeEvent::NeedsRestart {
            files,
            changes: changes.clone().into(),
        };
        self.inner
            .publish(|status| status.restart_changes = changes, event);
    }
}

impl Drop for RunningWriter {
    fn drop(&mut self) {
        self.inner.writer_dropped();
    }
}

/// The reader: STATUS now, or a subscription. Cheap to clone; never blocks a writer.
#[derive(Clone)]
pub struct Changes {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Changes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Changes")
            .field("status", &self.status())
            .finish_non_exhaustive()
    }
}

impl Changes {
    /// A reader with no writer, for a config that is not watched (`--no-watch`): STATUS is
    /// `status` for good, and a subscription yields nothing (its first `next` is `None`), as
    /// Python's `configChanged` without a watched config.
    pub fn fixed(status: Status) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State {
                    status: Arc::new(status),
                    events: None,
                    writers: 0,
                }),
            }),
        }
    }

    /// STATUS now.
    pub fn status(&self) -> Arc<Status> {
        Arc::clone(&self.inner.lock().status)
    }

    /// Every event from now on, STATUS first. With no writer (a fixed reader, or both
    /// writers gone), nothing.
    pub fn subscribe(&self) -> ChangeStream {
        let (status, events) = self.inner.subscribe();
        ChangeStream {
            inner: Arc::clone(&self.inner),
            first: events.is_some().then_some(status),
            events,
        }
    }
}

/// One subscriber's events.
pub struct ChangeStream {
    inner: Arc<Inner>,
    /// STATUS, until it is given.
    first: Option<Arc<Status>>,
    events: Option<broadcast::Receiver<ChangeEvent>>,
}

impl ChangeStream {
    /// The next event: STATUS first; STATUS again (never an error) after falling more than
    /// [`EVENT_BACKLOG`] events behind, and when the root file becomes unreadable; `None`
    /// once both writers are gone and every event was read, and at once from
    /// [`Changes::fixed`]. Cancel-safe.
    pub async fn next(&mut self) -> Option<ChangeEvent> {
        if let Some(status) = self.first.take() {
            return Some(ChangeEvent::Status(status));
        }
        let events = self.events.as_mut()?;
        match events.recv().await {
            Ok(event) => Some(event),
            Err(broadcast::error::RecvError::Closed) => {
                self.events = None;
                None
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                // Start again from STATUS now, with a receiver of the events after it
                let (status, events) = self.inner.subscribe();
                self.events = events;
                Some(ChangeEvent::Status(status))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load::Load;

    fn version(text: &str) -> FilesVersion {
        match Load::of_texts(&[("c.conf", text)], "c.conf") {
            Load::Loaded { version, .. } => version,
            Load::Unreadable { error, .. } => panic!("{error}"),
        }
    }

    fn start() -> Status {
        Status {
            watching: Some("c.conf".into()),
            files: Some(version("graph { }")),
            running: version("graph { }"),
            last_reload: None,
            restart_changes: Vec::new(),
            graph: Arc::default(),
            settled: true,
        }
    }

    #[tokio::test]
    async fn a_subscriber_sees_status_then_every_later_event_in_order() {
        let (files, running, changes) = publisher(start());
        files.saved(version("a"));
        let mut stream = changes.subscribe();
        files.saved(version("b"));
        running.reloaded(
            version("b"),
            UpdateSummary::default(),
            Generation(1),
            Arc::default(),
        );
        let Some(ChangeEvent::Status(status)) = stream.next().await else {
            panic!("STATUS first");
        };
        // STATUS holds the save before the subscription; the stream holds the one after
        assert_eq!(status.files, Some(version("a")));
        assert_eq!(
            stream.next().await,
            Some(ChangeEvent::Saved {
                files: version("b")
            })
        );
        assert!(matches!(
            stream.next().await,
            Some(ChangeEvent::Reloaded { running, .. }) if running == version("b")
        ));
        assert_eq!(changes.status().running, version("b"));
        drop((files, running));
        assert_eq!(stream.next().await, None);
    }

    /// STATUS `settled` is false from a RELOADED until its SETTLED, which says so.
    #[tokio::test]
    async fn settled_is_false_from_reloaded_until_settled() {
        let (_files, running, changes) = publisher(start());
        assert!(changes.status().settled, "true at start");
        let mut stream = changes.subscribe();
        running.reloaded(
            version("b"),
            UpdateSummary::default(),
            Generation(1),
            Arc::default(),
        );
        assert!(!changes.status().settled);
        running.settled(version("b"));
        assert!(changes.status().settled);
        assert!(matches!(stream.next().await, Some(ChangeEvent::Status(s)) if s.settled));
        assert!(matches!(
            stream.next().await,
            Some(ChangeEvent::Reloaded { .. })
        ));
        assert_eq!(
            stream.next().await,
            Some(ChangeEvent::Settled {
                running: version("b")
            })
        );
    }

    #[tokio::test]
    async fn a_subscriber_that_falls_behind_gets_status_again() {
        let (files, _running, changes) = publisher(start());
        let mut stream = changes.subscribe();
        assert!(matches!(stream.next().await, Some(ChangeEvent::Status(_))));
        for n in 0..=EVENT_BACKLOG {
            files.saved(version(&n.to_string()));
        }
        let Some(ChangeEvent::Status(status)) = stream.next().await else {
            panic!("STATUS again after falling behind");
        };
        assert_eq!(status.files, Some(version(&EVENT_BACKLOG.to_string())));
        files.saved(version("next"));
        assert_eq!(
            stream.next().await,
            Some(ChangeEvent::Saved {
                files: version("next")
            })
        );
    }

    #[tokio::test]
    async fn a_fixed_reader_yields_nothing() {
        let changes = Changes::fixed(start());
        assert_eq!(changes.subscribe().next().await, None);
        assert_eq!(changes.status().files, Some(version("graph { }")));
    }

    #[tokio::test]
    async fn a_failed_reload_leaves_the_files_version_and_unreadable_clears_it() {
        let (files, running, changes) = publisher(start());
        files.saved(version("x"));
        let mut stream = changes.subscribe();
        running.reload_failed(Some(version("x")), ReloadProblem::RuntimeStopped);
        let status = changes.status();
        assert_eq!(status.files, Some(version("x")));
        assert_eq!(status.running, version("graph { }"));
        assert!(status.last_reload.as_ref().unwrap().problem.is_some());
        files.unreadable();
        assert_eq!(changes.status().files, None);
        assert!(matches!(stream.next().await, Some(ChangeEvent::Status(_))));
        assert!(matches!(
            stream.next().await,
            Some(ChangeEvent::ReloadFailed { files: Some(f), running: r, .. })
                if f == version("x") && r == version("graph { }")
        ));
        // `unreadable` sends STATUS with the change: a subscriber's picture is STATUS's
        let Some(ChangeEvent::Status(sent)) = stream.next().await else {
            panic!("STATUS for the unreadable root");
        };
        assert_eq!(sent, changes.status());
        assert_eq!(sent.files, None);
        drop((files, running));
        assert_eq!(stream.next().await, None);
    }

    #[tokio::test]
    async fn a_hand_over_sends_superseded_for_what_it_pushed_out_then_its_own_event() {
        let (files, running, changes) = publisher(start());
        let mut stream = changes.subscribe();
        assert!(matches!(stream.next().await, Some(ChangeEvent::Status(_))));
        files.hand_over(Some(version("new")), || Some(version("old")));
        assert_eq!(
            stream.next().await,
            Some(ChangeEvent::Superseded {
                files: version("old")
            })
        );
        assert_eq!(
            stream.next().await,
            Some(ChangeEvent::Saved {
                files: version("new")
            })
        );
        assert_eq!(changes.status().files, Some(version("new")));
        // Nothing pushed out: only the load's own event
        files.hand_over(None, || None);
        assert!(matches!(
            stream.next().await,
            Some(ChangeEvent::Status(s)) if s.files.is_none()
        ));
        drop((files, running));
        assert_eq!(stream.next().await, None);
    }
}
