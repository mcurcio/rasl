//! [`OutputBuffers`]: an output's double buffer, shared by the runtime's ports and
//! [`crate::testing::TestIo`], so both lend and publish buffers by the same rules.

use std::sync::Arc;

use ndarray::{Array2, ArrayView2};

use crate::node::error::NodeError;
use crate::node::io::Acquired;

/// An output's buffers: the front (the data last committed, which readers may hold) and the
/// back (lent to the node to fill). A commit makes the back the new front; the old front
/// becomes the next back once no reader holds it, else the next acquire allocates. In the
/// steady state nothing is allocated.
#[derive(Debug, Default)]
pub struct OutputBuffers {
    front: Option<Arc<Array2<f32>>>,
    back: Option<Array2<f32>>,
    spare: Option<Arc<Array2<f32>>>,
    previous_valid: bool,
    acquired: bool,
    published: Option<Arc<Array2<f32>>>,
    published_valid: bool,
}

impl OutputBuffers {
    /// Lend the back buffer of `shape` (rows, components), with the front beside it when it
    /// is still the previous frame and has that shape.
    pub fn acquire(&mut self, shape: (usize, usize)) -> Acquired<'_> {
        if self.back.as_ref().is_none_or(|b| b.dim() != shape) {
            let reclaimed = self
                .spare
                .take()
                .and_then(|spare| Arc::try_unwrap(spare).ok())
                .filter(|b| b.dim() == shape);
            self.back = Some(reclaimed.unwrap_or_else(|| Array2::zeros(shape)));
        }
        self.acquired = true;
        let previous = self
            .front
            .as_deref()
            .filter(|front| self.previous_valid && front.dim() == shape)
            .map(Array2::view);
        Acquired {
            buf: self.back.as_mut().expect("set above").view_mut(),
            previous,
        }
    }

    /// Publish the lent buffer: it becomes the front, and the data to put in the frame.
    ///
    /// # Errors
    /// If nothing was acquired since the last commit.
    pub fn commit(&mut self) -> Result<Arc<Array2<f32>>, NodeError> {
        if !self.acquired {
            return Err(NodeError::new("commit without acquire"));
        }
        self.acquired = false;
        let data = Arc::new(self.back.take().expect("acquired"));
        self.spare = self.front.replace(Arc::clone(&data));
        self.previous_valid = true;
        Ok(data)
    }

    /// The data last committed, unless a write came after it.
    pub fn previous(&self) -> Option<ArrayView2<'_, f32>> {
        self.front
            .as_deref()
            .filter(|_| self.previous_valid)
            .map(Array2::view)
    }

    /// A frame was written instead: there is no previous frame until the next commit.
    pub fn forget_previous(&mut self) {
        self.previous_valid = false;
    }

    /// The runtime published this pull's frames: what the output holds now is what
    /// [`OutputBuffers::discard_unpublished`] returns to.
    pub fn mark_published(&mut self) {
        self.published = self.front.clone();
        self.published_valid = self.previous_valid;
    }

    /// The pull failed and its frames are not published: forget any acquire, commit or write
    /// since [`OutputBuffers::mark_published`], so the next pull's previous is the last
    /// published frame, as in Python.
    pub fn discard_unpublished(&mut self) {
        self.acquired = false;
        let unpublished = std::mem::replace(&mut self.front, self.published.clone());
        if let Some(data) = unpublished {
            if !self.front.as_ref().is_some_and(|f| Arc::ptr_eq(f, &data)) {
                self.spare = Some(data);
            }
        }
        self.previous_valid = self.published_valid;
    }
}
