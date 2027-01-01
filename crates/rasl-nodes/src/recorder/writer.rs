//! The disk side of a [`Recorder`](super::RecorderNode): a background task that takes what the
//! show thread copied out and writes it, on the blocking pool, so that a slow disk holds up
//! neither the show nor the other background tasks.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use mcap::records::{MessageHeader, Metadata as FileMetadata};
use mcap::{Compression, WriteOptions};
use prost::Message;
use rasl_graph::mailbox::QueueReader;
use rasl_graph::{Counter, Problems};
use rasl_signal::{Metadata, PayloadType, RollingCounter, Tags, COUNTER};
use tokio::sync::oneshot;

use super::folder::Folder;
use super::message::{descriptor_set, details, Count, Recorded, SCHEMA_NAME};

/// The disk refused something: a missing or full disk, a folder rasl may not write to.
pub(super) const DISK_FAILED: &str = "recorder_disk_failed";

/// How long a written frame may wait in memory before it is on the disk: about what a crash or
/// a power cut loses. Also how long a disk that failed is left alone before it is tried again.
const FLUSH_AFTER: Duration = Duration::from_secs(2);

/// What is asked of the disk, as the log names it.
const OPEN: &str = "open";
const WRITE: &str = "write";
const TIDY: &str = "tidy";

/// What the show thread hands over, in order.
pub(super) enum Entry {
    /// Finish the file being written and start the next one.
    Open,
    /// Save one frame. A matrix's values are in the value ring.
    Frame(FrameEntry),
    /// Finish the file being written.
    Close,
}

/// One frame, without a matrix's values.
pub(super) struct FrameEntry {
    /// The index of the input it came from.
    pub(super) input: usize,
    pub(super) tick_time: f64,
    pub(super) timestamp: f64,
    pub(super) carried_over: bool,
    pub(super) topic: Arc<str>,
    pub(super) metadata: Arc<Metadata>,
    pub(super) data: Data,
}

/// A frame's payload, without a matrix's values.
pub(super) enum Data {
    Matrix {
        ty: &'static PayloadType,
        tags: Tags,
        rows: usize,
        columns: usize,
    },
    Count(RollingCounter),
}

/// The file being written.
struct Open {
    path: PathBuf,
    writer: mcap::Writer<BufWriter<File>>,
    /// The same file, to wait for the disk with.
    file: File,
    /// Each input's channel.
    channels: Vec<u16>,
    /// What to add to a time on rasl's clock, in nanoseconds, to get Unix time. Read once per
    /// file, so a correction of the computer's clock never reorders a file.
    to_unix_ns: i128,
    sequence: u32,
    /// Since when something has been waiting to be flushed.
    unflushed: Option<Instant>,
    /// How many frames wait to be flushed, those carried over left out: saved once they are on
    /// the disk, and not before.
    waiting: u64,
    /// How many bytes wait to be flushed, before compression.
    waiting_bytes: u64,
    /// Whether a flush ever succeeded: if not, there is nothing in the file worth keeping.
    holds_any: bool,
    /// Whether the next file has been asked for, this one being large enough.
    asked: bool,
}

impl Open {
    /// Put everything written so far on the disk.
    fn flush(&mut self) -> mcap::McapResult<()> {
        self.writer.flush()?;
        Ok(self.file.sync_data()?)
    }

    /// Complete the file and put it on the disk.
    fn finish(mut self) -> mcap::McapResult<()> {
        self.writer.finish()?;
        self.writer.into_inner().flush()?;
        Ok(self.file.sync_data()?)
    }

    fn unix_ns(&self, seconds: f64) -> u64 {
        #[allow(clippy::cast_possible_truncation)]
        let ns = (seconds * 1e9) as i128 + self.to_unix_ns;
        u64::try_from(ns).unwrap_or(0)
    }
}

