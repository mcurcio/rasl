//! knobly's watch on files in a temp folder feeding the watch step ([`watch_files_with`]),
//! the reload task building each load, and the change events a subscriber sees. Every watch
//! here looks only once an hour ([`WATCH`]), so a save is seen only through
//! [`Watching::look_now`] (K2): no test waits on knobly's clock. And the feed's containment
//! of a panic ([`feed_each`]).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use knobly::written::WatchOptions;
use rasl_graph::GraphView;
use rasl_runtime::{
    find_rate_drivers, RunPlan, Runtime, RuntimeOptions, ShowMode, SimClock, Updater,
};

use super::{feed_each, watch_files_with, ConfigWatch, Watching};
use crate::load::{load_files, FilesVersion, Load, ReadError};
use crate::reload::{applying, ChangeEvent, ChangeStream, ReloadProblem, RunningGraph, Started};
use crate::{build, Built};

// The node types the configs name register through `inventory`, linked only when named
use rasl_nodes as _;

/// knobly's options for every watch here: a look once an hour, so only `look_now` makes a
/// save seen within a test's 10 s.
fn options() -> WatchOptions {
    WatchOptions::new().check_seconds(Duration::from_secs(3600))
}

fn text(value: &str) -> String {
    format!(
        "graph {{\n    node literal a matrix [[{value}]];\n    \
         node ConsoleSink out {{ fps 20; connect a; }}\n}}\n"
    )
}

fn version(load: &Load) -> FilesVersion {
    match load {
        Load::Loaded { version, .. } => version.clone(),
        Load::Unreadable { error, .. } => panic!("{error}"),
    }
}

async fn next(stream: &mut ChangeStream) -> Option<ChangeEvent> {
    tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("an event within 10 s")
}

/// What a config at `root` that loaded as `first` starts as, and a never-run runtime with
/// its updater: an update sent waits for a run that never comes.
fn started_of(first: Load, root: &str) -> (Started, FilesVersion, Runtime, Updater) {
    let start = version(&first);
    let Load::Loaded { tree: Ok(tree), .. } = first else {
        panic!("the first config loads");
    };
    let Built { plan, ui, runtime } = build(&tree).unwrap();
    let view = GraphView::of(&plan);
    let (plan, nodes) = RunPlan::from_execution_plan(plan);
    let rates = find_rate_drivers(&plan, &nodes).unwrap();
    let started = Started {
        root: root.into(),
        version: start.clone(),
        plan: plan.clone(),
        graph: Arc::new(RunningGraph { graph: view, rates }),
        ui,
        runtime,
    };
    let options = RuntimeOptions {
        clock: Some(Arc::new(SimClock::new())),
        show: ShowMode::Inline,
        ..RuntimeOptions::default()
    };
    let (show, updater) = Runtime::new(plan, nodes, options).unwrap();
    (started, start, show, updater)
}

/// A config file of its own in a temp folder, written with `text`; the folder goes on drop.
struct ConfigFile {
    dir: PathBuf,
    path: PathBuf,
}

impl ConfigFile {
    fn new(name: &str, text: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rasl-watch-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c.conf");
        std::fs::write(&path, text).unwrap();
        Self { dir, path }
    }

    /// Save `text`, and the version a plain load of it has.
    fn save(&self, text: &str) -> FilesVersion {
        std::fs::write(&self.path, text).unwrap();
        version(&load_files(&self.path))
    }
}

impl Drop for ConfigFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// knobly's watch on `file`: its first load as what the show started as (a headless
/// runtime's), and Applying over it.
fn watched(file: &ConfigFile) -> (Started, FilesVersion, Runtime, Updater, ConfigWatch) {
    let (first, watch) = watch_files_with(&file.path, options());
    let (started, start, show, updater) = started_of(first, &file.path.to_string_lossy());
    (started, start, show, updater, watch)
}

/// Save, then look now: the save is whole, so the watch loads it at once.
fn save(file: &ConfigFile, watching: &Watching, text: &str) -> FilesVersion {
    let saved = file.save(text);
    watching.look_now();
    saved
}

