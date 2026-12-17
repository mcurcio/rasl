//! Test nodes for the runtime's tests: one configurable [`Probe`] covers Python's Probe,
//! Sink, Pusher, Faulty, Step, PushSource and Reader.
#![allow(dead_code, missing_docs)]

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ndarray::Array2;
use rasl_graph::{
    CountSpec, Edge, InputPortSpec, Node, NodeContext, NodeError, OutputPortSpec, PortIo,
    PortSpecs, Pusher, TickContext, Wiring,
};
use rasl_runtime::{RunPlan, Runtime, RuntimeOptions, SimClock};
use rasl_signal::{Frame, MatrixPayload, Metadata, MATRIX};

/// What a probe saw, shared with the test.
#[derive(Debug, Default)]
pub struct Log {
    pub ticks: Vec<TickContext>,
    /// The first value of `in`, per pull.
    pub seen: Vec<Option<f32>>,
    /// The first value of `rate`, per pull (a feedback input).
    pub seen_rate: Vec<Option<f32>>,
    /// Every value of `in`, per pull.
    pub read: Vec<Option<Vec<f32>>>,
    pub starts: usize,
    pub stops: usize,
    pub end_ticks: Vec<u64>,
}

pub type SharedLog = Arc<Mutex<Log>>;

/// Work a probe runs inside its pull, after reading.
pub type During = Arc<Mutex<Option<Box<dyn FnMut() + Send>>>>;

/// How a probe writes its `out` port each pull.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Writes {
    /// The count of its pulls so far (Python's Probe).
    PullCount,
    /// Its tick number, two rows (Python's Step).
    TickNumber,
    /// Nothing.
    Nothing,
}

/// A configurable test node with an `in` input and an `out` output.
pub struct Probe {
    pub id: String,
    pub hz: Option<f64>,
    pub log: SharedLog,
    pub writes: Writes,
    /// While set, pull fails with "boom" (after recording the tick).
    pub broken: Arc<AtomicBool>,
    /// Fails to start this many times.
    pub start_failures: usize,
    pub max_errors: Option<u32>,
    /// Simulated work per pull.
    pub work: Option<(SimClock, f64)>,
    /// Push a rising value every this many seconds from a background task.
    pub push_every: Option<f64>,
    pub pushes: Arc<AtomicUsize>,
    /// Pushers handed out at start, for tests that push by hand.
    pub pusher: Arc<Mutex<Option<Pusher>>>,
    /// Called inside pull, after reading.
    pub during: During,
    /// Called at the start of `start`, before it can fail.
    pub on_start: During,
    /// Panics in `pull`, `pull_rate`, `start` or `end_tick` while set.
    pub pull_panics: Arc<AtomicBool>,
    pub rate_panics: Arc<AtomicBool>,
    pub start_panics: Arc<AtomicBool>,
    pub end_tick_panics: Arc<AtomicBool>,
    has_pull: bool,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    metadata: Metadata,
}

impl Probe {
    pub fn new(id: &str) -> Self {
        Self {
            id: id.into(),
            hz: None,
            log: SharedLog::default(),
            writes: Writes::PullCount,
            broken: Arc::default(),
            start_failures: 0,
            max_errors: None,
            work: None,
            push_every: None,
            pushes: Arc::default(),
            pusher: Arc::default(),
            during: Arc::default(),
            on_start: Arc::default(),
            pull_panics: Arc::default(),
            rate_panics: Arc::default(),
            start_panics: Arc::default(),
            end_tick_panics: Arc::default(),
            has_pull: true,
            inputs: PortSpecs::new([("in", InputPortSpec::new(&MATRIX))]),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&MATRIX).count(CountSpec::Fixed(1)),
            )]),
            metadata: Metadata::new(),
        }
    }

    /// A sink driving the runtime at `hz`.
    pub fn sink(id: &str, hz: f64) -> Self {
        Self {
            hz: Some(hz),
            ..Self::new(id)
        }
    }

    /// A push source: no pull of its own, `out` pushed.
    pub fn push_source(id: &str) -> Self {
        let mut probe = Self::new(id);
        probe.has_pull = false;
        probe.inputs = PortSpecs::empty();
        probe
    }

    /// A node whose `out` is pushed, which also pulls (Python's Pusher).
    pub fn pusher(id: &str, every: f64) -> Self {
        let mut probe = Self::new(id);
        probe.push_every = Some(every);
        probe.writes = Writes::Nothing;
        probe.outputs = PortSpecs::new([(
            "out",
            OutputPortSpec::new(&MATRIX)
                .count(CountSpec::Fixed(1))
                .pushed(),
        )]);
        probe
    }

    pub fn with_feedback(mut self) -> Self {
        self.inputs = PortSpecs::new([
            ("in", InputPortSpec::new(&MATRIX)),
            ("rate", InputPortSpec::new(&MATRIX).feedback()),
        ]);
        self
    }

    pub fn with_outputs(mut self, outputs: PortSpecs<OutputPortSpec>) -> Self {
        self.outputs = outputs;
        self
    }

    pub fn writes(mut self, writes: Writes) -> Self {
        self.writes = writes;
        self
    }

    /// Replace the input ports.
    pub fn set_inputs(&mut self, inputs: PortSpecs<InputPortSpec>) {
        self.inputs = inputs;
    }

    /// No input ports (a source).
    pub fn inputs_none(&mut self) {
        self.inputs = PortSpecs::empty();
    }

    /// Panic inside every pull.
    pub fn panicking(self) -> Self {
        self.pull_panics.store(true, Ordering::SeqCst);
        self
    }

    pub fn broken(self) -> Self {
        self.broken.store(true, Ordering::SeqCst);
        self
    }

    pub fn boxed(self) -> (String, Box<dyn Node>) {
        (self.id.clone(), Box::new(self))
    }
}

