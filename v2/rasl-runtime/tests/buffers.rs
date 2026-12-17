//! Double-buffered outputs (`PortIo::acquire`, `commit`, `previous`) as the runtime keeps
//! them: a port of `tests/graph/test_ports.py::TestOutputPortBuffers`, through a node's pull.

mod common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use common::{test_base, values};
use rasl_graph::{
    CountSpec, FrameHeader, InputPortSpec, Node, NodeError, OutputPortSpec, PortIo, PortSpecs,
    TickContext, Wiring,
};
use rasl_runtime::{RunPlan, Runtime, RuntimeOptions};
use rasl_signal::{Frame, PayloadKind, PayloadType, RollingCounter, Tags, COUNTER, MATRIX};

static RGB: PayloadType = PayloadType::plain(
    "RgbColorPayload",
    "srgb",
    Some(&MATRIX),
    Some(3),
    PayloadKind::Matrix,
);

/// One pull's work.
type Step = Box<dyn FnOnce(&mut dyn PortIo) -> Result<(), NodeError> + Send>;

/// A sink whose pulls run the steps it is given, one per pull.
struct Filler {
    steps: Arc<Mutex<VecDeque<Step>>>,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    base: rasl_graph::NodeBase,
}

#[async_trait::async_trait]
impl Node for Filler {
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }
    fn base(&self) -> &rasl_graph::NodeBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut rasl_graph::NodeBase {
        &mut self.base
    }
    fn pull_rate(&self, _wiring: &Wiring) -> Option<f64> {
        Some(10.0)
    }
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        match self.steps.lock().unwrap().pop_front() {
            Some(step) => step(io),
            None => Ok(()),
        }
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn header(ty: &'static PayloadType) -> FrameHeader {
    FrameHeader {
        topic: "t".into(),
        timestamp: 0.0,
        payload_type: ty,
        tags: Tags::default(),
        metadata: Arc::default(),
    }
}

/// Fill `rows` rows of `out` with `value` and commit them.
fn commit(io: &mut dyn PortIo, value: f32, rows: usize) -> Result<(), NodeError> {
    io.acquire("out", rows)?.buf.fill(value);
    io.commit("out", &header(&MATRIX))
}

struct Fixture {
    rt: Runtime,
    steps: Arc<Mutex<VecDeque<Step>>>,
    tick: u64,
}

impl Fixture {
    fn new(ty: &'static PayloadType) -> Self {
        let steps: Arc<Mutex<VecDeque<Step>>> = Arc::default();
        let node = Filler {
            steps: Arc::clone(&steps),
            inputs: PortSpecs::new(Vec::<(&str, InputPortSpec)>::new()),
            outputs: PortSpecs::new([("out", OutputPortSpec::new(ty).count(CountSpec::Fixed(3)))]),
            base: test_base("fill"),
        };
        let rt = Runtime::new(
            RunPlan::new(["fill"]),
            [("fill", Box::new(node) as Box<dyn Node>)],
            RuntimeOptions::default(),
        )
        .unwrap();
        Self { rt, steps, tick: 0 }
    }

    /// Run one pull of `step`, and return what `out` publishes after it.
    async fn pull(
        &mut self,
        step: impl FnOnce(&mut dyn PortIo) -> Result<(), NodeError> + Send + 'static,
    ) -> Option<Vec<f32>> {
        self.steps.lock().unwrap().push_back(Box::new(step));
        if self.tick == 0 {
            self.rt.start_nodes().await.unwrap();
        }
        let t = self.tick as f64 * 0.1;
        let tick = TickContext {
            tick: self.tick,
            t,
            dt: 0.0,
            wall_time: t,
        };
        self.rt.tick(&tick, &["fill"]).await;
        self.tick += 1;
        self.published()
    }

    fn published(&self) -> Option<Vec<f32>> {
        values(self.published_frame())
    }

    fn published_frame(&self) -> Option<&Frame> {
        self.rt
            .executor()
            .latest
            .get(&("fill".into(), "out".into()))
    }
}

/// What a step saw, for the test to check after the pull.
type Seen<T> = Arc<Mutex<Option<T>>>;

