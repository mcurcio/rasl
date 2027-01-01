//! What a failing disk loses, and what becomes of it in the counters.

use rasl_graph::mailbox::{queue, Bell};
use rasl_signal::{Frame, MatrixPayload};

use super::*;

/// A writer on a fresh folder, and the value ring's other end.
fn writer(name: &str, max_size: u64) -> (Writer, rtrb::Producer<f32>, PathBuf) {
    let root = std::env::temp_dir().join(format!("rasl-writer-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let (values, read) = rtrb::RingBuffer::new(1000);
    let writer = Writer {
        entries: queue(1, &Bell::immediate()).1,
        values: read,
        folder: Folder::new(&root, "r", max_size, None),
        inputs: vec!["a".into()],
        clock: Box::new(|| 0.0),
        span: tracing::Span::none(),
        written: Counter::default(),
        skipped: Counter::default(),
        problems: Problems::new(&[DISK_FAILED]),
        wanted: Arc::default(),
        state: State::default(),
    };
    (writer, values, root)
}

/// Hand the writer a frame of one value.
fn give(writer: &mut Writer, values: &mut rtrb::Producer<f32>, value: f32) {
    values.push(value).unwrap();
    let frame = Frame::new("t", 0.0, MatrixPayload::new(ndarray::array![[value]]));
    let matrix = frame.payload().as_matrix().unwrap();
    writer.take(Entry::Frame(FrameEntry {
        input: 0,
        tick_time: 0.0,
        timestamp: 0.0,
        carried_over: false,
        topic: Arc::clone(frame.topic_arc()),
        metadata: Arc::clone(frame.metadata_arc()),
        data: Data::Matrix {
            ty: matrix.payload_type(),
            tags: matrix.tags().clone(),
            rows: 1,
            columns: 1,
        },
    }));
}

/// Make the disk refuse the file being written from here on: what is asked to reach it goes to
/// a file that no disk holds.
fn break_disk(writer: &mut Writer) {
    writer.state.open.as_mut().unwrap().file = File::open("/dev/null").unwrap();
}

fn flush_now(writer: &mut Writer) {
    let open = writer.state.open.as_mut().unwrap();
    open.unflushed = Some(Instant::now().checked_sub(FLUSH_AFTER).unwrap());
    writer.flush_if_due();
}

#[test]
fn frames_count_as_saved_only_once_on_the_disk() {
    let (mut w, mut values, root) = writer("counts", 1 << 30);
    w.take(Entry::Open);
    give(&mut w, &mut values, 1.0);
    assert_eq!((w.written.get(), w.skipped.get()), (0, 0));
    flush_now(&mut w);
    assert_eq!((w.written.get(), w.skipped.get()), (1, 0));
    for finish in [false, true] {
        let before = (w.written.get(), w.skipped.get());
        w.take(Entry::Open);
        break_disk(&mut w);
        give(&mut w, &mut values, 2.0);
        give(&mut w, &mut values, 3.0);
        if finish {
            w.take(Entry::Close);
        } else {
            flush_now(&mut w);
        }
        assert_eq!((w.written.get(), w.skipped.get()), (before.0, before.1 + 2));
    }
    assert_eq!(w.problems.get(DISK_FAILED), 2);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn after_a_failure_it_asks_for_a_new_file_and_saves_what_comes_then() {
    let (mut w, mut values, root) = writer("again", 1 << 30);
    w.take(Entry::Open);
    break_disk(&mut w);
    give(&mut w, &mut values, 1.0);
    flush_now(&mut w);
    // No file: its values are taken out of the ring all the same
    give(&mut w, &mut values, 2.0);
    assert_eq!(w.skipped.get(), 2);
    w.retry_if_due();
    assert!(!w.wanted.load(Ordering::Relaxed), "not at once");
    assert!(w.wake_after().unwrap() <= FLUSH_AFTER);
    w.state.retry = Some(Instant::now());
    w.retry_if_due();
    assert!(w.wanted.load(Ordering::Relaxed));
    w.take(Entry::Open);
    give(&mut w, &mut values, 3.0);
    let path = w.state.open.as_ref().unwrap().path.clone();
    w.take(Entry::Close);
    assert_eq!((w.written.get(), w.skipped.get()), (1, 2));
    let bytes = std::fs::read(path).unwrap();
    let saved: Vec<_> = mcap::MessageStream::new(&bytes)
        .unwrap()
        .map(|m| Recorded::decode(&*m.unwrap().data).unwrap().values)
        .collect();
    assert_eq!(saved, [[3.0]]);
    std::fs::remove_dir_all(root).unwrap();
}

/// A full disk takes a new file's name and nothing in it, again at every try.
#[test]
fn a_file_that_never_held_anything_is_deleted_and_one_that_did_is_kept() {
    let (mut w, mut values, root) = writer("empty", 1 << 30);
    let files = || std::fs::read_dir(root.join("r")).unwrap().count();
    w.take(Entry::Open);
    break_disk(&mut w);
    give(&mut w, &mut values, 1.0);
    flush_now(&mut w);
    assert_eq!(files(), 0);
    w.take(Entry::Open);
    give(&mut w, &mut values, 2.0);
    flush_now(&mut w);
    break_disk(&mut w);
    give(&mut w, &mut values, 3.0);
    flush_now(&mut w);
    assert_eq!((files(), w.written.get(), w.skipped.get()), (1, 1, 2));
    std::fs::remove_dir_all(root).unwrap();
}

/// However fast frames come, a file's share of the limit is looked at as it fills.
#[test]
fn a_file_that_fills_at_once_is_followed_without_waiting_for_the_flush() {
    let (mut w, mut values, root) = writer("fast", 8 * 1000);
    w.take(Entry::Open);
    let mut given = 0;
    while !w.wanted.load(Ordering::Relaxed) && given < 1000 {
        give(&mut w, &mut values, 1.0);
        given += 1;
    }
    assert!(given < 100, "{given} frames of some 30 bytes");
    assert!(w.state.open.as_ref().unwrap().unflushed.is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_new_file_makes_room_among_those_already_there() {
    let (mut w, _values, root) = writer("room", 250);
    let dir = root.join("r");
    std::fs::create_dir(&dir).unwrap();
    for name in ["1.mcap", "2.mcap", "3.mcap"] {
        std::fs::write(dir.join(name), [0; 100]).unwrap();
    }
    w.take(Entry::Open);
    assert!(!dir.join("1.mcap").exists());
    assert!(dir.join("2.mcap").exists() && dir.join("3.mcap").exists());
    std::fs::remove_dir_all(root).unwrap();
}

/// The bytes of every file in `dir`.
fn taken(dir: &std::path::Path) -> u64 {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|file| file.unwrap().metadata().unwrap().len())
        .sum()
}

/// What is written reaches the disk before the next look at the limit: room for it is kept
/// free, from the first file on, and after each switch off and on.
#[test]
fn the_limit_holds_at_every_moment_on_a_full_disk() {
    let (mut w, mut values, root) = writer("free", 80_000);
    let dir = root.join("r");
    std::fs::create_dir(&dir).unwrap();
    for name in 0..8 {
        std::fs::write(dir.join(format!("{name}.mcap")), [0; 10_000]).unwrap();
    }
    for burst in 0..30 {
        w.take(Entry::Open);
        for _ in 0..40 {
            give(&mut w, &mut values, 1.0);
        }
        // As a flush does, before it looks at the limit
        w.state.open.as_mut().unwrap().flush().unwrap();
        let size = taken(&dir);
        assert!((50_000..=80_000).contains(&size), "{burst}: {size}");
        w.finish();
        let size = taken(&dir);
        assert!(size <= 80_000, "{burst}, finished: {size}");
        w.tidy(false);
    }
    std::fs::remove_dir_all(root).unwrap();
}