pub fn first(frame: Option<&Frame>) -> Option<f32> {
    frame.and_then(|f| f.payload().as_matrix().map(|m| m.data()[[0, 0]]))
}

pub fn values(frame: Option<&Frame>) -> Option<Vec<f32>> {
    frame.and_then(|f| f.payload().as_matrix().map(MatrixPayload::flatten))
}

pub fn matrix_frame(value: f32, rows: usize) -> Frame {
    Frame::new(
        "test",
        0.0,
        MatrixPayload::new(Array2::from_elem((rows, 1), value)),
    )
}

#[async_trait::async_trait]
impl Node for Probe {
    fn id(&self) -> &str {
        &self.id
    }
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }
    fn metadata(&self) -> &Metadata {
        &self.metadata
    }
    fn max_consecutive_errors(&self) -> Option<u32> {
        self.max_errors
    }
    fn pull_rate(&self, _wiring: &Wiring) -> Option<f64> {
        if self.rate_panics.load(Ordering::SeqCst) {
            panic!("1000 / an interval that is None");
        }
        self.hz
    }
    fn has_pull(&self) -> bool {
        self.has_pull
    }

    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        if let Some(on_start) = self.on_start.lock().unwrap().as_mut() {
            on_start();
        }
        if self.start_panics.load(Ordering::SeqCst) {
            panic!("start exploded");
        }
        let starts = {
            let mut log = self.log.lock().unwrap();
            log.starts += 1;
            log.starts
        };
        if starts <= self.start_failures {
            return Err(NodeError::new("address in use"));
        }
        *self.pusher.lock().unwrap() = ctx.pusher("out");
        if let Some(every) = self.push_every {
            let pusher = ctx.pusher("out").expect("out is pushed");
            let pushes = Arc::clone(&self.pushes);
            ctx.start_background(async move {
                loop {
                    let n = pushes.fetch_add(1, Ordering::SeqCst) + 1;
                    pusher.push(matrix_frame(n as f32, 1));
                    tokio::time::sleep(std::time::Duration::from_secs_f64(every)).await;
                }
            });
        }
        Ok(())
    }

    async fn stop(&mut self, _ctx: &NodeContext) -> Result<(), NodeError> {
        self.log.lock().unwrap().stops += 1;
        Ok(())
    }

    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let count = {
            let mut log = self.log.lock().unwrap();
            log.ticks.push(*tick);
            if self.inputs.contains("in") {
                let frame = io.read("in")?;
                log.seen.push(first(frame));
                log.read.push(values(frame));
            }
            if self.inputs.contains("rate") {
                log.seen_rate.push(first(io.read("rate")?));
            }
            log.ticks.len()
        };
        if let Some(during) = self.during.lock().unwrap().as_mut() {
            during();
        }
        if self.pull_panics.load(Ordering::SeqCst) {
            panic!("index out of bounds");
        }
        if self.broken.load(Ordering::SeqCst) {
            return Err(NodeError::new("boom"));
        }
        if let Some((clock, seconds)) = &self.work {
            clock.advance(*seconds);
        }
        match self.writes {
            Writes::PullCount => io.write("out", matrix_frame(count as f32, 1))?,
            Writes::TickNumber => io.write("out", matrix_frame(tick.tick as f32, 2))?,
            Writes::Nothing => {}
        }
        Ok(())
    }

    fn end_tick(&mut self, tick: &TickContext) {
        self.log.lock().unwrap().end_ticks.push(tick.tick);
        if self.end_tick_panics.load(Ordering::SeqCst) {
            panic!("end of tick exploded");
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// A plan of `nodes` in order, with `out -> in` edges.
pub fn plan(nodes: &[&str], edges: &[(&str, &str)]) -> RunPlan {
    let mut plan = RunPlan::new(nodes.iter().copied());
    for (source, target) in edges {
        plan = plan.connect(Edge::new(*source, "out", *target, "in"));
    }
    plan
}

pub fn runtime(plan: RunPlan, nodes: Vec<(String, Box<dyn Node>)>) -> Runtime {
    Runtime::new(plan, nodes, RuntimeOptions::default()).unwrap()
}

pub fn sim_runtime(
    plan: RunPlan,
    nodes: Vec<(String, Box<dyn Node>)>,
    clock: &SimClock,
    max_errors: Option<u32>,
) -> Runtime {
    Runtime::new(
        plan,
        nodes,
        RuntimeOptions {
            max_consecutive_errors: max_errors,
            clock: Some(Arc::new(clock.clone())),
        },
    )
    .unwrap()
}

/// Run for `seconds` of (paused or simulated) time.
pub async fn run_for(runtime: &mut Runtime, seconds: f64) {
    runtime.stop_after(seconds);
    runtime.run().await.unwrap();
}

pub fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}