/// Writes one recorder's files.
pub(super) struct Writer {
    pub(super) entries: QueueReader<Entry>,
    pub(super) values: rtrb::Consumer<f32>,
    pub(super) folder: Folder,
    /// The names of the inputs, in order.
    pub(super) inputs: Vec<String>,
    /// rasl's clock, the one frames and ticks are timed on.
    pub(super) clock: Box<dyn Fn() -> f64 + Send>,
    pub(super) span: tracing::Span,
    pub(super) written: Counter,
    pub(super) skipped: Counter,
    pub(super) problems: Problems,
    /// Set to have the show thread start a new file.
    pub(super) wanted: Arc<AtomicBool>,
    pub(super) state: State,
}

/// What a [`Writer`] has under way.
#[derive(Default)]
pub(super) struct State {
    open: Option<Open>,
    encoded: Vec<u8>,
    /// What the disk last refused: each is logged once, until it works again.
    failing: BTreeSet<&'static str>,
    /// When to ask for a new file, after a failure.
    retry: Option<Instant>,
}

impl Writer {
    /// Write until the recorder drops its ends, then finish the file and say so on `done`.
    pub(super) async fn run(mut self, done: oneshot::Sender<()>) {
        // Recordings may have passed their age while rasl was not running
        self = blocking(self, |writer| writer.tidy(true)).await;
        loop {
            let wake = self.wake_after();
            let first = tokio::select! {
                entry = self.entries.next() => match entry {
                    Some(entry) => Some(entry),
                    None => break,
                },
                () = sleep(wake) => None,
            };
            self = blocking(self, |writer| {
                if first.is_none() {
                    writer.tidy(false);
                }
                let mut next = first;
                while let Some(entry) = next {
                    writer.take(entry);
                    next = writer.entries.try_next();
                }
                writer.flush_if_due();
                writer.retry_if_due();
            })
            .await;
        }
        blocking(self, |writer| {
            writer.finish();
            writer.tidy(false);
        })
        .await;
        let _ = done.send(());
    }

    /// How long until something is due without a new entry: a flush, another try after a
    /// failure, or a recording's age.
    fn wake_after(&self) -> Option<Duration> {
        let flush = self
            .state
            .open
            .as_ref()
            .and_then(|open| open.unflushed)
            .map(|since| FLUSH_AFTER.saturating_sub(since.elapsed()));
        let expiry = self.folder.next_expiry().map(|at| {
            let left = at.duration_since(SystemTime::now()).unwrap_or_default();
            // A file that cannot be deleted is tried again, not in a loop without a pause
            left.max(FLUSH_AFTER)
        });
        let retry = self
            .state
            .retry
            .map(|at| at.saturating_duration_since(Instant::now()));
        [flush, expiry, retry].into_iter().flatten().min()
    }

    fn take(&mut self, entry: Entry) {
        match entry {
            Entry::Open => {
                self.finish();
                self.tidy(true);
                match self.open() {
                    Ok(open) => {
                        self.state.open = Some(open);
                        self.state.retry = None;
                        self.works(OPEN);
                    }
                    Err(e) => {
                        self.failed(OPEN, &e);
                        self.retry_later();
                    }
                }
            }
            Entry::Close => {
                self.finish();
                self.tidy(false);
            }
            Entry::Frame(frame) => self.save(&frame),
        }
    }

    fn open(&mut self) -> mcap::McapResult<Open> {
        let now = SystemTime::now();
        let clock = (self.clock)();
        let (path, file) = self.folder.create(now)?;
        let begun = self.begin(now, clock, path.clone(), file);
        if begun.is_err() {
            let _ = std::fs::remove_file(path);
        }
        begun
    }

