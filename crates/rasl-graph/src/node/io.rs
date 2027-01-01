//! [`PortIo`]: how a node's `pull` reads and writes its ports.

use std::sync::Arc;

use ndarray::{ArrayView2, ArrayViewMut2};
use rasl_signal::{Frame, Metadata, PayloadType, Tags};

use super::error::NodeError;

/// What a committed frame carries besides its data: everything [`Frame`] holds but the
/// array, which is the port's buffer. Build it once (in `start`, or when a setting changes)
/// and pass it by reference to every [`PortIo::commit`], changing only `timestamp`: commit
/// clones the `Arc`s, which allocates nothing, where building a topic every tick would.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameHeader {
    /// The frame's topic.
    pub topic: Arc<str>,
    /// Its timestamp, on the runtime's clock.
    pub timestamp: f64,
    /// Its payload type; a matrix type the port produces.
    pub payload_type: &'static PayloadType,
    /// Its tags (a colour's model and encoding).
    pub tags: Tags,
    /// Its metadata (a node's own: `Arc::clone(self.base().metadata_arc())`).
    pub metadata: Arc<Metadata>,
}

/// An output's buffers for one fill ([`PortIo::acquire`]).
#[derive(Debug)]
pub struct Acquired<'a> {
    /// The back buffer, `rows x components`, to fill. Its contents are unspecified (the
    /// frame before last, zeros, or NaN in debug builds): write every value.
    pub buf: ArrayViewMut2<'a, f32>,
    /// The published frame's data, read-only, when it has the shape asked for: the same as
    /// [`PortIo::previous`] after this acquire, borrowed beside `buf` so a node can compute
    /// the new frame from the last in one pass (`buf = previous * 0.9`).
    pub previous: Option<ArrayView2<'a, f32>>,
}

/// A node's ports during one pull. The runtime implements it; [`crate::testing::TestIo`]
/// implements it for tests.
///
/// Reading gives the frame the port holds this tick: its sources' frames, routed, sliced,
/// merged and coerced to what the port takes (Python's `InputPort.read`).
///
/// An output is double-buffered as Python's `OutputPort` is ([`crate::OutputBuffers`]):
/// [`PortIo::acquire`] lends the back buffer, [`PortIo::commit`] marks it complete, and the
/// runtime publishes it after the pull (a pushed output: at the next tick's start). So
/// within a pull [`PortIo::previous`] stays the published frame, a second commit refills
/// the same buffer, and an acquire after a commit withdraws that commit. A failed pull
/// publishes nothing. [`PortIo::write`] publishes a frame the node built instead.
///
/// Real time: acquire and commit allocate nothing in the steady state (see
/// [`crate::OutputBuffers`] for when they do). `write` needs a frame the node built, which
/// usually means an allocation per pull: fine for a node that does not run on a real-time
/// path, and the reason to prefer acquire and commit.
///
/// Borrowing: `acquire` borrows the ports mutably, so a node cannot hold an input's view
/// while it fills an output, or fill two outputs at once. Clone the input's [`Frame`]
/// first (it shares its data: no copy), or fill one output after another.
pub trait PortIo {
    /// The frame an input holds, or `None` if it has none (not connected, or nothing yet).
    ///
    /// # Errors
    /// If the node has no input of that name.
    fn read(&self, port: &str) -> Result<Option<&Frame>, NodeError>;

    /// For a listener ([`crate::Node::listens`]): whether a source of this input published in
    /// this tick, even a frame equal to the last one. `false` when the frame the port holds is
    /// from an earlier tick. For any other node the runtime does not tell the two apart, and
    /// this is whether the port holds a frame (the default).
    ///
    /// # Errors
    /// If the node has no input of that name.
    fn updated(&self, port: &str) -> Result<bool, NodeError> {
        Ok(self.read(port)?.is_some())
    }

    /// Set a frame the node built to publish on an output, replacing any commit. The frame's
    /// type is not checked here (as in Python); the plan's types and the readers' coercion
    /// decide what it may be. After its publish the output has no [`PortIo::previous`].
    ///
    /// # Errors
    /// If the node has no output of that name.
    fn write(&mut self, port: &str, frame: Frame) -> Result<(), NodeError>;

    /// Lend an output's back buffer, `rows` elements of the port's width; see
    /// [`PortIo::acquire_with`].
    ///
    /// # Errors
    /// If the node has no output of that name, or its width is not known.
    fn acquire(&mut self, port: &str, rows: usize) -> Result<Acquired<'_>, NodeError> {
        self.acquire_with(port, rows, None)
    }

    /// Lend an output's back buffer as `rows x components` (the port's width when
    /// `components` is `None`) to fill and then [`PortIo::commit`], with the published
    /// frame beside it. Withdraws a commit or write of this pull on that output.
    ///
    /// # Errors
    /// If the node has no output of that name, or `components` is `None` and the port's
    /// width is not known.
    fn acquire_with(
        &mut self,
        port: &str,
        rows: usize,
        components: Option<usize>,
    ) -> Result<Acquired<'_>, NodeError>;

    /// Mark the buffer [`PortIo::acquire`] lent complete, as a frame with `header`, to be
    /// published after the pull (replacing an earlier commit or write of this pull).
    ///
    /// # Errors
    /// If nothing was acquired on that output since its last commit, the port does not
    /// produce the header's type (Python's "does not accept payload type"), or the data
    /// does not fit the type.
    fn commit(&mut self, port: &str, header: &FrameHeader) -> Result<(), NodeError>;

    /// The published data of an output (Python's `OutputPort.previous`), shaped as its
    /// latest acquire: `None` before the first committed publish, after a written frame's
    /// publish, and when the latest acquire asked for another shape.
    fn previous(&self, port: &str) -> Option<ArrayView2<'_, f32>>;

    /// Whether an input has at least one edge in the plan.
    fn connected(&self, port: &str) -> bool;

    /// The payload type the plan carries on an output (Python's `OutputPort.carries`): the
    /// type the plan resolved for it, else the type the port's spec makes. A node whose output
    /// type follows its inputs (Math) reads it to pick the type it writes. `None` when the
    /// caller does not know; the default.
    fn carries(&self, port: &str) -> Option<&'static PayloadType> {
        let _ = port;
        None
    }
}