#[tokio::test]
async fn test_acquire_gives_a_buffer_with_the_payload_types_components() {
    for (ty, width) in [(&RGB, 3), (&MATRIX, 1)] {
        let mut f = Fixture::new(ty);
        let seen: Seen<(usize, usize)> = Arc::default();
        let s = Arc::clone(&seen);
        f.pull(move |io| {
            let acquired = io.acquire("out", 4)?;
            assert!(acquired.buf.is_standard_layout(), "contiguous, row-major");
            *s.lock().unwrap() = Some(acquired.buf.dim());
            Ok(())
        })
        .await;
        assert_eq!(*seen.lock().unwrap(), Some((4, width)), "{}", ty.class_name);
    }
}

#[tokio::test]
async fn test_a_published_frame_is_never_written_over() {
    // Python rewrites the published array at the fill after the next publish; a Rust
    // frame is shared, so a buffer a reader holds is never lent again (owner, 2026-12-17)
    let mut f = Fixture::new(&MATRIX);
    f.pull(|io| commit(io, 1.0, 3)).await;
    let first = f.published_frame().cloned();
    f.pull(|io| commit(io, 2.0, 3)).await;
    f.pull(|io| commit(io, 9.0, 3)).await;
    assert_eq!(values(first.as_ref()), Some(vec![1.0; 3]));
    assert_eq!(f.published(), Some(vec![9.0; 3]));
}

#[tokio::test]
async fn test_commits_in_one_pull_publish_the_last() {
    let mut f = Fixture::new(&MATRIX);
    let published = f
        .pull(|io| {
            commit(io, 2.0, 3)?;
            commit(io, 3.0, 3)
        })
        .await;
    assert_eq!(published, Some(vec![3.0; 3]));
}

#[tokio::test]
async fn test_an_acquire_without_a_commit_publishes_nothing() {
    let mut f = Fixture::new(&MATRIX);
    f.pull(|io| commit(io, 1.0, 3)).await;
    let published = f
        .pull(|io| {
            commit(io, 2.0, 3)?;
            io.acquire("out", 3)?; // a refill started: the committed frame is not complete
            Ok(())
        })
        .await;
    assert_eq!(published, Some(vec![1.0; 3]));
    assert_eq!(
        previous_next_pull(&mut f).await,
        Some(vec![1.0; 3]),
        "previous is the last published frame"
    );
}

/// What `previous` gives in the next pull.
async fn previous_next_pull(f: &mut Fixture) -> Option<Vec<f32>> {
    let seen: Seen<Option<Vec<f32>>> = Arc::default();
    let s = Arc::clone(&seen);
    f.pull(move |io| {
        *s.lock().unwrap() = Some(io.previous("out").map(|p| p.iter().copied().collect()));
        Ok(())
    })
    .await;
    let previous = seen.lock().unwrap().clone();
    previous.expect("pulled")
}

#[tokio::test]
async fn test_previous_is_the_published_frame_read_only() {
    let mut f = Fixture::new(&MATRIX);
    let seen: Seen<bool> = Arc::default();
    let s = Arc::clone(&seen);
    f.pull(move |io| {
        *s.lock().unwrap() = Some(io.previous("out").is_none());
        commit(io, 0.5, 3)
    })
    .await;
    assert_eq!(
        *seen.lock().unwrap(),
        Some(true),
        "no previous before the first commit"
    );
    // A node computes the next frame from the last: previous * 0.5
    f.pull(|io| {
        let mut acquired = io.acquire("out", 3)?;
        let previous = acquired.previous.expect("the last commit, same shape");
        acquired.buf.assign(&(&previous * 0.5));
        io.commit("out", &header(&MATRIX))
    })
    .await;
    let seen: Seen<(Option<Vec<f32>>, bool)> = Arc::default();
    let s = Arc::clone(&seen);
    f.pull(move |io| {
        let previous = io.previous("out").map(|p| p.iter().copied().collect());
        let other_shape = io.acquire("out", 4)?.previous.is_none();
        *s.lock().unwrap() = Some((previous, other_shape));
        Ok(())
    })
    .await;
    assert_eq!(
        *seen.lock().unwrap(),
        Some((Some(vec![0.25; 3]), true)),
        "previous is the last commit, and none for another shape"
    );
}