    /// Write the start of a recording to its new, empty `file`.
    fn begin(
        &self,
        now: SystemTime,
        clock: f64,
        path: PathBuf,
        file: File,
    ) -> mcap::McapResult<Open> {
        let handle = file.try_clone()?;
        let mut writer = WriteOptions::new()
            .compression(Some(Compression::Zstd))
            // Compress here: one thread is plenty, and the default starts one per core
            .compression_threads(0)
            .library("rasl")
            .create(BufWriter::new(file))?;
        let schema = writer.add_schema(SCHEMA_NAME, "protobuf", &descriptor_set())?;
        let channels = self
            .inputs
            .iter()
            .map(|name| writer.add_channel(schema, name, "protobuf", &BTreeMap::new()))
            .collect::<Result<_, _>>()?;
        let since_epoch = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        writer.write_metadata(&FileMetadata {
            name: "clock".into(),
            metadata: BTreeMap::from([
                ("rasl_seconds".into(), clock.to_string()),
                ("unix_ns".into(), since_epoch.as_nanos().to_string()),
            ]),
        })?;
        #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
        let to_unix_ns = since_epoch.as_nanos() as i128 - (clock * 1e9) as i128;
        tracing::info!(parent: &self.span, path = %path.display(), "recording_started");
        Ok(Open {
            path,
            writer,
            file: handle,
            channels,
            to_unix_ns,
            sequence: 0,
            unflushed: None,
            waiting: 0,
            waiting_bytes: 0,
            holds_any: false,
            asked: false,
        })
    }

    /// Write one frame, taking its values out of the ring whatever becomes of it.
    fn save(&mut self, frame: &FrameEntry) {
        let mut message = Recorded {
            tick_time: frame.tick_time,
            timestamp: frame.timestamp,
            carried_over: frame.carried_over,
            topic: frame.topic.to_string(),
            metadata: details(&frame.metadata),
            ..Recorded::default()
        };
        match &frame.data {
            Data::Matrix {
                ty,
                tags,
                rows,
                columns,
            } => {
                let label = |tag: &Option<Arc<str>>| tag.as_deref().unwrap_or("").to_owned();
                message.payload_type = ty.class_name.into();
                message.color_model = label(&tags.model);
                message.color_encoding = label(&tags.encoding);
                message.rows = u32::try_from(*rows).unwrap_or(u32::MAX);
                message.columns = u32::try_from(*columns).unwrap_or(u32::MAX);
                let chunk = self
                    .values
                    .read_chunk(rows * columns)
                    .expect("a frame's values are in the ring before its entry");
                message.values = chunk.into_iter().collect();
            }
            Data::Count(count) => {
                message.payload_type = COUNTER.class_name.into();
                message.count = Some(Count {
                    value: count.value(),
                    modulus: count.modulus(),
                });
            }
        }
        // A frame carried over was counted when it was new
        let counted = u64::from(!frame.carried_over);
        let Some(open) = &mut self.state.open else {
            // Its file could not be made, or failed: a new one was or will be asked for
            self.skipped.add(counted);
            return;
        };
        self.state.encoded.clear();
        message
            .encode(&mut self.state.encoded)
            .expect("a Vec grows as needed");
        let header = MessageHeader {
            channel_id: open.channels[frame.input],
            sequence: open.sequence,
            log_time: open.unix_ns(frame.tick_time),
            publish_time: open.unix_ns(frame.timestamp),
        };
        open.sequence = open.sequence.wrapping_add(1);
        open.unflushed.get_or_insert_with(Instant::now);
        open.waiting += counted;
        let written = open
            .writer
            .write_to_known_channel(&header, &self.state.encoded);
        open.waiting_bytes += self.state.encoded.len() as u64;
        let much = open.waiting_bytes >= self.folder.file_size() / 2;
        match written {
            Err(e) => self.broke(&e),
            // Not left for the time it may wait, or a file could outgrow its share by then
            Ok(()) if much => self.flush(),
            Ok(()) => {}
        }
    }

    /// Put what has waited [`FLUSH_AFTER`] on the disk, and hold the folder to its limits.
    fn flush_if_due(&mut self) {
        let since = self.state.open.as_ref().and_then(|open| open.unflushed);
        if since.is_some_and(|since| since.elapsed() >= FLUSH_AFTER) {
            self.flush();
        }
    }

