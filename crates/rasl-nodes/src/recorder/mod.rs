//! `Recorder`: saves what other nodes publish to disk, beside the connections that drive the
//! show.
//!
//! ```text
//! node Recorder takes {
//!     ports { picture; palette; }
//!     max_size 10GB;
//!     connect camera picture;
//!     connect look palette;
//! }
//! ```
//!
//! - this file: the settings, the node, and the show thread's side;
//! - `writer`: the background task that writes the files;
//! - [`folder`]: where they go and when they are deleted;
//! - [`message`]: what one saved frame holds.

pub mod folder;
pub mod message;
mod writer;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration as StdDuration;

use rasl_graph::mailbox::{queue, Queue};
use rasl_graph::ports::names::{is_port_name, names_of_block};
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, Counter, InputPortSpec, Node,
    NodeConfigError, NodeContext, NodeCount, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo,
    PortSpecs, Problems, TickContext,
};
use rasl_signal::{Frame, Payload, BOOL, FRAME_PAYLOAD};
use rasl_units::{DataSize, Duration};
use serde::Deserialize;
use tokio::sync::oneshot;

use crate::support::{check, node_accessors, parse, schema, NodeBase};
use folder::{recordings_dir, Folder, RECORDINGS_DIR};
use writer::{Data, Entry, FrameEntry, Writer, DISK_FAILED};

/// The input that switches the recording.
const ON: &str = "on";

/// No folder is set, so nothing is recorded.
const NO_FOLDER: &str = "recorder_no_folder";
/// A frame was not saved because `on` has never had a value.
const SWITCH_UNSET: &str = "recorder_switch_unset";

/// A frame was not saved because it has more values than a file has room for.
const FRAME_TOO_LARGE: &str = "recorder_frame_too_large";

/// The smallest `max_size`: an eighth of it, one file, still takes a picture of some size.
const MIN_SIZE: u64 = 1_000_000;

/// How long one file covers, in seconds of the show's clock.
const FILE_SECONDS: f64 = 60.0;

/// How many frames may wait for the disk.
const ENTRIES: usize = 4096;

/// The most values that may wait for the disk: 4 MiB of them. Seven seconds of a 48 x 27 RGB
/// picture at 37 a second. A small `max_size` lowers it ([`most_waiting`]).
const VALUES: usize = 1 << 20;

/// How long a stop waits for the disk before it gives up on finishing the file.
const STOP_PATIENCE: StdDuration = StdDuration::from_secs(5);

/// How many values may wait for the disk: [`VALUES`], or half of a small `max_size`. A disk that
/// catches up puts all of them in one file, and that file and the next must be within the limit.
fn most_waiting(max_size: u64) -> usize {
    values_in(max_size / 2)
}

/// The most values one frame may have: half a file's, as the room kept free allows for
/// (`Writer::tidy`).
fn largest_frame(folder: &Folder) -> usize {
    values_in(folder.file_size() / 2)
}

/// How many values take `bytes`, [`VALUES`] at most.
fn values_in(bytes: u64) -> usize {
    usize::try_from(bytes / size_of::<f32>() as u64).map_or(VALUES, |values| values.min(VALUES))
}

/// A `Recorder` node's settings.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecorderConfig {
    /// The settings every node has (read by [`crate::support::parse`]).
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// The inputs to record, by name.
    #[serde(deserialize_with = "names_of_block")]
    #[schemars(
        description = "The inputs to record, as a block of names: ports { picture; palette; }. Each takes any output, and is recorded under its name",
        length(min = 1)
    )]
    pub ports: Vec<String>,
    /// The most disk space this recorder's files may take together.
    #[schemars(
        description = "The most disk space the recordings may take (e.g. '10GB'); the oldest files are deleted to stay within it"
    )]
    pub max_size: DataSize,
    /// How long a file is kept after it was finished; for as long as it fits when not given.
    #[serde(default)]
    #[schemars(
        description = "Delete a recording this long after it was made (e.g. '7d'); by default only max_size deletes"
    )]
    pub keep: Option<Duration>,
}

crate::support::with_base!(RecorderConfig);

impl RecorderConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a value that does not fit, no ports, a name that is no port name,
    /// is `on`, or is given twice, a `max_size` under 1MB, or a `keep` of zero.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let config: Self = parse(value)?;
        check::min_length("ports", config.ports.len(), 1)?;
        let mut seen = BTreeSet::new();
        for name in &config.ports {
            let wrong = if !is_port_name(name) {
                "is not a port name: a letter or _, then letters, digits and _"
            } else if name == ON {
                "is taken: it is the input that switches the recording"
            } else if !seen.insert(name) {
                "is given twice"
            } else {
                continue;
            };
            return Err(NodeConfigError::field("ports", format!("'{name}' {wrong}")));
        }
        if config.max_size.bytes() < MIN_SIZE {
            return Err(NodeConfigError::field(
                "max_size",
                format!("max_size must be at least 1MB (got {})", config.max_size),
            ));
        }
        if config.keep.is_some_and(|keep| !keep.is_nonzero()) {
            return Err(NodeConfigError::field(
                "keep",
                "keep must be longer than 0s; leave it out to keep recordings while they fit",
            ));
        }
        Ok(config)
    }
}