/// knobly's first event is the load the show starts from (K1): a save right after it, before
/// anything feeds the watch step, is SAVED. The file check this replaced took its first look
/// as its baseline, so the same save made before that look was never seen (erratum E23).
#[tokio::test(flavor = "multi_thread")]
async fn a_save_right_after_the_first_load_is_saved() {
    let file = ConfigFile::new("first-look", &text("1.0"));
    let (started, start, show, updater, watch) = watched(&file);
    // A plain load of the same files has the watch's version (K3)
    assert_eq!(version(&load_files(&file.path)), start);
    let edited = file.save(&text("2.0"));
    assert_ne!(edited, start);

    let applying = applying(started, updater);
    let mut stream = applying.changes.subscribe();
    assert!(matches!(next(&mut stream).await, Some(ChangeEvent::Status(s)) if s.running == start));
    let watching = watch.feed(applying.watch);
    watching.look_now();
    assert_eq!(
        next(&mut stream).await,
        Some(ChangeEvent::Saved { files: edited })
    );
    drop(watching);
    drop(show);
}

/// An unreadable root through the watch: STATUS without a files version, then RELOAD_FAILED
/// (the root not found); written back, SAVED and RELOADED. Closing the watch ends its thread,
/// and with it the reload task and every stream.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_root_is_reported_then_its_fix_reloads() {
    let file = ConfigFile::new("unreadable", &text("1.0"));
    let (started, start, show, updater, watch) = watched(&file);
    let applying = applying(started, updater);
    let changes = applying.changes.clone();
    let mut stream = changes.subscribe();
    assert!(matches!(
        next(&mut stream).await,
        Some(ChangeEvent::Status(_))
    ));
    let reload = tokio::spawn(applying.reload);
    let watching = watch.feed(applying.watch);

    std::fs::remove_file(&file.path).unwrap();
    watching.look_now();
    assert!(matches!(
        next(&mut stream).await,
        Some(ChangeEvent::Status(s)) if s.files.is_none() && s.running == start
    ));
    let Some(ChangeEvent::ReloadFailed { files, problem, .. }) = next(&mut stream).await else {
        panic!("RELOAD_FAILED for the unreadable root");
    };
    assert_eq!(files, None);
    assert!(
        matches!(&*problem, ReloadProblem::Unreadable(ReadError::NotFound(_))),
        "{problem}"
    );

    // Written back as it started: the plan the show runs, so no update to send
    let back = save(&file, &watching, &text("1.0"));
    assert_eq!(back, start);
    assert_eq!(
        next(&mut stream).await,
        Some(ChangeEvent::Saved {
            files: back.clone()
        })
    );
    assert!(matches!(
        next(&mut stream).await,
        Some(ChangeEvent::Reloaded { running, .. }) if running == back
    ));
    // Nothing to ease: SETTLED at once
    assert_eq!(
        next(&mut stream).await,
        Some(ChangeEvent::Settled {
            running: back.clone()
        })
    );
    assert_eq!(changes.status().files, Some(back));

    drop(watching);
    reload.await.unwrap();
    assert_eq!(next(&mut stream).await, None);
    drop(show);
}

/// Two saves through the watch before the reload task takes the first: the first is
/// SUPERSEDED, and the reload task takes only the second.
#[tokio::test(flavor = "multi_thread")]
async fn a_save_pushed_out_by_the_next_is_superseded() {
    let file = ConfigFile::new("superseded", &text("1.0"));
    let (started, start, show, updater, watch) = watched(&file);
    let applying = applying(started, updater);
    let mut stream = applying.changes.subscribe();
    assert!(matches!(
        next(&mut stream).await,
        Some(ChangeEvent::Status(_))
    ));
    let watching = watch.feed(applying.watch);

    // The reload task is not running yet: the second save pushes the first out
    let pushed = save(&file, &watching, &text("2.0"));
    assert_eq!(
        next(&mut stream).await,
        Some(ChangeEvent::Saved {
            files: pushed.clone()
        })
    );
    let newer = save(&file, &watching, &text("1.0"));
    assert_eq!(newer, start);
    assert_eq!(
        next(&mut stream).await,
        Some(ChangeEvent::Superseded { files: pushed })
    );
    assert_eq!(
        next(&mut stream).await,
        Some(ChangeEvent::Saved {
            files: newer.clone()
        })
    );
    // The last load is the one the reload task takes (the plan the show runs: no update)
    let reload = tokio::spawn(applying.reload);
    assert!(matches!(
        next(&mut stream).await,
        Some(ChangeEvent::Reloaded { running, .. }) if running == newer
    ));
    assert_eq!(
        next(&mut stream).await,
        Some(ChangeEvent::Settled { running: newer })
    );
    drop(watching);
    reload.await.unwrap();
    assert_eq!(next(&mut stream).await, None);
    drop(show);
}