    /// Put what waits on the disk, ask for the next file if this one is large enough, and hold
    /// the folder to its limits.
    fn flush(&mut self) {
        let Some(open) = &mut self.state.open else {
            return;
        };
        open.unflushed = None;
        open.waiting_bytes = 0;
        match open.flush() {
            Ok(()) => {
                open.holds_any = true;
                self.written.add(std::mem::take(&mut open.waiting));
                let size = std::fs::metadata(&open.path).map_or(0, |about| about.len());
                if size >= self.folder.file_size() && !std::mem::replace(&mut open.asked, true) {
                    self.wanted.store(true, Ordering::Relaxed);
                }
                self.works(WRITE);
                self.tidy(false);
            }
            Err(e) => self.broke(&e),
        }
    }

    /// The file being written failed: give it up, and ask for a new one in a while.
    fn broke(&mut self, error: &mcap::McapError) {
        if let Some(open) = self.state.open.take() {
            self.lost(open.path, open.holds_any, open.waiting, error);
        }
    }

    /// The recording at `path` ends here, without the `waiting` frames that had not reached the
    /// disk. One that holds none is deleted: a full disk would collect one for every try.
    fn lost(&mut self, path: PathBuf, holds_any: bool, waiting: u64, error: &mcap::McapError) {
        self.skipped.add(waiting);
        if holds_any || std::fs::remove_file(&path).is_err() {
            self.folder.add(path);
        }
        self.failed(WRITE, error);
        self.retry_later();
    }

    fn retry_later(&mut self) {
        self.state.retry = Some(Instant::now() + FLUSH_AFTER);
    }

    /// Ask for a new file if it is time to, after a failure.
    fn retry_if_due(&mut self) {
        if self.state.retry.is_some_and(|at| at <= Instant::now()) {
            self.state.retry = None;
            self.wanted.store(true, Ordering::Relaxed);
        }
    }

    /// Finish the file being written, if any.
    fn finish(&mut self) {
        let Some(open) = self.state.open.take() else {
            return;
        };
        let (path, holds_any, waiting) = (open.path.clone(), open.holds_any, open.waiting);
        match open.finish() {
            Ok(()) => {
                self.written.add(waiting);
                self.folder.add(path);
                self.works(WRITE);
            }
            Err(e) => self.lost(path, holds_any, waiting, &e),
        }
    }

    /// Hold the folder to its limits, after listing it afresh if `scan`. An eighth, one file, is
    /// kept free for what is written before the next look: half a file waits at most before it
    /// is flushed, and the frame that reaches that is at most another half.
    fn tidy(&mut self, scan: bool) {
        let open = self
            .state
            .open
            .as_ref()
            .and_then(|open| std::fs::metadata(&open.path).ok())
            .map_or(0, |about| about.len());
        let scanned = if scan { self.folder.scan() } else { Ok(()) };
        match scanned.and_then(|()| {
            self.folder
                .trim(open + self.folder.file_size(), SystemTime::now())
        }) {
            Ok(()) => self.works(TIDY),
            Err(e) => self.failed(TIDY, &e.into()),
        }
    }

    fn works(&mut self, doing: &'static str) {
        if self.state.failing.remove(doing) {
            tracing::info!(parent: &self.span, doing, "recorder_disk_recovered");
        }
    }

    /// Count a failure, and log it unless the one before was logged and it has not worked since.
    fn failed(&mut self, doing: &'static str, error: &mcap::McapError) {
        self.problems.count(DISK_FAILED);
        if self.state.failing.insert(doing) {
            tracing::warn!(parent: &self.span, doing, error = %error, "{DISK_FAILED}");
        }
    }
}

/// Do `work` on the blocking pool. A panic there is this task's own.
async fn blocking(mut writer: Writer, work: impl FnOnce(&mut Writer) + Send + 'static) -> Writer {
    let worked = tokio::task::spawn_blocking(move || {
        work(&mut writer);
        writer
    });
    match worked.await {
        Ok(writer) => writer,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

/// Wait for `duration`; for ever when there is none.
async fn sleep(duration: Option<Duration>) {
    match duration {
        Some(duration) => tokio::time::sleep(duration).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests;
