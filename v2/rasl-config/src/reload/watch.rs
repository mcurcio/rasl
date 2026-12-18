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
use std::thread::JoinHandle;

use knobly::written::{Watch, WatchEvent, WatchHandle, WatchOptions};

use crate::load::{files_processor, Load};
use crate::reload::task::WatchThread;

/// knobly's watch on a config's files, its first load taken ([`watch_files`]), the rest
/// not yet fed. Dropping it closes the watch.
pub struct ConfigWatch {
    root: PathBuf,
    events: Watch,
}

/// Start watching the config at `root` and every file it includes: its first load, which the
/// show starts from (knobly's first event), and the watch for every later one. Blocking file
/// I/O, as [`crate::load_files`].
pub fn watch_files(root: &Path) -> (Load, ConfigWatch) {
    let mut events = match files_processor().watch(&root.to_string_lossy(), WatchOptions::new()) {
        Ok(events) => events,
        Err(error) => unreachable!("a watch without overrides has no override text: {error}"),
    };
    let Some(first) = events.by_ref().find_map(|event| load_of(root, event)) else {
        unreachable!("knobly's watch, open, starts with its first load");
    };
    let watch = ConfigWatch {
        root: root.to_path_buf(),
        events,
    };
    (first, watch)
}

impl ConfigWatch {
    /// Hand each later load to `watch` (the watch step), on a thread of its own
    /// (`rasl-config-watch`), until the returned [`Watching`] is dropped. Nothing is missed
    /// before this is called: the first look compares with the first load.
    ///
    /// # Panics
    /// When the platform cannot start a thread.
    pub fn feed(self, watch: WatchThread) -> Watching {
        let handle = self.events.handle();
        let ConfigWatch { root, events } = self;
        let thread = std::thread::Builder::new()
            .name("rasl-config-watch".to_string())
            .spawn(move || {
                for load in events.filter_map(|event| load_of(&root, event)) {
                    tracing::info!(path = %root.display(), "config_changed");
                    watch.hand_over(load);
                }
            })
            .expect("rasl: cannot start the config watch's thread");
        Watching {
            handle,
            thread: Some(thread),
        }
    }
}

/// A config's watch feeding the watch step. Dropping it closes knobly's watch and waits for
/// its thread: a load in progress finishes and is not handed over, then the watch step is
/// dropped, which ends the reload task once it has handled the last load.
pub struct Watching {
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

/// knobly's event as a load of the config at `root`; `None` for an event kind knobly adds
/// later, which is not a load.
fn load_of(root: &Path, event: WatchEvent) -> Option<Load> {
    match event {
        WatchEvent::Loaded(graph) => Some(Load::of_files(root, Ok(&graph))),
        WatchEvent::Unreadable(error) => Some(Load::of_files(root, Err(error.to_string()))),
        other => {
            tracing::warn!(kind = ?other.kind(), "config_watch_event_skipped");
            None
        }
    }
}
