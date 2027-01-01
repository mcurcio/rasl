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
            json!({"id": "r", "max_size": "999KB", "ports": ["a"]}),
            "at least 1MB",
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
    folder.trim(0, SystemTime::now()).unwrap();
    assert_eq!(names(&dir), ["0.txt", "2.mcap", "3.mcap"]);
    // The one being written counts too
    folder.trim(100, SystemTime::now()).unwrap();
    assert_eq!(names(&dir), ["0.txt", "3.mcap"]);
}

/// What cannot be deleted, or is no file, does not keep the rest from being deleted.
#[test]
fn one_that_cannot_be_deleted_does_not_stop_the_others() {
    let root = TempDir::new("stuck");
    let dir = root.0.join("r");
    std::fs::create_dir_all(dir.join("0.mcap")).unwrap();
    for name in ["1.mcap", "2.mcap", "3.mcap"] {
        std::fs::write(dir.join(name), [0; 100]).unwrap();
    }
    let mut folder = Folder::new(&root.0, "r", 150, None);
    folder.scan().unwrap();
    // Listed as a file, and then no longer one
    std::fs::remove_file(dir.join("1.mcap")).unwrap();
    std::fs::create_dir(dir.join("1.mcap")).unwrap();
    assert!(folder.trim(0, SystemTime::now()).is_err());
    assert_eq!(names(&dir), ["0.mcap", "1.mcap"]);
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

#[test]
fn two_started_in_the_same_millisecond_are_two_files_in_order() {
    let root = TempDir::new("same");
    let folder = Folder::new(&root.0, "r", 1000, None);
    let (first, _) = folder.create(SystemTime::UNIX_EPOCH).unwrap();
    let (second, _) = folder.create(SystemTime::UNIX_EPOCH).unwrap();
    assert!(first < second);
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

/// Every message under `dir`, file by file, oldest first.
fn saved(dir: &Path) -> Vec<Vec<message::Recorded>> {
    names(dir)
        .iter()
        .map(|name| {
            let bytes = std::fs::read(dir.join(name)).unwrap();
            mcap::MessageStream::new(&bytes)
                .unwrap()
                .map(|m| prost::Message::decode(&*m.unwrap().data).unwrap())
                .collect()
        })
        .collect()
}

/// After frames were skipped, the next one saved still has its own values.
#[tokio::test]
async fn values_stay_with_their_frame_after_some_were_skipped() {
    let root = TempDir::new("aligned");
    let settings = json!({"id": "r", "ports": ["a"], "max_size": "1GB"});
    let mut node = recorder(settings, Some(root.0.clone()));
    let kept = Arc::new(std::sync::Mutex::new(Vec::new()));
    let keep = Arc::clone(&kept);
    let ctx = context(move |task| keep.lock().unwrap().push(task));
    node.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(&node);
    io.disconnect("on").set("a", picture(1));
    for n in 0..ENTRIES as u64 + 100 {
        pull(&mut node, &mut io, n);
    }
    assert!(node.skipped.get() >= 100);
    // The disk catches up
    let task = kept.lock().unwrap().pop().unwrap();
    tokio::spawn(task);
    while node.tape.as_ref().unwrap().entries.is_full() {
        tokio::time::sleep(StdDuration::from_millis(5)).await;
    }
    let last = Array2::from_elem((1, 3), 0.9);
    io.set("a", Frame::new("t", 0.0, MatrixPayload::new(last)));
    pull(&mut node, &mut io, ENTRIES as u64 + 100);
    node.stop(&ctx).await.unwrap();
    let files = saved(&root.0.join("r"));
    assert_eq!(files.last().unwrap().last().unwrap().values, [0.9; 3]);
}

/// A frame of 6000 values that do not compress, another for each `n`: 24 kB.
fn noise(n: u64) -> Frame {
    let mut state = n + 1;
    let data = Array2::from_shape_fn((2000, 3), |_| {
        state = state.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(1);
        #[allow(clippy::cast_possible_truncation)]
        f32::from_bits((state >> 33) as u32 & 0x3FFF_FFFF)
    });
    Frame::new("t", 0.0, MatrixPayload::new(data))
}

/// A file that has grown to its share of `max_size` is followed by a new one, which opens with
/// every input's frame, and however much is recorded the files never take more than `max_size`.
/// At the smallest `max_size`, where a file is soon full.
#[tokio::test]
async fn a_large_file_is_followed_by_a_new_one_and_all_stay_within_the_limit() {
    let root = TempDir::new("large");
    let dir = root.0.join("r");
    let settings = json!({"id": "r", "ports": ["a"], "max_size": "1MB"});
    let mut node = recorder(settings, Some(root.0.clone()));
    let ctx = context(|task| {
        tokio::spawn(task);
    });
    node.start(&ctx).await.unwrap();
    let size = || -> u64 {
        let files = std::fs::read_dir(&dir).unwrap();
        files
            .filter_map(|f| f.ok()?.metadata().ok())
            .map(|m| m.len())
            .sum()
    };
    let mut io = TestIo::for_node(&node);
    io.disconnect("on");
    let mut most = 0;
    for n in 0..120 {
        io.set("a", noise(n));
        pull(&mut node, &mut io, n);
        // The disk keeps up
        while node.tape.as_ref().unwrap().values.slots() < 6000 {
            tokio::time::sleep(StdDuration::from_millis(1)).await;
        }
        tokio::time::sleep(StdDuration::from_millis(2)).await;
        most = most.max(if dir.exists() { size() } else { 0 });
    }
    node.stop(&ctx).await.unwrap();
    assert_eq!((node.written.get(), node.skipped.get()), (120, 0));
    // 2.9 MB were recorded
    assert!(most <= 1_000_000, "{most}");
    assert!((700_000..=1_000_000).contains(&size()), "{}", size());
    let files = saved(&dir);
    assert!(files.len() > 3, "{}", files.len());
    assert_eq!(files.last().unwrap().last().unwrap().values, {
        let last = noise(119);
        last.payload()
            .as_matrix()
            .unwrap()
            .data()
            .iter()
            .copied()
            .collect::<Vec<_>>()
    });
}

/// A file started because the last one was full opens with the frame of an input that stands
/// still.
#[tokio::test]
async fn a_file_that_follows_a_full_one_opens_with_every_inputs_frame() {
    let root = TempDir::new("carry");
    let settings = json!({"id": "r", "ports": ["a"], "max_size": "1MB"});
    let mut node = recorder(settings, Some(root.0.clone()));
    let ctx = context(|task| {
        tokio::spawn(task);
    });
    node.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(&node);
    io.disconnect("on").set("a", noise(0));
    pull(&mut node, &mut io, 0);
    io.set_earlier("a");
    node.tape
        .as_ref()
        .unwrap()
        .wanted
        .store(true, Ordering::Relaxed);
    pull(&mut node, &mut io, 1);
    pull(&mut node, &mut io, 2);
    node.stop(&ctx).await.unwrap();
    let carried: Vec<Vec<bool>> = saved(&root.0.join("r"))
        .iter()
        .map(|file| file.iter().map(|m| m.carried_over).collect())
        .collect();
    assert_eq!(carried, [[false], [true]]);
    assert_eq!((node.written.get(), node.skipped.get()), (1, 0));
}

#[tokio::test]
async fn a_frame_too_large_to_ever_fit_is_named() {
    // 4 MiB may wait, or a sixteenth of a small `max_size`
    for (max_size, most) in [("1GB", VALUES), ("1MB", 15_625)] {
        too_large(max_size, most).await;
    }
}

async fn too_large(max_size: &str, most: usize) {
    let root = TempDir::new("huge");
    let settings = json!({"id": "r", "ports": ["a"], "max_size": max_size});
    let mut node = recorder(settings, Some(root.0.clone()));
    let ctx = context(|task| {
        tokio::spawn(task);
    });
    node.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(&node);
    io.disconnect("on").set("a", picture(most / 3));
    pull(&mut node, &mut io, 0);
    assert_eq!(node.skipped.get(), 0);
    io.set("a", picture(most / 3 + 1));
    pull(&mut node, &mut io, 1);
    node.stop(&ctx).await.unwrap();
    assert_eq!(node.problems.get(FRAME_TOO_LARGE), 1);
    assert_eq!(node.skipped.get(), 1);
}
