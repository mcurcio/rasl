//! A preview's answer and its error union.

use rasl_config::{ConfigError, FilesVersion};
use rasl_graph::{GraphError, PortKey, SeekRefusal};
use rasl_runtime::RuntimeError;
use rasl_signal::Frame;

use crate::draft::DraftError;

/// Frames of each output asked for.
#[derive(Debug, Clone)]
pub struct PreviewAnswer {
    /// The files version previewed (the request's base).
    pub version: FilesVersion,
    /// The sample times, root show seconds from a fresh start.
    pub times: Vec<f64>,
    /// One per output asked for, in the order asked.
    pub outputs: Vec<OutputAnswer>,
}

/// One output's frames, or why it has none.
#[derive(Debug, Clone)]
pub struct OutputAnswer {
    /// The output.
    pub output: PortKey,
    /// One entry per sample time: the frame the output made then, `None` when it made none
    /// (its node or one upstream failed that tick). `Err` when it is not previewed.
    pub frames: Result<Vec<Option<Frame>>, SeekRefusal>,
}

/// Why a preview gave no answer.
#[derive(Debug, thiserror::Error)]
pub enum PreviewError {
    /// The files changed since the client looked, or cannot be read or loaded.
    #[error(transparent)]
    Draft(#[from] DraftError),
    /// The files load but do not build.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// The cut plan could not be put together (a capture node refused its connection).
    #[error(transparent)]
    Graph(#[from] GraphError),
    /// A node the preview needs failed to start.
    #[error(transparent)]
    Start(#[from] RuntimeError),
    /// A newer request took this one's place while it waited.
    #[error("a newer preview replaced this one")]
    Superseded,
    /// The frames passed the byte limit ([`crate::MAX_FRAME_BYTES`]); ask for fewer
    /// outputs or samples.
    #[error("the preview passed {limit_bytes} bytes of frames: ask for fewer outputs or samples")]
    TooLarge {
        /// The limit.
        limit_bytes: usize,
    },
    /// The preview panicked inside rasl (a bug: in a draft source, a build, a node or a
    /// capture). The worker caught it and goes on: a later request is previewed as usual.
    #[error("the preview failed inside rasl (a bug; please report it): {message}")]
    Panicked {
        /// The panic's message.
        message: String,
    },
    /// The worker thread ended before answering (its executor could not be built): the
    /// job's answer writer was dropped unanswered, which wakes the job. Every later request
    /// gets it too.
    #[error("the preview worker stopped")]
    WorkerStopped,
}
