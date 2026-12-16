//! [`PortIo`]: how a node's `pull` reads and writes its ports.

use rasl_signal::{Frame, PayloadType};

use super::error::NodeError;

/// A node's ports during one pull. The runtime implements it.
///
/// Reading gives the frame the port holds this tick: its sources' frames, routed, sliced,
/// merged and coerced to what the port takes (Python's `InputPort.read`). Writing publishes
/// a frame on an output for this tick (Python's `OutputPort.write`). Frames share their data
/// copy-on-write, so a node may keep a frame it read, and may reuse the array of a frame it
/// published once no reader still holds it ([`PortIo::previous`]).
pub trait PortIo {
    /// The frame an input holds, or `None` if it has none (not connected, or nothing yet).
    ///
    /// # Errors
    /// If the node has no input of that name.
    fn read(&self, port: &str) -> Result<Option<&Frame>, NodeError>;

    /// Publish a frame on an output.
    ///
    /// # Errors
    /// If the node has no output of that name, or the frame's type is not what the port makes.
    fn write(&mut self, port: &str, frame: Frame) -> Result<(), NodeError>;

    /// The frame this output published last, for reusing its data (Python's
    /// `OutputPort.previous`). Taking it out lets [`rasl_signal::MatrixPayload::data_mut`]
    /// reuse the array when no reader holds it any more.
    fn take_previous(&mut self, port: &str) -> Option<Frame>;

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
