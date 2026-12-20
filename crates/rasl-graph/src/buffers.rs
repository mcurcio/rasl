//! [`OutputBuffers`]: an output's double buffer (Python's `FrameBuffers`), shared by the
//! runtime's ports and [`crate::testing::TestIo`], so both lend and publish by the same rules.
//!
//! Two sides use it. A node, through [`crate::PortIo`], fills the back buffer
//! ([`OutputBuffers::acquire`]) and marks it complete ([`OutputBuffers::commit`]), or hands
//! over a frame it built ([`OutputBuffers::write`]). The runtime makes the complete frame
//! visible ([`OutputBuffers::publish`], after the pull for a pulled output, at the next
//! tick's start for a pushed one) or drops it ([`OutputBuffers::clear`], after a failed
//! pull). Publishing is the only point where the buffers swap, so within a pull
//! [`OutputBuffers::previous`] is the published frame, however often the node commits.

use std::sync::Arc;

use ndarray::{Array2, ArrayView2};
use rasl_signal::{Frame, MatrixPayload};

use crate::node::error::NodeError;
use crate::node::io::{Acquired, FrameHeader};

/// An output's buffers: the front (published; readers may hold it), the back (lent to the
/// node) and a spare (a third buffer, only ever made when a reader still held the back).
///
/// In the steady state nothing allocates, frees, locks or makes a system call: buffers are
/// `Arc`s kept for good, lent through `Arc::get_mut`, and only grow (a smaller shape reuses
/// the same memory, as Python's flat arrays do). A buffer is allocated when an output first
/// commits, when it needs more values than it has held, and when every buffer but the front
/// is still held by a reader (a frame kept past the next publish): that last case is
/// counted ([`OutputBuffers::fallbacks`]). A payload type that normalises values
/// (`validate`, `BoolPayload`) is normalised in the buffer at commit, without a copy; as in
/// Python (which copies), there is no `previous` after its publish. One that reshapes the data (a single column committed as
/// a fixed-width colour) copies it and is published without a swap.
///
/// In debug builds every acquired buffer is filled with NaN, so a node that leaves values
/// unwritten shows it (Python's `DebugFrameBuffers`); in release builds the values are the
/// frame before last, or zeros.
#[derive(Debug, Default)]
pub struct OutputBuffers {
    front: Option<Arc<Array2<f32>>>,
    back: Option<Arc<Array2<f32>>>,
    spare: Option<Arc<Array2<f32>>>,
    pending: Option<Frame>,
    ready: bool,
    swap: bool,
    keeps_previous: bool,
    acquired: bool,
    shape: (usize, usize),
    published_shape: (usize, usize),
    previous_ok: bool,
    fallbacks: u64,
}

fn unique(buffer: &mut Option<Arc<Array2<f32>>>) -> bool {
    buffer.as_mut().is_some_and(|b| Arc::get_mut(b).is_some())
}

