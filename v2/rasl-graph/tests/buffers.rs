//! Double-buffered outputs: acquire, commit and previous, as Python's `OutputPort`.

use std::sync::Arc;

use rasl_graph::testing::TestIo;
use rasl_graph::{FrameHeader, OutputBuffers, PortIo, PortSpecs};
use rasl_signal::{Metadata, Tags, MATRIX};

fn header() -> FrameHeader {
    FrameHeader {
        topic: "t".into(),
        timestamp: 1.5,
        payload_type: &MATRIX,
        tags: Tags::default(),
        metadata: Arc::new(Metadata::new()),
    }
}

#[test]
fn the_steady_state_reuses_two_buffers_and_shows_the_previous_frame() {
    let mut buffers = OutputBuffers::default();
    let first = {
        let acquired = buffers.acquire((2, 1));
        assert!(acquired.previous.is_none());
        let mut buf = acquired.buf;
        buf.fill(1.0);
        buf.as_ptr()
    };
    let one = buffers.commit().unwrap();
    drop(one); // the reader let go
    let second = {
        let acquired = buffers.acquire((2, 1));
        assert_eq!(acquired.previous.unwrap()[[0, 0]], 1.0);
        let mut buf = acquired.buf;
        buf.fill(2.0);
        buf.as_ptr()
    };
    assert_ne!(first, second);
    buffers.commit().unwrap();
    // the first buffer is free again: the third acquire reuses it
    let third = buffers.acquire((2, 1)).buf.as_ptr();
    assert_eq!(third, first);
}

#[test]
fn a_held_buffer_is_never_written_over_and_a_shape_change_drops_previous() {
    let mut buffers = OutputBuffers::default();
    buffers.acquire((2, 1)).buf.fill(1.0);
    let held = buffers.commit().unwrap();
    buffers.acquire((2, 1)).buf.fill(2.0);
    buffers.commit().unwrap();
    buffers.acquire((2, 1)).buf.fill(3.0);
    assert_eq!(held[[0, 0]], 1.0);
    buffers.commit().unwrap();
    assert!(buffers.acquire((3, 1)).previous.is_none());
}

#[test]
fn a_commit_needs_an_acquire_and_a_write_forgets_previous() {
    let mut buffers = OutputBuffers::default();
    assert!(buffers.commit().is_err());
    buffers.acquire((1, 1));
    buffers.commit().unwrap();
    assert!(buffers.previous().is_some());
    buffers.forget_previous();
    assert!(buffers.previous().is_none());
}

#[test]
fn test_io_publishes_committed_frames() {
    let outputs = PortSpecs::new([(
        "out",
        rasl_graph::OutputPortSpec::new(&MATRIX).components(3),
    )]);
    let mut io = TestIo::for_ports(&PortSpecs::empty(), &outputs);
    io.acquire("out", 2).unwrap().buf.fill(0.5);
    io.commit("out", header()).unwrap();
    let frame = io.last("out").unwrap();
    assert_eq!(frame.timestamp(), 1.5);
    assert_eq!(frame.payload().as_matrix().unwrap().data().dim(), (2, 3));
    assert_eq!(io.previous("out").unwrap()[[1, 2]], 0.5);
    assert!(io.commit("out", header()).is_err());
    assert!(io.acquire("nope", 1).is_err());
}

#[test]
fn a_failed_pull_returns_previous_to_the_last_published_frame() {
    let mut buffers = OutputBuffers::default();
    buffers.acquire((1, 1)).buf.fill(1.0);
    buffers.commit().unwrap();
    buffers.mark_published();
    buffers.acquire((1, 1)).buf.fill(2.0);
    buffers.commit().unwrap();
    buffers.discard_unpublished();
    assert_eq!(buffers.previous().unwrap()[[0, 0]], 1.0);
    // a write after the published commit is undone too
    buffers.forget_previous();
    buffers.discard_unpublished();
    assert_eq!(buffers.previous().unwrap()[[0, 0]], 1.0);
    // an acquire without a commit is forgotten
    buffers.acquire((1, 1));
    buffers.discard_unpublished();
    assert!(buffers.commit().is_err());
}
