//! The settings, the folder's limits and what happens when the disk is behind or missing. What
//! a recording holds is tested in whole graphs (`rasl-config`'s `tests/recorder.rs`).

use std::path::Path;
use std::time::SystemTime;

use ndarray::Array2;
use rasl_graph::testing::{TestIo, UnsharedResources};
use rasl_signal::MatrixPayload;
use serde_json::json;

use super::*;

/// A fresh folder, deleted when it goes.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("rasl-rec-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn settings_that_cannot_work_are_refused() {
    let error = |settings: serde_json::Value| {
        RecorderConfig::parse(&settings)
            .expect_err("refused")
            .to_string()
    };
    for (settings, says) in [
        (json!({"id": "r", "ports": ["a"]}), "max_size"),
        (json!({"id": "r", "max_size": "1GB"}), "ports"),
        (
            json!({"id": "r", "max_size": "1GB", "ports": []}),
            "at least 1 item",
        ),
        (
            json!({"id": "r", "max_size": "1GB", "ports": ["on"]}),
            "'on' is taken",
        ),
        (
            json!({"id": "r", "max_size": "1GB", "ports": ["a", "a"]}),
            "'a' is given twice",
        ),
        (
            json!({"id": "r", "max_size": "1GB", "ports": ["a-b"]}),
            "'a-b' is not a port name",
        ),
        (
            json!({"id": "r", "max_size": "10", "ports": ["a"]}),
            "a number with a unit",
        ),
        (
            json!({"id": "r", "max_size": "1GB", "ports": ["a"], "keep": "0s"}),
            "keep",
        ),
    ] {
        let error = error(settings.clone());
        assert!(error.contains(says), "{settings}: {error}");
    }
}

#[test]
fn the_oldest_recordings_go_first_and_other_files_stay() {
    let root = TempDir::new("size");
    let dir = root.0.join("left.r");
    std::fs::create_dir(&dir).unwrap();
    for name in ["3.mcap", "1.mcap", "2.mcap", "0.txt"] {
        std::fs::write(dir.join(name), [0; 100]).unwrap();
    }
    let mut folder = Folder::new(&root.0, "left/r", 250, None);
    folder.scan().unwrap();
    assert!(folder.trim(0, SystemTime::now()).unwrap());
    assert_eq!(names(&dir), ["0.txt", "2.mcap", "3.mcap"]);
    // The one being written counts too
    assert!(folder.trim(100, SystemTime::now()).unwrap());
    assert_eq!(names(&dir), ["0.txt", "3.mcap"]);
    // and by itself can be too much
    assert!(!folder.trim(251, SystemTime::now()).unwrap());
    assert_eq!(names(&dir), ["0.txt"]);
}

#[test]
fn a_recording_goes_once_it_is_older_than_keep() {
    let root = TempDir::new("age");
    let dir = root.0.join("r");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("1.mcap"), "x").unwrap();
    let keep = StdDuration::from_secs(3600);
    let mut folder = Folder::new(&root.0, "r", 1000, Some(keep));
    folder.scan().unwrap();
    let expiry = folder.next_expiry().unwrap();
    folder.trim(0, expiry - StdDuration::from_secs(1)).unwrap();
    assert_eq!(names(&dir), ["1.mcap"]);
    folder.trim(0, expiry).unwrap();
    assert!(names(&dir).is_empty());
    assert_eq!(folder.next_expiry(), None);
}

fn recorder(settings: serde_json::Value, folder: Option<PathBuf>) -> RecorderNode {
    RecorderNode::new(&RecorderConfig::parse(&settings).unwrap(), folder)
}

fn picture(rows: usize) -> Frame {
    let data = Array2::from_elem((rows, 3), 0.5);
    Frame::new("t", 0.0, MatrixPayload::new(data))
}

fn context(
    run: impl Fn(std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>)
        + Send
        + Sync
        + 'static,
) -> NodeContext {
    NodeContext::new(
        "r",
        Arc::new(UnsharedResources::default()),
        Default::default(),
        run,
        |_| None,
    )
}