impl OutputBuffers {
    /// Lend the back buffer as `shape` (rows, components), with the published frame beside
    /// it when it has that shape (see [`OutputBuffers::previous`]). Drops a commit or write
    /// not yet published: a buffer being refilled is not complete (Python's `acquire`).
    pub fn acquire(&mut self, shape: (usize, usize)) -> Acquired<'_> {
        self.pending = None;
        self.ready = false;
        if !unique(&mut self.back) {
            if unique(&mut self.spare) {
                std::mem::swap(&mut self.back, &mut self.spare);
            } else {
                if self.back.is_some() {
                    self.fallbacks += 1;
                }
                // Keep the held buffer as the spare: once its reader lets go, it is reused.
                let held = self.back.replace(Arc::new(Array2::zeros(shape)));
                if held.is_some() {
                    self.spare = held;
                }
            }
        }
        let back = Arc::get_mut(self.back.as_mut().expect("set above")).expect("unique");
        if back.dim() != shape {
            let (mut values, _) = std::mem::take(back).into_raw_vec_and_offset();
            values.resize(shape.0 * shape.1, 0.0);
            *back = Array2::from_shape_vec(shape, values).expect("sized above");
        }
        #[cfg(debug_assertions)]
        back.fill(f32::NAN);
        self.shape = shape;
        self.acquired = true;
        let previous = self
            .front
            .as_deref()
            .filter(|_| self.previous_ok && self.published_shape == shape)
            .map(Array2::view);
        Acquired {
            buf: back.view_mut(),
            previous,
        }
    }

    /// Mark the lent buffer complete, as a frame with `header`, to publish (replacing any
    /// commit or write not yet published). Clones the header's fields; allocates nothing
    /// unless the header's type reshapes the data (then the copy is published without a
    /// swap, as Python publishes a frame not over the buffer).
    ///
    /// # Errors
    /// If nothing was acquired since the last commit, or the data does not fit the type.
    pub fn commit(&mut self, header: &FrameHeader) -> Result<(), NodeError> {
        if !self.acquired {
            return Err(NodeError::new("commit() needs an acquire() first"));
        }
        let ty = header.payload_type;
        let back = self.back.as_mut().expect("acquired");
        // A normalising type (BoolPayload) is normalised in the buffer itself, so it is
        // published with a swap and nothing is copied. Only a reshaping one copies.
        let in_place = MatrixPayload::normalize_in_place(
            ty,
            Arc::get_mut(back).expect("an acquired buffer is unique"),
        )
        .map_err(|e| NodeError::new(e.to_string()))?;
        let back = Arc::clone(back);
        let payload = if in_place {
            MatrixPayload::shared_normalized(ty, back, header.tags.clone())
        } else {
            MatrixPayload::shared(ty, back, header.tags.clone())
        }
        .map_err(|e| NodeError::new(e.to_string()))?;
        let swap = self
            .back
            .as_ref()
            .is_some_and(|b| Arc::ptr_eq(b, payload.shared_data()));
        self.acquired = false;
        self.pending = Some(Frame::with_all(
            Arc::clone(&header.topic),
            header.timestamp,
            payload,
            Arc::clone(&header.metadata),
        ));
        self.ready = true;
        self.swap = swap;
        // Python copies a normalising type's data, so its previous is None after the
        // publish; the buffer here swaps (no copy) but keeps that rule.
        self.keeps_previous = swap && ty.validate.is_none();
        Ok(())
    }

    /// Set a frame the node built to publish, without a swap: after its publish there is no
    /// previous frame.
    pub fn write(&mut self, frame: Frame) {
        self.acquired = false;
        self.pending = Some(frame);
        self.ready = true;
        self.swap = false;
    }

    /// Runtime: drop what was committed or written and not published (a failed pull).
    pub fn clear(&mut self) {
        self.pending = None;
        self.ready = false;
        self.acquired = false;
    }

    /// Runtime: make the pending frame the published one and return it; `None` (and no
    /// swap) if nothing complete is pending. Swaps the buffers only for a committed frame
    /// over the back buffer.
    pub fn publish(&mut self) -> Option<Frame> {
        if !std::mem::take(&mut self.ready) {
            return None;
        }
        let frame = self.pending.take();
        if self.swap {
            std::mem::swap(&mut self.front, &mut self.back);
            self.published_shape = self.shape;
        }
        self.previous_ok = self.swap && self.keeps_previous;
        frame
    }

    /// The published data, read-only, shaped as the latest acquire: `None` before the first
    /// committed publish, after a publish of a written (or normalised) frame, and when the
    /// latest acquire asked for another shape.
    pub fn previous(&self) -> Option<ArrayView2<'_, f32>> {
        self.front
            .as_deref()
            .filter(|_| self.previous_ok && self.published_shape == self.shape)
            .map(Array2::view)
    }

    /// Whether a commit or write waits to be published.
    pub fn is_pending(&self) -> bool {
        self.ready
    }

    /// How many times an acquire allocated because a reader still held every buffer but
    /// the front (a frame kept past the next publish): the real-time escape hatch, for
    /// stats.
    pub fn fallbacks(&self) -> u64 {
        self.fallbacks
    }
}
