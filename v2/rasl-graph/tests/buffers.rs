//! Double-buffered outputs (Python's `TestOutputPortBuffers`, rasl-pd0.12): acquire, commit,
//! write and the runtime's publish, on [`OutputBuffers`] and through [`TestIo`].

use std::sync::Arc;

use rasl_graph::testing::alloc::{allocations, CountingAllocator};
use rasl_graph::testing::TestIo;
use rasl_graph::{FrameHeader, OutputBuffers, OutputPortSpec, PortIo, PortSpecs};
use rasl_signal::{
    Frame, MatrixPayload, Metadata, PayloadKind, PayloadType, Tags, BOOL, COUNTER, MATRIX,
};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

static RGB: PayloadType = PayloadType::plain(
    "RgbTestPayload",
    "rgbtest",
    Some(&MATRIX),
    Some(3),
    PayloadKind::Matrix,
);

static RGB_COLOR: PayloadType = PayloadType {
    model: Some("srgb"),
    ..PayloadType::plain(
        "RgbColorTest",
        "color",
        Some(&MATRIX),
        Some(3),
        PayloadKind::Matrix,
    )
};

fn header_of(ty: &'static PayloadType) -> FrameHeader {
    FrameHeader {
        topic: "t".into(),
        timestamp: 0.0,
        payload_type: ty,
        tags: Tags::default(),
        metadata: Arc::new(Metadata::new()),
    }
}

fn header() -> FrameHeader {
    header_of(&MATRIX)
}

/// Fill `rows` with `value`, commit, and publish if asked; the published frame.
fn commit(buffers: &mut OutputBuffers, value: f32, rows: usize, publish: bool) -> Option<Frame> {
    buffers.acquire((rows, 1)).buf.fill(value);
    buffers.commit(&header()).unwrap();
    publish.then(|| buffers.publish().expect("pending"))
}

fn values(frame: &Frame) -> Vec<f32> {
    frame
        .payload()
        .as_matrix()
        .unwrap()
        .data()
        .iter()
        .copied()
        .collect()
}

fn data_ptr(frame: &Frame) -> *const f32 {
    frame.payload().as_matrix().unwrap().data().as_ptr()
}

fn io_for(ty: &'static PayloadType) -> TestIo {
    TestIo::for_ports(
        &PortSpecs::<rasl_graph::InputPortSpec>::new(Vec::<(&str, _)>::new()),
        &PortSpecs::new([("out", OutputPortSpec::new(ty))]),
    )
}

#[test]
fn acquire_gives_a_contiguous_float32_view_with_the_payload_types_components() {
    let mut io = io_for(&RGB);
    let acquired = io.acquire("out", 4).unwrap();
    assert_eq!(acquired.buf.dim(), (4, 3));
    assert!(acquired.buf.is_standard_layout());
    assert_eq!(io_for(&MATRIX).acquire("out", 5).unwrap().buf.dim(), (5, 1));
    assert_eq!(
        io_for(&MATRIX)
            .acquire_with("out", 5, Some(2))
            .unwrap()
            .buf
            .dim(),
        (5, 2)
    );
}

#[test]
fn a_published_frame_is_unchanged_until_the_fill_after_the_next_publish() {
    // Rust differs here by design: a buffer a reader holds is never written over, so the
    // fill after the next publish gets another buffer and the held frame stays as it was.
    let mut buffers = OutputBuffers::default();
    let first = commit(&mut buffers, 1.0, 3, true).unwrap();
    commit(&mut buffers, 2.0, 3, true);
    assert_eq!(values(&first), [1.0; 3]);
    buffers.acquire((3, 1)).buf.fill(9.0);
    assert_eq!(values(&first), [1.0; 3]);
    assert_eq!(buffers.fallbacks(), 1);
}

#[test]
fn commits_before_a_publish_refill_one_buffer_and_the_last_is_published() {
    let mut buffers = OutputBuffers::default();
    let published = commit(&mut buffers, 1.0, 3, true).unwrap();
    let a = buffers.acquire((3, 1)).buf.as_ptr();
    buffers.commit(&header()).unwrap();
    let b = {
        let mut acquired = buffers.acquire((3, 1));
        acquired.buf.fill(3.0);
        acquired.buf.as_ptr()
    };
    buffers.commit(&header()).unwrap();
    assert_eq!(a, b); // the back buffer, refilled in place
    assert_eq!(values(&published), [1.0; 3]); // readers' frame untouched
    let frame = buffers.publish().unwrap();
    assert_eq!(values(&frame), [3.0; 3]);
    assert!(buffers.publish().is_none()); // nothing new: no publish, no swap
    assert_eq!(buffers.fallbacks(), 0);
}

#[test]
fn an_acquire_without_a_commit_publishes_nothing() {
    let mut buffers = OutputBuffers::default();
    let published = commit(&mut buffers, 1.0, 3, true).unwrap();
    commit(&mut buffers, 2.0, 3, false);
    buffers.acquire((3, 1)); // a refill started: the committed frame is no longer complete
    assert!(buffers.publish().is_none());
    assert_eq!(values(&published), [1.0; 3]);
}

#[test]
fn resizing_reuses_the_buffer_while_it_is_big_enough() {
    let mut buffers = OutputBuffers::default();
    let wide = buffers.acquire((4, 3)).buf.as_ptr();
    let narrow = buffers.acquire((6, 2));
    assert_eq!(wide, narrow.buf.as_ptr());
    assert!(narrow.buf.is_standard_layout());
}

