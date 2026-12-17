//! The show's steady state allocates and frees nothing: a chain of nodes that fill their
//! outputs in place, a source pushed from another thread, and an open resource's end-of-tick
//! hook, ticked as the show thread ticks them (statistics included: `tick_due` publishes
//! them every 0.1 s).

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rasl_graph::testing::alloc::allocations;
use rasl_graph::{
    BaseNodeConfig, Edge, EndOfTick, FrameHeader, InputPortSpec, Node, NodeBase, NodeContext,
    NodeError, OutputPortSpec, PortIo, PortSpecs, Pusher, ResourceKey, TickContext, Wiring,
};
use rasl_signal::{Frame, MatrixPayload, Tags, MATRIX};

use crate::clock::{Clock, SimClock};
use crate::plan::RunPlan;
use crate::runtime::{Runtime, RuntimeOptions};
use crate::show::ShowMode;

const ROWS: usize = 64;

/// Adds one to its input (or fills zeros), in place; a sink when it has a rate.
struct Step {
    hz: Option<f64>,
    header: FrameHeader,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    base: NodeBase,
}

impl Step {
    fn new(id: &str, hz: Option<f64>) -> Self {
        let base = NodeBase::new(&BaseNodeConfig {
            id: id.into(),
            metadata: Default::default(),
            max_consecutive_errors: None,
        });
        Self {
            hz,
            header: FrameHeader {
                topic: "x".into(),
                timestamp: 0.0,
                payload_type: &MATRIX,
                tags: Tags::default(),
                metadata: Arc::clone(base.metadata_arc()),
            },
            inputs: PortSpecs::new([("in", InputPortSpec::new(&MATRIX))]),
            outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX))]),
            base,
        }
    }
}

#[async_trait::async_trait]
impl Node for Step {
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }
    fn base(&self) -> &NodeBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut NodeBase {
        &mut self.base
    }
    fn pull_rate(&self, _: &Wiring) -> Option<f64> {
        self.hz
    }
    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        // Read through a borrow: an owned copy of the input would clone its Arcs only, but
        // a node need not even do that
        let mut sum = 0.0;
        if let Some(m) = io.read("in")?.and_then(|f| f.payload().as_matrix()) {
            sum = m.data().sum();
        }
        let acquired = io.acquire("out", ROWS)?;
        let mut buf = acquired.buf;
        buf.fill(sum + 1.0);
        self.header.timestamp = tick.t;
        io.commit("out", &self.header)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// A source with no pull: its output is pushed from another thread, and it holds a
/// resource with an end-of-tick hook.
struct Pushed {
    pusher: Arc<Mutex<Option<Pusher>>>,
    lease: Option<rasl_graph::Lease>,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    base: NodeBase,
}

struct Hook;

impl EndOfTick for Hook {
    fn end_tick(&self, _tick: &TickContext) -> Result<(), rasl_graph::ResourceError> {
        Ok(())
    }
}

#[async_trait::async_trait]
impl Node for Pushed {
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }
    fn base(&self) -> &NodeBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut NodeBase {
        &mut self.base
    }
    fn has_pull(&self) -> bool {
        false
    }
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        *self.pusher.lock().unwrap() = ctx.pusher("out");
        let key = ResourceKey {
            kind: "test.hook".into(),
            params: Vec::new(),
        };
        let lease = ctx
            .acquire(
                key,
                Box::new(|| {
                    Box::pin(async {
                        Ok(Arc::new(()) as rasl_graph::node::context::SharedResource)
                    })
                }),
                Box::new(|_| Box::pin(async {})),
            )
            .await
            .map_err(|e| NodeError::new(e.0))?;
        lease.on_end_tick(Arc::new(Hook));
        self.lease = Some(lease);
        Ok(())
    }
    async fn stop(&mut self, _ctx: &NodeContext) -> Result<(), NodeError> {
        if let Some(lease) = self.lease.take() {
            lease.release().await;
        }
        Ok(())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[test]
fn test_the_steady_show_loop_allocates_and_frees_nothing() {
    let tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let clock = SimClock::new();
    let ids = ["pushed", "a", "b", "c", "sink"];
    let mut plan = RunPlan::new(ids);
    plan = plan.connect(Edge::new("pushed", "out", "a", "in"));
    for pair in ids[1..].windows(2) {
        plan = plan.connect(Edge::new(pair[0], "out", pair[1], "in"));
    }
    let pusher: Arc<Mutex<Option<Pusher>>> = Arc::default();
    let mut nodes: Vec<(String, Box<dyn Node>)> = vec![(
        "pushed".into(),
        Box::new(Pushed {
            pusher: Arc::clone(&pusher),
            lease: None,
            inputs: PortSpecs::empty(),
            outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX))]),
            base: NodeBase::new(&BaseNodeConfig {
                id: "pushed".into(),
                metadata: Default::default(),
                max_consecutive_errors: None,
            }),
        }),
    )];
    for id in &ids[1..] {
        let hz = (*id == "sink").then_some(100.0);
        nodes.push(((*id).into(), Box::new(Step::new(id, hz))));
    }
    let options = RuntimeOptions {
        clock: Some(Arc::new(clock.clone()) as Arc<dyn Clock>),
        show: ShowMode::Inline,
        ..RuntimeOptions::default()
    };
    let mut rt = Runtime::new(plan, nodes, options).unwrap();
    tokio.block_on(rt.start_nodes()).unwrap();

    // Another thread pushes all along, as an I/O task would
    let stop = Arc::new(AtomicBool::new(false));
    let pushing = {
        let (stop, pusher) = (Arc::clone(&stop), pusher.lock().unwrap().clone().unwrap());
        std::thread::spawn(move || {
            let mut n = 0.0;
            while !stop.load(Ordering::Relaxed) {
                let data = ndarray::Array2::from_elem((ROWS, 1), n);
                let payload = MatrixPayload::new(data);
                pusher.push(Frame::new("p", n as f64, payload));
                n += 1.0;
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        })
    };

    let show = rt.show_mut();
    let mut due = show.due_times(false);
    let mut sinks = crate::timing::DueSinks::default();
    let run = |show: &mut crate::show::Show,
               due: &mut crate::timing::DueTimes,
               sinks: &mut crate::timing::DueSinks,
               ticks: usize| {
        for _ in 0..ticks {
            let target = due.next_into(sinks).expect("a driver");
            clock.advance(target - clock.now());
            show.tick_due(target, sinks.as_slice(), due);
            std::thread::sleep(std::time::Duration::from_micros(300));
        }
    };
    // Warm up: buffers, maps and statistics reach their size
    run(show, &mut due, &mut sinks, 50);
    let calls = allocations(|| run(show, &mut due, &mut sinks, 300));
    stop.store(true, Ordering::Relaxed);
    pushing.join().unwrap();
    assert_eq!(calls, 0, "allocator calls in 300 steady ticks");
    tokio.block_on(rt.stop_nodes());
}
