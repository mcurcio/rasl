//! Frames the show thread lets go of, freed on the control side.
//!
//! A frame's data is reference counted. Most frames the show drops are still held
//! elsewhere (an output's buffers keep theirs), and dropping them only counts down. A frame
//! made on another thread, such as a push that a slower reader still held after its slot
//! handed the frame back to the pusher, can be held by the show alone: dropping it there
//! would free memory on the show thread. [`Trash::discard`] sends such a frame to the
//! control side through a bounded queue instead, and counts the ones it had to free itself
//! because the queue was full.

use std::sync::Arc;

use rasl_signal::{Frame, Payload};

/// How many frames can wait for the control side to free them.
pub(crate) const TRASH_CAPACITY: usize = 1024;

/// The show's end: where it puts frames it lets go of.
pub(crate) struct Trash {
    tx: rtrb::Producer<Frame>,
    freed_here: u64,
}

/// The control side's end: frees what the show put in the trash.
pub(crate) struct TrashBin {
    rx: rtrb::Consumer<Frame>,
}

/// A trash for the show and its bin for the control side.
pub(crate) fn trash() -> (Trash, TrashBin) {
    let (tx, rx) = rtrb::RingBuffer::new(TRASH_CAPACITY);
    (Trash { tx, freed_here: 0 }, TrashBin { rx })
}

impl Trash {
    /// Let go of `frame`. One whose data is held elsewhere is dropped here: sending it away
    /// would keep its data from going back to the output that lent it. One whose data only
    /// it holds goes to the control side; when the queue is full it is freed here, and
    /// counted. So is one whose data is shared but whose topic, metadata or tags it alone
    /// holds (a node that builds a new header every pull).
    pub(crate) fn discard(&mut self, frame: Frame) {
        match frees_on_drop(&frame) {
            Frees::Nothing => {}
            Frees::Header => self.freed_here += 1,
            Frees::Data => {
                if let Err(rtrb::PushError::Full(frame)) = self.tx.push(frame) {
                    self.freed_here += 1;
                    drop(frame);
                }
            }
        }
    }

    /// Frames whose memory the show freed itself, since the runtime was made.
    pub(crate) fn freed_here(&self) -> u64 {
        self.freed_here
    }
}

impl TrashBin {
    /// Free every frame waiting. Returns how many.
    pub(crate) fn empty(&mut self) -> usize {
        let mut n = 0;
        while self.rx.pop().is_ok() {
            n += 1;
        }
        n
    }
}

/// What dropping a frame would free.
enum Frees {
    Nothing,
    /// Its topic, metadata or a tag, but not its data.
    Header,
    /// Its data.
    Data,
}

fn frees_on_drop(frame: &Frame) -> Frees {
    let last = |count: usize| count == 1;
    let mut header =
        last(Arc::strong_count(frame.topic_arc())) || last(Arc::strong_count(frame.metadata_arc()));
    if let Payload::Matrix(matrix) = frame.payload() {
        if last(Arc::strong_count(matrix.shared_data())) {
            return Frees::Data;
        }
        let tags = matrix.tags();
        header = header
            || tags
                .model
                .as_ref()
                .is_some_and(|t| last(Arc::strong_count(t)))
            || tags
                .encoding
                .as_ref()
                .is_some_and(|t| last(Arc::strong_count(t)));
    }
    if header {
        Frees::Header
    } else {
        Frees::Nothing
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rasl_signal::MatrixPayload;

    fn frame() -> Frame {
        Frame::new("t", 0.0, MatrixPayload::new(ndarray::Array2::zeros((2, 1))))
    }

    #[test]
    fn a_frame_held_elsewhere_is_dropped_in_place() {
        let (mut trash, mut bin) = trash();
        let held = frame();
        trash.discard(held.clone());
        assert_eq!(bin.empty(), 0);
        assert_eq!(trash.freed_here(), 0);
    }

    #[test]
    fn a_frame_whose_data_is_shared_is_dropped_here_and_its_own_header_counted() {
        let (mut trash, mut bin) = trash();
        let held = frame();
        trash.discard(Frame::new("own", 0.0, held.payload().clone()));
        assert_eq!(bin.empty(), 0);
        assert_eq!(trash.freed_here(), 1);
    }

    #[test]
    fn a_frame_held_nowhere_else_goes_to_the_bin() {
        let (mut trash, mut bin) = trash();
        trash.discard(frame());
        assert_eq!(bin.empty(), 1);
        assert_eq!(trash.freed_here(), 0);
    }

    #[test]
    fn a_full_bin_frees_here_and_counts() {
        let (mut trash, mut bin) = trash();
        for _ in 0..=TRASH_CAPACITY {
            trash.discard(frame());
        }
        assert_eq!(trash.freed_here(), 1);
        assert_eq!(bin.empty(), TRASH_CAPACITY);
    }
}
