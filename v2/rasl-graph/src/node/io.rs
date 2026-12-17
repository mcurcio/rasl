//! [`PortIo`]: how a node's `pull` reads and writes its ports.

use std::sync::Arc;

use ndarray::{ArrayView2, ArrayViewMut2};
use rasl_signal::{Frame, Metadata, PayloadType, Tags};

use super::error::NodeError;

/// What a committed frame carries besides its data: everything [`Frame`] holds but the
/// array, which is the port's buffer.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameHeader {
    /// The frame's topic.
    pub topic: Arc<str>,
    /// Its timestamp, on the runtime's clock.
    pub timestamp: f64,
    /// Its payload type; a matrix type.
    pub payload_type: &'static PayloadType,
    /// Its tags (a colour's model and encoding).
    pub tags: Tags,
    /// Its metadata (a node's own: `Arc::clone(self.base().metadata_arc())`).
    pub metadata: Arc<Metadata>,
}

/// An output's buffers for one write ([`PortIo::acquire`]).
#[derive(Debug)]
pub struct Acquired<'a> {
    /// The back buffer, `rows x components`, to fill; its contents are unspecified (the
    /// frame before last, or zeros), so write every value.
    pub buf: ArrayViewMut2<'a, f32>,
    /// The data this output last committed, read-only, when [`PortIo::previous`] has it and
    /// it has the shape asked for (Python drops it on a shape change).
    pub previous: Option<ArrayView2<'a, f32>>,
}

/// A node's ports during one pull. The runtime implements it.
///
/// Reading gives the frame the port holds this tick: its sources' frames, routed, sliced,
/// merged and coerced to what the port takes (Python's `InputPort.read`). An output is
/// double-buffered (Python's `OutputPort`): [`PortIo::acquire`] lends the back buffer to
/// fill, with the last committed frame beside it to read, and [`PortIo::commit`] publishes
/// it; [`PortIo::write`] publishes a frame the node built itself. Frames share their data
/// copy-on-write, so a node may keep a frame it read; a buffer a reader still holds is never
/// written over (`acquire` lends a fresh one then).
pub trait PortIo {
    /// The frame an input holds, or `None` if it has none (not connected, or nothing yet).
    ///
    /// # Errors
    /// If the node has no input of that name.
    fn read(&self, port: &str) -> Result<Option<&Frame>, NodeError>;

    /// Publish a frame the node built on an output. The frame's type is not checked here
    /// (as in Python); the plan's types and the readers' coercion decide what it may be.
    /// After a write the output has no [`PortIo::previous`].
    ///
    /// # Errors
    /// If the node has no output of that name.
    fn write(&mut self, port: &str, frame: Frame) -> Result<(), NodeError>;

    /// Lend an output's back buffer, `rows` elements of the port's width, to fill and then
    /// [`PortIo::commit`]; also the last committed frame, read-only. Allocates only when the
    /// shape changes or a reader still holds the back buffer.
    ///
    /// # Errors
    /// If the node has no output of that name, or its width is not known.
    fn acquire(&mut self, port: &str, rows: usize) -> Result<Acquired<'_>, NodeError>;

    /// Publish the buffer [`PortIo::acquire`] lent as a frame with `header`, which becomes
    /// the output's previous frame.
    ///
    /// # Errors
    /// If nothing was acquired on that output, or the data does not fit the header's type.
    fn commit(&mut self, port: &str, header: FrameHeader) -> Result<(), NodeError>;

    /// The data an output last committed (Python's `OutputPort.previous`): `None` before the
    /// first commit and after a [`PortIo::write`].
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