/// A panic while handling one event is contained to it: the next event is handled, and the
/// feed has not stopped. Then a panic in the events themselves (knobly's watch) stops the
/// feed, once.
#[test]
fn a_panic_on_one_event_is_contained_and_one_in_the_watch_stops_the_feed() {
    let handled = Mutex::new(Vec::new());
    let stopped = Mutex::new(0);
    let events = (1..=4).map(|n| if n == 4 { panic!("the watch broke") } else { n });
    feed_each(
        events,
        |n| {
            assert_ne!(n, 2, "a fault on event 2");
            handled.lock().unwrap().push(n);
        },
        || *stopped.lock().unwrap() += 1,
    );
    assert_eq!(*handled.lock().unwrap(), [1, 3]);
    assert_eq!(*stopped.lock().unwrap(), 1);
}

/// Events that end (knobly's watch, closed) end the feed without stopping it on a fault.
#[test]
fn events_that_end_end_the_feed_without_a_fault() {
    let mut stopped = false;
    let mut handled = Vec::new();
    feed_each([1, 2].into_iter(), |n| handled.push(n), || stopped = true);
    assert_eq!(handled, [1, 2]);
    assert!(!stopped);
}

/// An edit saved through the watch's Authoring is seen at once: the watch looks only once
/// an hour, and the test never calls `look_now`, so SAVED and RELOADED of the saved
/// version come from Authoring's own look after its save (unit 5's acceptance). The show
/// runs, so the update the reload sends is taken.
#[tokio::test(flavor = "multi_thread")]
async fn an_applied_edit_is_saved_and_reloaded_without_waiting_for_a_look() {
    use crate::edit::Edit;

    let file = ConfigFile::new("authoring", &text("1.0"));
    let (started, start, show, updater, watch) = watched(&file);
    let applying = applying(started, updater);
    let mut stream = applying.changes.subscribe();
    assert!(matches!(
        next(&mut stream).await,
        Some(ChangeEvent::Status(_))
    ));
    let reload = tokio::spawn(applying.reload);
    let watching = watch.feed(applying.watch);
    let handle = show.handle();
    let run = std::thread::spawn(move || {
        let mut show = show;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(show.run())
            .expect("runs");
    });

    let authoring = watching.authoring();
    let base = start.to_string();
    let result = tokio::task::spawn_blocking(move || {
        authoring.apply(
            &[Edit::SetSetting {
                node: "out".into(),
                key: "fps".into(),
                values: "10".into(),
                index: 0,
                scope: "line".into(),
            }],
            &base,
            None,
        )
    })
    .await
    .unwrap()
    .unwrap();
    assert!(result.ok, "{:?}", result.error);
    let saved = version(&load_files(&file.path));
    assert_eq!(result.version, saved.to_string());
    assert_eq!(
        next(&mut stream).await,
        Some(ChangeEvent::Saved {
            files: saved.clone()
        })
    );
    assert!(matches!(
        next(&mut stream).await,
        Some(ChangeEvent::Reloaded { running, .. }) if running == saved
    ));

    handle.stop();
    tokio::task::spawn_blocking(move || run.join().unwrap())
        .await
        .unwrap();
    drop(watching);
    reload.await.unwrap();
}