#[tokio::test]
async fn test_a_written_frame_is_published_and_leaves_no_previous() {
    let mut f = Fixture::new(&MATRIX);
    f.pull(|io| commit(io, 1.0, 3)).await;
    let committed = f.published_frame().cloned();
    let seen: Seen<bool> = Arc::default();
    let s = Arc::clone(&seen);
    let published = f
        .pull(move |io| {
            io.write("out", common::matrix_frame(0.0, 3))?;
            *s.lock().unwrap() = Some(io.previous("out").is_none());
            Ok(())
        })
        .await;
    assert_eq!(published, Some(vec![0.0; 3]));
    assert_eq!(
        *seen.lock().unwrap(),
        Some(false),
        "within the pull, previous is still the published frame"
    );
    assert_eq!(values(committed.as_ref()), Some(vec![1.0; 3]));
    let s = Arc::clone(&seen);
    f.pull(move |io| {
        *s.lock().unwrap() = Some(io.previous("out").is_none());
        Ok(())
    })
    .await;
    assert_eq!(
        *seen.lock().unwrap(),
        Some(true),
        "once the written frame is published there is no previous"
    );
}

#[tokio::test]
async fn test_a_commit_without_an_acquire_fails() {
    // Python publishes such a commit like a written frame; Rust's commit carries no data
    // of its own, so with nothing acquired there is nothing to publish
    let mut f = Fixture::new(&MATRIX);
    f.pull(|io| commit(io, 1.0, 3)).await;
    let seen: Seen<bool> = Arc::default();
    let s = Arc::clone(&seen);
    f.pull(move |io| {
        *s.lock().unwrap() = Some(io.commit("out", &header(&MATRIX)).is_err());
        Ok(())
    })
    .await;
    assert_eq!(*seen.lock().unwrap(), Some(true));
}

#[tokio::test]
async fn test_a_failed_pull_publishes_nothing_it_committed() {
    let mut f = Fixture::new(&MATRIX);
    f.pull(|io| commit(io, 1.0, 3)).await;
    let published = f
        .pull(|io| {
            commit(io, 2.0, 3)?;
            Err(NodeError::new("boom"))
        })
        .await;
    assert_eq!(published, Some(vec![1.0; 3]));
    assert_eq!(
        previous_next_pull(&mut f).await,
        Some(vec![1.0; 3]),
        "previous is the last published frame"
    );
}

#[tokio::test]
async fn test_a_node_that_commits_every_pull_reuses_its_buffers_once_warm() {
    let mut f = Fixture::new(&MATRIX);
    let mut arrays = std::collections::BTreeSet::new();
    for n in 0..20 {
        f.pull(move |io| commit(io, n as f32, 3)).await;
        let data = f
            .published_frame()
            .unwrap()
            .payload()
            .as_matrix()
            .unwrap()
            .shared_data();
        if n >= 2 {
            arrays.insert(Arc::as_ptr(data) as usize);
        }
    }
    assert_eq!(
        arrays.len(),
        2,
        "two arrays take turns: nothing is allocated per pull"
    );
}

#[tokio::test]
async fn test_commit_checks_the_payload_type_and_write_does_not() {
    let mut f = Fixture::new(&MATRIX);
    let seen: Seen<String> = Arc::default();
    let s = Arc::clone(&seen);
    f.pull(move |io| {
        io.acquire("out", 1)?;
        let error = io.commit("out", &header(&COUNTER)).unwrap_err();
        *s.lock().unwrap() = Some(error.to_string());
        let counter = RollingCounter::new(0, 10).unwrap();
        io.write("out", Frame::new("t", 0.0, counter))
    })
    .await;
    assert!(
        seen.lock()
            .unwrap()
            .as_deref()
            .is_some_and(|e| e.contains("RollingCounter")),
        "{seen:?}"
    );
    assert!(f
        .published_frame()
        .unwrap()
        .payload()
        .as_counter()
        .is_some());
}
