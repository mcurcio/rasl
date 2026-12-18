//! The watch adapter: knobly's watch on a config's files, its events in rasl's words
//! ([`Load`]), fed to the watch step ([`WatchThread::hand_over`]).
//!
//! knobly owns when to look: every 0.5 s (its default; the share a config lives on may send
//! no change notices), loading a change once two looks agree, so a save caught half done is
//! not handed over. rasl keeps no timer. knobly's first event is the load the show starts
//! from, so a save made after it is a change, however soon it comes.
//!
//! knobly's callback form (`watch_each`) is not used: it hands every event to its listener,
//! the first one too, while the composition root needs the first one before Applying exists
//! (`Started` is built from it).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;

use knobly::written::{Watch, WatchEvent, WatchHandle, WatchOptions};
use knobly::WatchEventKind;
use rasl_runtime::panic::catch;

use crate::edit::Authoring;
use crate::load::{files_processor, Load, ReadError};
use crate::reload::task::WatchThread;

#[cfg(test)]
mod tests;

/// knobly's watch on a config's files, its first load taken ([`watch_files`]), the rest
/// not yet fed. Dropping it closes the watch.
pub struct ConfigWatch {
    root: PathBuf,
    events: Watch,
}

/// Start watching the config at `root` and every file it includes: its first load, which the
/// show starts from (knobly's first event), and the watch for every later one. Blocking file
/// I/O, as [`crate::load_files`].
///
/// A first event of a kind rasl does not know (knobly may add kinds) is an unreadable
/// config ([`ReadError::Read`] naming the kind), so the show does not start from it.
pub fn watch_files(root: &Path) -> (Load, ConfigWatch) {
    watch_files_with(root, WatchOptions::new())
}

/// [`watch_files`] with knobly's `options` (its tests look every hour, so only
/// [`Watching::look_now`] makes a save seen).
pub(crate) fn watch_files_with(root: &Path, options: WatchOptions) -> (Load, ConfigWatch) {
    let mut events = match files_processor().watch(&root.to_string_lossy(), options) {
        Ok(events) => events,
        Err(error) => unreachable!("a watch without overrides has no override text: {error}"),
    };
    let Some(first) = events.next() else {
        unreachable!("knobly's watch, open, starts with its first load");
    };
    let first = load_of(root, first).unwrap_or_else(|kind| Load::Unreadable {
        error: ReadError::Read(format!(
            "knobly's watch began with an event rasl does not know ({kind:?}), not a load"
        )),
    });
    let watch = ConfigWatch {
        root: root.to_path_buf(),
        events,
    };
    (first, watch)
}

impl ConfigWatch {
    /// Hand each later load to `watch` (the watch step), on a thread of its own
    /// (`rasl-config-watch`), until the returned [`Watching`] is closed or dropped. Nothing
    /// is missed before this is called: the first look compares with the first load.
    ///
    /// A panic while handling one event is logged at error and the next event is fed. A
    /// panic in knobly's watch itself ends it: logged at error, and STATUS `watching`
    /// becomes `None` ([`WatchThread::stopped`]).
    ///
    /// # Panics
    /// When the platform cannot start a thread.
    pub fn feed(self, watch: WatchThread) -> Watching {
        let handle = self.events.handle();
        let ConfigWatch { root, events } = self;
        let watched = root.clone();
        let thread = std::thread::Builder::new()
            .name("rasl-config-watch".to_string())
            .spawn(move || {
                feed_each(
                    events,
                    |event| match load_of(&root, event) {
                        Ok(load) => {
                            tracing::info!(path = %root.display(), "config_changed");
                            watch.hand_over(load);
                        }
                        Err(kind) => tracing::warn!(?kind, "config_watch_event_skipped"),
                    },
                    || watch.stopped(),
                );
            })
            .expect("rasl: cannot start the config watch's thread");
        let look = handle.clone();
        Watching {
            authoring: Authoring::new(watched, Arc::new(move || look.check())),
            handle,
            thread: Some(thread),
        }
    }
}

/// Call `handle` with each of `events` until it ends (knobly's watch ends only when closed).
/// A panic in `handle` is contained to its event: logged at error, then the next event. A
/// panic in `events` itself ends the feed: logged at error, then `stopped`.
fn feed_each<E>(
    mut events: impl Iterator<Item = E>,
    mut handle: impl FnMut(E),
    stopped: impl FnOnce(),
) {
    loop {
        let event = match catch(|| events.next()) {
            Ok(Some(event)) => event,
            Ok(None) => return,
            Err(panic) => {
                tracing::error!(%panic, "config_watch_stopped");
                stopped();
                return;
            }
        };
        if let Err(panic) = catch(|| handle(event)) {
            tracing::error!(%panic, "config_watch_event_failed");
        }
    }
}

/// A config's watch feeding the watch step. [`Watching::close`] ends it at exit without
/// waiting; dropping it closes knobly's watch and waits for its thread: a load in progress
/// finishes and is not handed over, then the watch step is dropped, which ends the reload
/// task once it has handled the last load.
pub struct Watching {
    authoring: Authoring,
    handle: WatchHandle,
    thread: Option<JoinHandle<()>>,
}

impl Watching {
    /// Look at the files now, from any thread, without waiting for knobly's next look: a
    /// change loads at once, without the second look that waits out a half-done save. For a
    /// save rasl made itself, finished when this is called.
    pub fn look_now(&self) {
        self.handle.check();
    }

    /// Edits of the files this watch watches: after each save it looks at once
    /// ([`Watching::look_now`]), so the saved files go live without waiting for its next
    /// look. Usable from any thread; after the watch closes, a save is no longer seen. Every
    /// call gives the same writer (clones of one [`Authoring`]), so batches from all of them
    /// apply one at a time.
    pub fn authoring(&self) -> Authoring {
        self.authoring.clone()
    }

    /// Close knobly's watch without waiting for its thread (for exit): a thread blocked in a
    /// read (a hung network share) is left behind, and its load is never handed over.
    pub fn close(mut self) {
        self.handle.close();
        // Detaches the thread
        drop(self.thread.take());
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        self.handle.close();
        if let Some(thread) = self.thread.take() {
            if let Err(panic) = thread.join() {
                if !std::thread::panicking() {
                    std::panic::resume_unwind(panic);
                }
            }
        }
    }
}

/// knobly's event as a load of the config at `root`; `Err` with its kind for an event kind
/// knobly adds later, which is not a load.
fn load_of(root: &Path, event: WatchEvent) -> Result<Load, WatchEventKind> {
    match event {
        WatchEvent::Loaded(graph) => Ok(Load::of_files(root, Ok(&graph))),
        WatchEvent::Unreadable(error) => Ok(Load::of_files(root, Err(error.to_string()))),
        other => Err(other.kind()),
    }
}