/// Saves each frame published on its inputs, of any type, unconverted. A listener
/// ([`Node::listens`]): it runs no other node and changes nothing any of them computes.
///
/// `pull` copies each new frame into memory set aside at the start; the background task writes
/// it. What does not fit there, because the disk is behind, is not saved, and is counted as
/// skipped.
pub struct RecorderNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    ports: Vec<String>,
    max_size: u64,
    keep: Option<StdDuration>,
    folder: Option<PathBuf>,
    tape: Option<Tape>,
    finished: Option<oneshot::Receiver<()>>,
    offered: Counter,
    written: Counter,
    skipped: Counter,
    problems: Problems,
}

/// The show thread's ends of what goes to the disk.
struct Tape {
    entries: Queue<Entry>,
    values: rtrb::Producer<f32>,
    /// The most values a frame may have to be saved.
    largest: usize,
    /// When the file being recorded was started, on the runtime's clock; `None` while off.
    started: Option<f64>,
    /// The inputs whose current frame the file being recorded still has to open with.
    carry: Vec<bool>,
    /// Set by the writing task when it needs a new file: the one it was writing is large
    /// enough, or failed. Only this side can open one, with every input's current frame.
    wanted: Arc<AtomicBool>,
}

impl Tape {
    /// Hand `frame` of input `input` to the disk. Whether it fitted.
    fn put(&mut self, input: usize, frame: &Frame, tick_time: f64, carried_over: bool) -> bool {
        // Checked first, since the values must be there before their entry is
        if self.entries.is_full() {
            return false;
        }
        let data = match frame.payload() {
            Payload::Matrix(m) => {
                if m.data().len() > self.largest {
                    return false;
                }
                let Ok(chunk) = self.values.write_chunk_uninit(m.data().len()) else {
                    return false;
                };
                chunk.fill_from_iter(m.data().iter().copied());
                Data::Matrix {
                    ty: m.payload_type(),
                    tags: m.tags().clone(),
                    rows: m.data().nrows(),
                    columns: m.data().ncols(),
                }
            }
            Payload::Counter(count) => Data::Count(*count),
        };
        let entry = Entry::Frame(FrameEntry {
            input,
            tick_time,
            timestamp: frame.timestamp(),
            carried_over,
            topic: Arc::clone(frame.topic_arc()),
            metadata: Arc::clone(frame.metadata_arc()),
            data,
        });
        self.entries.put(entry).is_ok()
    }

    /// Be recording at `now`: start a file if there is none or this one has run its time.
    /// Whether a file is being recorded; the next tick tries again.
    fn roll(&mut self, now: f64) -> bool {
        // Taken before the file is asked for, so that a later request is never the one cleared
        let wanted = self.wanted.swap(false, Ordering::Relaxed);
        let over = wanted || self.started.is_none_or(|at| now - at >= FILE_SECONDS);
        if over {
            if self.entries.put(Entry::Open).is_ok() {
                self.started = Some(now);
                self.carry.fill(true);
            } else if wanted {
                self.wanted.store(true, Ordering::Relaxed);
            }
        }
        self.started.is_some()
    }

    /// Be off: end the file being recorded, if there is one; the next tick tries again.
    fn close(&mut self) {
        if self.started.is_some() && self.entries.put(Entry::Close).is_ok() {
            self.started = None;
        }
    }
}

impl RecorderNode {
    /// A node from its settings, recording under `folder` (nothing when `None`).
    pub fn new(config: &RecorderConfig, folder: Option<PathBuf>) -> Self {
        let mut inputs = PortSpecs::empty();
        for name in &config.ports {
            inputs.push(
                name.clone(),
                InputPortSpec::new(&FRAME_PAYLOAD).describe(format!("Recorded as '{name}'")),
            );
        }
        inputs.push(
            ON,
            InputPortSpec::new(&BOOL)
                .count(CountSpec::Fixed(1))
                .describe("Record while true; not connected: always"),
        );
        Self {
            base: NodeBase::new(&config.base),
            inputs,
            outputs: PortSpecs::empty(),
            ports: config.ports.clone(),
            max_size: config.max_size.bytes(),
            keep: config
                .keep
                .map(|keep| StdDuration::from_secs_f64(keep.seconds().min(1e12))),
            folder,
            tape: None,
            finished: None,
            offered: Counter::default(),
            written: Counter::default(),
            skipped: Counter::default(),
            problems: Problems::new(&[NO_FOLDER, SWITCH_UNSET, DISK_FAILED, FRAME_TOO_LARGE]),
        }
    }

    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        let config = RecorderConfig::parse(config)?;
        Ok(Box::new(Self::new(&config, recordings_dir())))
    }

    /// Whether to record now. `on`'s latest value decides; before it has one, off.
    fn is_on(io: &dyn PortIo) -> Result<Option<bool>, NodeError> {
        if !io.connected(ON) {
            return Ok(Some(true));
        }
        Ok(io
            .read(ON)?
            .and_then(|frame| frame.payload().as_matrix())
            .map(|m| m.data().iter().any(|&v| v != 0.0)))
    }
}