#[test]
fn previous_is_the_published_frame_read_only() {
    let mut buffers = OutputBuffers::default();
    assert!(buffers.previous().is_none());
    commit(&mut buffers, 0.5, 3, true);
    {
        let mut acquired = buffers.acquire((3, 1));
        let previous = acquired.previous.expect("same shape");
        assert_eq!(previous.iter().copied().collect::<Vec<_>>(), [0.5; 3]);
        acquired.buf.assign(&(&previous * 0.5));
    }
    // within the pull, previous stays the published frame, even after a commit
    buffers.commit(&header()).unwrap();
    assert_eq!(
        buffers
            .previous()
            .unwrap()
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        [0.5; 3]
    );
    buffers.publish();
    buffers.acquire((3, 1));
    assert_eq!(
        buffers
            .previous()
            .unwrap()
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        [0.25; 3]
    );
    buffers.acquire((4, 1));
    assert!(buffers.previous().is_none()); // another shape
}

#[test]
fn a_written_frame_is_published_without_a_swap() {
    let mut buffers = OutputBuffers::default();
    let committed = commit(&mut buffers, 1.0, 3, true).unwrap();
    let own = Frame::new("t", 0.0, MatrixPayload::new(ndarray::Array2::zeros((3, 1))));
    buffers.write(own.clone());
    assert_eq!(data_ptr(&buffers.publish().unwrap()), data_ptr(&own));
    assert!(buffers.previous().is_none());
    assert_eq!(values(&committed), [1.0; 3]);
}

#[test]
fn a_commit_not_over_the_acquired_buffer_publishes_without_a_swap() {
    // In Rust a commit always uses the lent buffer; what publishes without a swap is a type
    // that reshapes the data, whose commit copies it (one column as 3-component colours).
    let mut buffers = OutputBuffers::default();
    let lent = {
        let mut acquired = buffers.acquire((3, 1));
        acquired.buf.fill(0.5);
        acquired.buf.as_ptr()
    };
    buffers.commit(&header_of(&RGB_COLOR)).unwrap();
    let frame = buffers.publish().unwrap();
    assert_eq!(frame.payload().as_matrix().unwrap().data().dim(), (1, 3));
    assert_ne!(data_ptr(&frame), lent);
    assert!(buffers.previous().is_none());
    assert!(buffers.commit(&header()).is_err()); // and a commit needs an acquire
}

#[test]
fn a_normalising_type_is_normalised_in_the_buffer_without_a_copy() {
    // Python's BoolPayload copies; here the buffer is normalised in place, and, as in
    // Python, there is no previous after the publish.
    let mut buffers = OutputBuffers::default();
    let header = header_of(&BOOL);
    let mut published = None;
    let mut tick = |buffers: &mut OutputBuffers| {
        let lent = {
            let mut acquired = buffers.acquire((64, 1));
            acquired.buf.fill(2.0);
            acquired.buf.as_ptr()
        };
        buffers.commit(&header).unwrap();
        published = buffers.publish();
        assert_eq!(data_ptr(published.as_ref().unwrap()), lent);
    };
    tick(&mut buffers);
    tick(&mut buffers);
    assert_eq!(allocations(|| (0..50).for_each(|_| tick(&mut buffers))), 0);
    assert_eq!(values(published.as_ref().unwrap()), [1.0; 64]);
    buffers.acquire((64, 1));
    assert!(buffers.previous().is_none());
}

#[test]
fn clear_drops_what_was_not_published() {
    let mut buffers = OutputBuffers::default();
    commit(&mut buffers, 1.0, 3, false);
    buffers.clear();
    assert!(buffers.publish().is_none());
    assert!(buffers.previous().is_none());
}

#[test]
fn commit_checks_the_payload_type_and_write_does_not() {
    let mut io = io_for(&MATRIX);
    io.acquire("out", 1).unwrap();
    let error = io.commit("out", &header_of(&COUNTER)).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("does not accept payload type RollingCounter"),
        "{error}"
    );
    let counter = Frame::new("t", 0.0, rasl_signal::RollingCounter::new(0, 10).unwrap());
    io.write("out", counter).unwrap();
    io.publish();
    assert_eq!(io.written("out").len(), 1);
}

#[test]
fn the_steady_state_allocates_and_frees_nothing() {
    let mut buffers = OutputBuffers::default();
    let header = header();
    let mut published = None;
    let mut tick = |buffers: &mut OutputBuffers, value: f32| {
        let mut acquired = buffers.acquire((512, 3));
        acquired.buf.fill(value);
        buffers.commit(&header).unwrap();
        // the runtime replaces what readers see: the frame before is dropped
        published = buffers.publish();
    };
    for i in 0..3 {
        tick(&mut buffers, i as f32);
    }
    let calls = allocations(|| {
        for i in 0..100 {
            tick(&mut buffers, i as f32);
        }
    });
    assert_eq!(calls, 0);
    assert_eq!(buffers.fallbacks(), 0);
}

#[test]
fn a_reader_holding_frames_costs_a_counted_fallback_and_the_buffer_returns() {
    let mut buffers = OutputBuffers::default();
    let first = commit(&mut buffers, 1.0, 2, true).unwrap();
    let second = commit(&mut buffers, 2.0, 2, true).unwrap();
    // both non-front buffers held: `first` by a reader, the front by `second`
    commit(&mut buffers, 3.0, 2, true);
    assert_eq!(buffers.fallbacks(), 1);
    drop((first, second));
    for value in 4..10 {
        commit(&mut buffers, value as f32, 2, true);
    }
    assert_eq!(buffers.fallbacks(), 1);
}