fn pull(node: &mut RecorderNode, io: &mut TestIo, n: u64) {
    #[allow(clippy::cast_precision_loss)]
    let t = n as f64 * 0.025;
    node.pull(&TickContext::new(n, t, 0.025, t), io).unwrap();
}

/// The pull after the disk fell too far behind saves nothing and counts it, and neither fails
/// nor waits.
#[tokio::test]
async fn what_does_not_fit_while_the_disk_is_behind_is_skipped() {
    let root = TempDir::new("behind");
    let settings = json!({"id": "r", "ports": ["a"], "max_size": "1GB"});
    let mut node = recorder(settings, Some(root.0.clone()));
    // A disk that never gets to it: the task is kept and not run
    let kept = Arc::new(std::sync::Mutex::new(Vec::new()));
    let keep = Arc::clone(&kept);
    node.start(&context(move |task| keep.lock().unwrap().push(task)))
        .await
        .unwrap();
    let mut io = TestIo::for_node(&node);
    io.disconnect("on").set("a", picture(50_000));
    for n in 0..10 {
        pull(&mut node, &mut io, n);
    }
    // 150,000 values each: 6 fit
    assert_eq!((node.offered.get(), node.skipped.get()), (10, 4));
    // A count of frames that do not fit, whatever their size, is skipped too
    io.set("a", picture(0));
    for n in 10..10 + ENTRIES as u64 {
        pull(&mut node, &mut io, n);
    }
    // Two of the places went to the starts of files, at 0 and 60 s
    assert_eq!(node.offered.get() - node.skipped.get(), ENTRIES as u64 - 2);
}

#[tokio::test]
async fn a_missing_root_is_counted_and_never_made() {
    let root = TempDir::new("missing");
    let missing = root.0.join("not-mounted");
    let settings = json!({"id": "r", "ports": ["a"], "max_size": "1GB"});
    let mut node = recorder(settings, Some(missing.clone()));
    let ctx = context(|task| {
        tokio::spawn(task);
    });
    node.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(&node);
    io.disconnect("on").set("a", picture(2));
    pull(&mut node, &mut io, 0);
    node.stop(&ctx).await.unwrap();
    assert!(!missing.exists());
    assert!(node.problems.get(DISK_FAILED) > 0);
    assert_eq!((node.written.get(), node.skipped.get()), (0, 1));
}

#[tokio::test]
async fn with_no_folder_set_it_says_so_and_records_nothing() {
    let mut node = recorder(json!({"id": "r", "ports": ["a"], "max_size": "1GB"}), None);
    node.start(&context(|_| panic!("nothing to run")))
        .await
        .unwrap();
    let mut io = TestIo::for_node(&node);
    io.disconnect("on").set("a", picture(2));
    pull(&mut node, &mut io, 0);
    assert_eq!(node.problems.get(NO_FOLDER), 1);
}

/// A file that alone reaches `max_size` is ended, and what follows counts as skipped.
#[tokio::test]
async fn one_file_over_the_limit_is_ended() {
    let root = TempDir::new("full");
    let settings = json!({"id": "r", "ports": ["a"], "max_size": "1kB"});
    let mut node = recorder(settings, Some(root.0.clone()));
    let ctx = context(|task| {
        tokio::spawn(task);
    });
    node.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(&node);
    let noise = Array2::from_shape_fn((2000, 3), |(i, j)| (i as f32 * 12.9 + j as f32).sin());
    let noise = Frame::new("t", 0.0, MatrixPayload::new(noise));
    io.disconnect("on").set("a", noise);
    pull(&mut node, &mut io, 0);
    // Past the two seconds a frame may wait for the disk
    tokio::time::sleep(StdDuration::from_millis(2300)).await;
    pull(&mut node, &mut io, 1);
    node.stop(&ctx).await.unwrap();
    assert_eq!(node.problems.get(FILE_FULL), 1);
    assert_eq!((node.written.get(), node.skipped.get()), (1, 1));
}