#[async_trait::async_trait]
impl Node for RecorderNode {
    node_accessors!();

    /// External: it writes to the disk.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::External
    }

    fn listens(&self) -> bool {
        true
    }

    /// Set the memory aside and start the task that writes. Touches no disk, so a missing one
    /// does not keep the show from starting.
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        ctx.report(NodeCount::FramesOffered, &self.offered);
        ctx.report(NodeCount::FramesSent, &self.written);
        ctx.report(NodeCount::FramesSkipped, &self.skipped);
        self.problems.report(ctx);
        let Some(root) = &self.folder else {
            self.problems.count(NO_FOLDER);
            tracing::warn!(parent: &ctx.span, "{NO_FOLDER}: nothing is recorded, because {RECORDINGS_DIR} names no folder");
            return Ok(());
        };
        let folder = Folder::new(root, self.base.id(), self.max_size, self.keep);
        let waiting = most_waiting(self.max_size);
        let largest = largest_frame(&folder);
        let (entries, taken) = queue(ENTRIES, ctx.bell());
        let (mut values, mut read) = rtrb::RingBuffer::new(waiting);
        // Touch every page here, so the show thread never waits for the system to give one
        if let Ok(all) = values.write_chunk(waiting) {
            all.commit_all();
        }
        if let Ok(all) = read.read_chunk(waiting) {
            all.commit_all();
        }
        let clock = ctx.clone();
        let wanted = Arc::new(AtomicBool::new(false));
        let writer = Writer {
            entries: taken,
            values: read,
            folder,
            inputs: self.ports.clone(),
            clock: Box::new(move || clock.now()),
            span: ctx.span.clone(),
            written: self.written.clone(),
            skipped: self.skipped.clone(),
            problems: self.problems.clone(),
            wanted: Arc::clone(&wanted),
            state: writer::State::default(),
        };
        let (done, finished) = oneshot::channel();
        ctx.start_background(writer.run(done));
        self.finished = Some(finished);
        self.tape = Some(Tape {
            entries,
            values,
            largest,
            started: None,
            carry: vec![false; self.ports.len()],
            wanted,
        });
        Ok(())
    }

    /// Copy what was published in this tick out to the writing task, and the current frame of
    /// every input when a file starts.
    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(tape) = &mut self.tape else {
            return Ok(());
        };
        let on = Self::is_on(io)?;
        if on != Some(true) {
            tape.close();
            if on.is_none() {
                for port in &self.ports {
                    if io.updated(port)? {
                        self.problems.count(SWITCH_UNSET);
                    }
                }
            }
            return Ok(());
        }
        // The tick's time on the clock every frame is stamped with
        let now = tick.wall_time;
        let recording = tape.roll(now);
        for (i, port) in self.ports.iter().enumerate() {
            let updated = io.updated(port)?;
            if updated {
                self.offered.inc();
            }
            if !updated && !tape.carry[i] {
                continue;
            }
            let Some(frame) = io.read(port)? else {
                continue;
            };
            if recording && tape.put(i, frame, now, !updated) {
                tape.carry[i] = false;
            } else if updated {
                self.skipped.inc();
                let values = frame.payload().as_matrix().map_or(0, |m| m.data().len());
                if values > tape.largest {
                    self.problems.count(FRAME_TOO_LARGE);
                }
            }
        }
        Ok(())
    }

    /// Let the writing task write what it has and finish its file.
    async fn stop(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        self.tape = None;
        if let Some(finished) = self.finished.take() {
            if tokio::time::timeout(STOP_PATIENCE, finished).await.is_err() {
                tracing::warn!(parent: &ctx.span, "recorder_stopped_before_the_disk_was_done");
            }
        }
        Ok(())
    }
}

register_node!(NodeType::new(
    "RecorderNode",
    NodeKind::Sink,
    RecorderNode::build,
    schema::<RecorderConfig>
)
.with_aliases(&["Recorder"]));

#[cfg(test)]
mod tests;
