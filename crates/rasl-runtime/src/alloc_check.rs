//! The show's steady state allocates and frees nothing: a chain of nodes that fill their
//! outputs in place, a source pushed from another thread, and an open resource's end-of-tick
//! hook, ticked as the show thread ticks them (statistics included: `tick_due` publishes
//! them every 0.1 s). The second check runs a plan the graph builder made, with a back
//! edge, sinks at three rates (one reading the pushed source more slowly than it is pushed),
//! sliced sources merged into one input (plain and colour), a node that fails every pull,
//! late ticks and the report interval, logging into the show thread's rings, set up as on its
//! own thread. Every node here fills its output in place: this checks the runtime's own
//! per-tick work, not any shipped node.
//!
//! Not covered, because they allocate by design: a port that coerces to a type that
//! normalises or reshapes values, or converts colours to a device model (rasl-r4a, waiting
//! on rasl-c9r); nodes that build a new array or header every pull, which most shipped
//! nodes still do (rasl-r7t, rasl-c9r); a failing node's own error value (its `String`) and a
//! panic's message; and plan updates (rasl-s7d). The failing node here fails with a static
//! message, so a runtime that copied the message on every failure would be caught.
//!
//! The steady check also reads the show's clock table from another thread all along, and
//! ticks while yet another holds the readers' lock: the show takes no lock to publish it. It
//! counts each table into the mailbox that wakes the control side on the show thread, too.
//!
//! The third check runs nodes that fail and recover in turn: the events they write for the
//! control side (`crate::ledger`) cost the tick no allocation either; draining them does,
//! on the control side, between the measured ticks.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rasl_graph::testing::alloc::allocations;
use rasl_graph::{
    BaseNodeConfig, CountSpec, Edge, EndOfTick, FrameHeader, GraphBuilder, InputPortSpec, Node,
    NodeBase, NodeContext, NodeError, OutputPortSpec, PortIo, PortSpecs, Pusher, ResourceKey,
    Slice, TickContext, Wiring,
};
use rasl_signal::{
    Frame, MatrixPayload, Payload, PayloadCoercionError, PayloadKind, PayloadType, Tags, MATRIX,
};

use crate::clock::{Clock, SimClock};
use crate::plan::RunPlan;
use crate::runtime::{Runtime, RuntimeOptions};
use crate::show::ShowMode;

const ROWS: usize = 64;

// Colour types as rasl-color declares them (its RGB's from_data retypes and tags the data);
// rasl-color is not a dependency of the runtime

fn colour_from_data(
    _: &'static PayloadType,
    m: &MatrixPayload,
) -> Result<Payload, PayloadCoercionError> {
    let tags = Tags {
        model: Some(Arc::from("srgb")),
        encoding: m.tags().encoding.clone(),
    };
    MatrixPayload::of_type(&RGB, m.data().clone(), tags)
        .map(Payload::Matrix)
        .map_err(|e| PayloadCoercionError::new(e.0))
}

static COLOR: PayloadType = PayloadType {
    from_data: Some(colour_from_data),
    coerced_type: Some(|ty, other| if other.is_a(ty) { ty } else { &RGB }),
    ..PayloadType::plain(
        "ColorPayload",
        "color",
        Some(&MATRIX),
        Some(3),
        PayloadKind::Matrix,
    )
};

static RGB: PayloadType = PayloadType {
    from_data: Some(colour_from_data),
    model: Some("srgb"),
    ..PayloadType::plain(
        "RgbColorPayload",
        "color",
        Some(&COLOR),
        Some(3),
        PayloadKind::Matrix,
    )
};

/// Adds one to the sum of its inputs (or fills ones), in place; a sink when it has a rate.
/// One that fails does so every pull, with a static message (allocates nothing).
pub(crate) struct Step {
    hz: Option<f64>,
    names: Vec<&'static str>,
    fails: bool,
    /// Fails on five ticks, then succeeds on five, in turn.
    flaky: bool,
    /// Listens (`Node::listens`): reads its inputs and writes nothing.
    listens: bool,
    /// Says it is easing (`Node::fading`) whenever asked.
    eases: bool,
    header: FrameHeader,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    base: NodeBase,
}

impl Step {
    pub(crate) fn new(id: &str, hz: Option<f64>) -> Self {
        let base = NodeBase::new(&BaseNodeConfig {
            id: id.into(),
            metadata: Default::default(),
            max_consecutive_errors: None,
        });
        Self {
            hz,
            names: vec!["in"],
            fails: false,
            flaky: false,
            listens: false,
            eases: false,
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
    fn listens(&self) -> bool {
        self.listens
    }
    fn fading(&self) -> bool {
        self.eases
    }
    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        if self.fails || (self.flaky && (tick.tick / 5).is_multiple_of(2)) {
            return Err(NodeError::new("failed on purpose"));
        }
        // Read through a borrow: an owned copy of the input would clone its Arcs only, but
        // a node need not even do that
        let mut sum = 0.0;
        for name in &self.names {
            if let Some(m) = io.read(name)?.and_then(|f| f.payload().as_matrix()) {
                sum += m.data().sum();
            }
        }
        if self.listens {
            return Ok(());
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

impl Step {
    /// A step with these inputs (name, rows, feedback) and `rows` output rows.
    fn shaped(id: &str, hz: Option<f64>, inputs: &[(&'static str, usize, bool)]) -> Self {
        let mut step = Self::new(id, hz);
        step.names = inputs.iter().map(|(name, _, _)| *name).collect();
        step.inputs = PortSpecs::new(inputs.iter().map(|&(name, rows, feedback)| {
            let spec = InputPortSpec::new(&MATRIX).count(CountSpec::Fixed(rows));
            (name, if feedback { spec.feedback() } else { spec })
        }));
        step.outputs = PortSpecs::new([(
            "out",
            OutputPortSpec::new(&MATRIX).count(CountSpec::Fixed(ROWS)),
        )]);
        step
    }
}

impl Step {
    /// This step writes RGB colours, tagged with their model.
    fn rgb(mut self) -> Self {
        self.outputs = PortSpecs::new([(
            "out",
            OutputPortSpec::new(&RGB).count(CountSpec::Fixed(ROWS)),
        )]);
        self.header.payload_type = &RGB;
        self.header.tags = Tags {
            model: Some(Arc::from("srgb")),
            encoding: None,
        };
        self
    }

    /// This step's `in` takes any colour.
    fn colour_input(mut self, rows: usize) -> Self {
        self.inputs = PortSpecs::new([(
            "in",
            InputPortSpec::new(&COLOR).count(CountSpec::Fixed(rows)),
        )]);
        self
    }
}

fn pushed_node(id: &str, pusher: &Arc<Mutex<Option<Pusher>>>) -> Pushed {
    Pushed {
        pusher: Arc::clone(pusher),
        lease: None,
        inputs: PortSpecs::empty(),
        outputs: PortSpecs::new([(
            "out",
            OutputPortSpec::new(&MATRIX).count(CountSpec::Fixed(ROWS)),
        )]),
        base: NodeBase::new(&BaseNodeConfig {
            id: id.into(),
            metadata: Default::default(),
            max_consecutive_errors: None,
        }),
    }
}

/// Push a new frame (new data, new topic) every 200 µs until `stop`.
fn push_until(stop: &Arc<AtomicBool>, pusher: Pusher) -> std::thread::JoinHandle<()> {
    let stop = Arc::clone(stop);
    std::thread::spawn(move || {
        let mut n = 0.0;
        while !stop.load(Ordering::Relaxed) {
            let data = ndarray::Array2::from_elem((ROWS, 1), n);
            pusher.push(Frame::new("p", n as f64, MatrixPayload::new(data)));
            n += 1.0;
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
    })
}

#[test]
fn test_a_builder_made_plan_with_back_edges_rates_failures_and_late_ticks_allocates_nothing() {
    let tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let clock = SimClock::new();
    let pusher: Arc<Mutex<Option<Pusher>>> = Arc::default();
    let mut builder = GraphBuilder::new();
    let nodes: Vec<Box<dyn Node>> = vec![
        Box::new(pushed_node("pushed", &pusher)),
        // a -> b -> c, and c back to a over a feedback port
        Box::new(Step::shaped(
            "a",
            None,
            &[("in", ROWS, false), ("fb", ROWS, true)],
        )),
        Box::new(Step::shaped("b", None, &[("in", ROWS, false)])),
        Box::new(Step::shaped("c", Some(100.0), &[("in", ROWS, false)])),
        // Reads the pushed source at a third of c's rate
        Box::new(Step::shaped("slow", Some(30.0), &[("in", ROWS, false)])),
        // a and b sliced into one input
        Box::new(Step::shaped("mix", Some(20.0), &[("in", 2 * ROWS, false)])),
        // Two colour sources sliced into one colour input (a model kept through the merge)
        Box::new(Step::shaped("red", None, &[]).rgb()),
        Box::new(Step::shaped("green", None, &[]).rgb()),
        Box::new(Step::shaped("lamp", Some(25.0), &[]).colour_input(2 * ROWS)),
        Box::new({
            let mut bad = Step::shaped("bad", Some(50.0), &[("in", ROWS, false)]);
            bad.fails = true;
            bad
        }),
        // Listens to a pushed output, a pulled one and two merged into one input
        Box::new({
            let inputs = [
                ("net", ROWS, false),
                ("one", ROWS, false),
                ("two", 2 * ROWS, false),
            ];
            let mut ear = Step::shaped("ear", None, &inputs);
            ear.outputs = PortSpecs::empty();
            ear.listens = true;
            ear
        }),
    ];
    for node in nodes {
        builder.add_node(node).unwrap();
    }
    let connect = |b: &mut GraphBuilder, s: &str, t: &str, tp: &str, slice: Option<Slice>| {
        b.connect(s, "out", t, tp, None, slice, 1, None).unwrap();
    };
    connect(&mut builder, "pushed", "a", "in", None);
    connect(&mut builder, "a", "b", "in", None);
    connect(&mut builder, "b", "c", "in", None);
    connect(&mut builder, "c", "a", "fb", None);
    connect(&mut builder, "pushed", "slow", "in", None);
    let half = |start| Slice {
        start,
        end: Some(start + ROWS),
    };
    connect(&mut builder, "a", "mix", "in", Some(half(0)));
    connect(&mut builder, "b", "mix", "in", Some(half(ROWS)));
    connect(&mut builder, "b", "bad", "in", None);
    connect(&mut builder, "red", "lamp", "in", Some(half(0)));
    connect(&mut builder, "green", "lamp", "in", Some(half(ROWS)));
    connect(&mut builder, "pushed", "ear", "net", None);
    connect(&mut builder, "c", "ear", "one", None);
    connect(&mut builder, "a", "ear", "two", Some(half(0)));
    connect(&mut builder, "b", "ear", "two", Some(half(ROWS)));
    let (plan, nodes) = RunPlan::from_execution_plan(builder.build(true).unwrap());
    assert_eq!(plan.listeners.len(), 1);
    assert!(!plan.back_edges.is_empty(), "c -> a is a back edge");

    let options = RuntimeOptions {
        clock: Some(Arc::new(clock.clone()) as Arc<dyn Clock>),
        show: ShowMode::Inline,
        max_consecutive_errors: None,
        transition: 0.0,
    };
    let (mut rt, _updater) = Runtime::new(plan, nodes, options).unwrap();
    tokio.block_on(rt.start_nodes()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let pushing = push_until(&stop, pusher.lock().unwrap().clone().unwrap());

    // Logging as on the show thread: into the rings, drained between the checks
    let (subscriber, mut events) =
        crate::events::event_rings(tracing::level_filters::LevelFilter::TRACE);
    let show = rt.show_mut();
    // Set up as on its own thread (the control side writes the report)
    show.on_own_thread();
    show.executor.timing.report_interval = 1.0;
    let mut due = show.due_times(false);
    let mut sinks = crate::timing::DueSinks::default();
    // Ticks on time, but every 100th is 50 ms late (late, and drops due times)
    let mut n = 0;
    let mut run = |show: &mut crate::show::Show, ticks: usize| {
        for _ in 0..ticks {
            let target = due.next_into(&mut sinks).expect("a driver");
            n += 1;
            let late = if n % 100 == 0 { 0.05 } else { 0.0 };
            clock.advance(target + late - clock.now());
            show.tick_due(target, sinks.as_slice(), &mut due);
            std::thread::sleep(std::time::Duration::from_micros(300));
        }
    };
    let calls = tracing::subscriber::with_default(subscriber, || {
        run(show, 250);
        allocations(|| run(show, 400))
    });
    stop.store(true, Ordering::Relaxed);
    pushing.join().unwrap();
    events.drain();
    let counters = rt.show_mut().counters();
    rt.empty_trash();
    assert_eq!(calls, 0, "allocator calls in 400 ticks");
    assert_eq!(counters.frames_freed_on_show, 0);
    let timing = &rt.show_mut().executor.timing;
    assert!(timing.late_ticks >= 6, "late ticks were measured");
    assert!(
        !timing.dropped_ticks.is_empty(),
        "dropped due times were measured"
    );
    let bad = rt.show_mut().executor.monitor.get_stats("bad").unwrap();
    assert!(bad.failure_count > 100, "bad failed every pull");
    let ear = rt.show_mut().executor.monitor.get_stats("ear").unwrap();
    assert!(ear.success_count >= 650, "the listener ran in every tick");
    tokio.block_on(rt.stop_nodes());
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
    // b and c run on a show clock whose rate follows a's output live (time model T7)
    let (with_clock, live) = plan.with_clock("live", None, 0.5);
    plan = with_clock.on_clock("b", live).on_clock("c", live);
    plan.clock_inputs.push(rasl_graph::ClockInput {
        clock: live,
        node: "a".into(),
        port: "out".into(),
    });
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
    let (mut rt, _updater) = Runtime::new(plan, nodes, options).unwrap();
    tokio.block_on(rt.start_nodes()).unwrap();
    let handle = rt.handle();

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
    // Each table also counts into the mailbox that wakes the control side, as on the show
    // thread, on the show's relayed bell
    let (published, mut tables) = rasl_graph::mailbox::mailbox(0u64, &show.bell);
    drop(show.executor.clocks.signal_publishes(Some(published)));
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
    tables.latest();
    let calls = allocations(|| run(show, &mut due, &mut sinks, 300));
    // The clocks' readers wait on nothing the show holds: with one reading all along, and
    // the readers' lock held by another thread, the show still ticks and allocates nothing
    let (reads, held, calls_read) = std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let mut reads = 0usize;
            while !stop.load(Ordering::Relaxed) {
                reads += usize::from(handle.clocks().at > 0.0);
            }
            reads
        });
        let (ticked, done) = std::sync::mpsc::channel::<()>();
        let (locked, is_locked) = std::sync::mpsc::channel::<()>();
        let handle = &handle;
        let holder = scope.spawn(move || {
            let _guard = handle.clock_hub().hold();
            locked.send(()).unwrap();
            // A show that waited for this lock would never tick: let go after a while
            done.recv_timeout(std::time::Duration::from_secs(10))
                .is_ok()
        });
        is_locked.recv().unwrap();
        let calls = allocations(|| run(show, &mut due, &mut sinks, 300));
        ticked.send(()).unwrap();
        let held = holder.join().unwrap();
        stop.store(true, Ordering::Relaxed);
        (reader.join().unwrap(), held, calls)
    });
    pushing.join().unwrap();
    assert_eq!(calls, 0, "allocator calls in 300 steady ticks");
    assert_eq!(
        calls_read, 0,
        "allocator calls in 300 ticks with clock readers"
    );
    assert!(held, "the show ticked while the readers' lock was held");
    assert!(reads > 0, "the reader read published clock tables");
    assert!(
        tables.latest().1,
        "the show counted the tables it published"
    );
    drop(rt.show_mut().executor.clocks.signal_publishes(None));
    let live = handle.clocks();
    let live = live.clocks.iter().find(|c| &*c.name == "live").unwrap();
    assert!(live.live && live.show_time > 0.0, "{live:?}");
    tokio.block_on(rt.stop_nodes());
}

/// Ticks `a -> sink` at 100 Hz, replaces `a` by a new source with `transition`, and
/// returns the allocator calls of the first 100 ticks after the swap (1 s, where the new
/// source's first buffers and statistics are made and grow), of the 300 after (3 s), and
/// whether a fade was running at the end of each.
fn crossfade_run(transition: f64) -> (u64, u64, bool, bool) {
    let tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let clock = SimClock::new();
    let plan = RunPlan::new(["a", "sink"]).connect(Edge::new("a", "out", "sink", "in"));
    let nodes: Vec<(String, Box<dyn Node>)> = vec![
        ("a".into(), Box::new(Step::shaped("a", None, &[]))),
        (
            "sink".into(),
            Box::new(Step::shaped("sink", Some(100.0), &[("in", ROWS, false)])),
        ),
    ];
    let options = RuntimeOptions {
        clock: Some(Arc::new(clock.clone()) as Arc<dyn Clock>),
        show: ShowMode::Inline,
        ..RuntimeOptions::default()
    };
    let (mut rt, mut updater) = Runtime::new(plan, nodes, options).unwrap();
    tokio.block_on(rt.start_nodes()).unwrap();
    // As on its own thread: the control side writes the timing report
    rt.show_mut().on_own_thread();
    let mut due = rt.show_mut().due_times(false);
    let mut sinks = crate::timing::DueSinks::default();
    let mut run = |show: &mut crate::show::Show, ticks: usize| {
        for _ in 0..ticks {
            let target = due.next_into(&mut sinks).expect("a driver");
            clock.advance(target - clock.now());
            show.tick_due(target, sinks.as_slice(), &mut due);
        }
    };
    run(rt.show_mut(), 50);

    let mut update = crate::plan::PlanUpdate::new(
        RunPlan::new(["b", "sink"]).connect(Edge::new("b", "out", "sink", "in")),
    );
    update.nodes = vec![("b".into(), Box::new(Step::shaped("b", None, &[])))];
    update.added = vec!["b".into()];
    update.removed = vec!["a".into()];
    update.rerouted = vec!["sink".into()];
    update.transition = transition;
    tokio.block_on(updater.update_now(&mut rt, update)).unwrap();
    rt.empty_trash();

    let show = rt.show_mut();
    let first = allocations(|| run(show, 100));
    let fading = show.executor.fades.running > 0;
    let rest = allocations(|| run(show, 300));
    let counters = show.counters();
    let still = show.executor.fades.running > 0;
    assert_eq!(counters.buffer_fallbacks, 0);
    assert_eq!(counters.frames_freed_on_show, 0);
    tokio.block_on(rt.stop_nodes());
    (first, rest, fading, still)
}

/// Crossfade on reload: a fade's ticks (its start, every blended fill, its end) allocate
/// and free nothing on the show; its buffers were sized on the control side at the update.
/// The first second after the swap allocates for the new source (its first buffers and its
/// statistics' first samples, rasl-s7a) exactly as much as with no fade; the next three,
/// in which the 3 s fade runs on and ends, not at all.
#[test]
fn test_a_crossfade_after_a_plan_update_allocates_nothing() {
    let (first, rest, fading, still) = crossfade_run(3.0);
    assert!(fading, "the sink fades");
    assert_eq!(
        rest, 0,
        "allocator calls in 300 ticks of a fade and its end"
    );
    assert!(!still, "the fade ended");
    let (first_cut, _, fading_cut, _) = crossfade_run(0.0);
    assert!(!fading_cut, "0 s cuts");
    assert_eq!(first, first_cut, "the fade's start allocates nothing");
}

/// Steps take settings in place; never built from them.
static STEP: rasl_graph::NodeType = rasl_graph::NodeType::new(
    "Step",
    rasl_graph::NodeKind::Source,
    |_| {
        Err(rasl_graph::NodeConfigError::field(
            "id",
            "not built from settings",
        ))
    },
    || serde_json::json!({}),
)
.with_update(|_, new| Ok(rasl_graph::UpdatePlan::InPlace(Box::new(new.clone()))));

/// Settle (`crate::settle`) judges every tick while an update eases, and the tick it
/// settles, without allocating: one update that crossfades a sink, takes settings in place
/// on a node that says it is fading, and edits the rate of the clock that node runs on, all
/// over 3 s. Of the 400 ticks after the swap at 100 Hz, the last 300 are measured (the first
/// 100 allocate for the new source, as `test_a_crossfade_after_a_plan_update_allocates_nothing`
/// says); the update is pending into them and settles among them.
#[test]
fn test_ticks_while_an_update_settles_allocate_nothing() {
    let tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let clock = SimClock::new();
    let shape = |half: rasl_graph::ClockId, plan: RunPlan| {
        let mut plan = plan
            .connect(Edge::new("eases", "out", "slow", "in"))
            .on_clock("eases", half);
        plan.settings.insert(
            "eases".into(),
            crate::plan::NodeSettings {
                node_type: &STEP,
                config: serde_json::json!({"id": "eases", "level": 1}),
            },
        );
        plan
    };
    let (before, half) = RunPlan::new(["a", "sink", "eases", "slow"]).with_clock("half", None, 0.5);
    let before = shape(half, before.connect(Edge::new("a", "out", "sink", "in")));
    let mut eases = Step::shaped("eases", None, &[]);
    eases.eases = true;
    let nodes: Vec<(String, Box<dyn Node>)> = vec![
        ("a".into(), Box::new(Step::shaped("a", None, &[]))),
        (
            "sink".into(),
            Box::new(Step::shaped("sink", Some(100.0), &[("in", ROWS, false)])),
        ),
        ("eases".into(), Box::new(eases)),
        (
            "slow".into(),
            Box::new(Step::shaped("slow", Some(100.0), &[("in", ROWS, false)])),
        ),
    ];
    let options = RuntimeOptions {
        clock: Some(Arc::new(clock.clone()) as Arc<dyn Clock>),
        show: ShowMode::Inline,
        ..RuntimeOptions::default()
    };
    let (mut rt, mut updater) = Runtime::new(before, nodes, options).unwrap();
    tokio.block_on(rt.start_nodes()).unwrap();
    rt.show_mut().on_own_thread();
    let mut due = rt.show_mut().due_times(false);
    let mut sinks = crate::timing::DueSinks::default();
    let mut run = |show: &mut crate::show::Show, ticks: usize| {
        for _ in 0..ticks {
            let target = due.next_into(&mut sinks).expect("a driver");
            clock.advance(target - clock.now());
            show.tick_due(target, sinks.as_slice(), &mut due);
        }
    };
    run(rt.show_mut(), 50);

    let (after, half) = RunPlan::new(["b", "sink", "eases", "slow"]).with_clock("half", None, 1.0);
    let mut update = crate::plan::PlanUpdate::new(shape(
        half,
        after.connect(Edge::new("b", "out", "sink", "in")),
    ));
    update.nodes = vec![("b".into(), Box::new(Step::shaped("b", None, &[])))];
    update.added = vec!["b".into()];
    update.removed = vec!["a".into()];
    update.rerouted = vec!["sink".into()];
    update.updated = vec![crate::plan::NewSettings {
        id: "eases".into(),
        node_type: &STEP,
        config: serde_json::json!({"id": "eases", "level": 2}),
    }];
    update.transition = 3.0;
    let report = tokio.block_on(updater.update_now(&mut rt, update)).unwrap();
    rt.empty_trash();

    run(rt.show_mut(), 100);
    rt.control_turn();
    assert!(rt.show_mut().executor.fades.running > 0, "the sink fades");
    assert_eq!(
        updater.last_settled(),
        crate::update::Generation::START,
        "pending"
    );
    let show = rt.show_mut();
    let calls = allocations(|| run(show, 300));
    rt.control_turn();
    assert_eq!(
        calls, 0,
        "allocator calls in 300 ticks while the update settles"
    );
    assert_eq!(
        updater.last_settled(),
        report.generation,
        "it settled among them"
    );
    tokio.block_on(rt.stop_nodes());
}

/// The swap's part of a fade, `FadeSet::swap`, allocates and frees nothing in each of its
/// cases: a fade starting (copying the frame shown), a fade kept across a swap that does
/// not touch its input, a fade retargeted from the blend it shows, a fade cut (0 s), and
/// a fade cut for want of room (counted).
#[test]
fn test_a_fades_swap_allocates_nothing() {
    use crate::fade::{FadeTarget, Fades};
    let tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let clock = SimClock::new();
    let plan = RunPlan::new(["a", "sink"]).connect(Edge::new("a", "out", "sink", "in"));
    let nodes: Vec<(String, Box<dyn Node>)> = vec![
        ("a".into(), Box::new(Step::shaped("a", None, &[]))),
        (
            "sink".into(),
            Box::new(Step::shaped("sink", Some(100.0), &[("in", ROWS, false)])),
        ),
    ];
    let options = RuntimeOptions {
        clock: Some(Arc::new(clock.clone()) as Arc<dyn Clock>),
        show: ShowMode::Inline,
        ..RuntimeOptions::default()
    };
    let (mut rt, _updater) = Runtime::new(plan, nodes, options).unwrap();
    tokio.block_on(rt.start_nodes()).unwrap();
    let show = rt.show_mut();
    let tick = |show: &mut crate::show::Show, n: u64| {
        let t = n as f64 * 0.01;
        let tick = TickContext::new(n, t, 0.01, 1000.0 + t);
        show.tick(&tick, &["sink"]);
    };
    for n in 0..5 {
        tick(show, n);
    }
    let target = || {
        vec![FadeTarget {
            node: "sink".into(),
            port: "in".into(),
            shape: Some((ROWS, 1)),
            period: 0.01,
        }]
    };
    // Built on the control side, as each swap's are, against the plan it brings
    let plan = RunPlan::new(["a", "sink"]).connect(Edge::new("a", "out", "sink", "in"));
    let starting = Fades::new(1.0, target(), 0, &plan);
    let kept = Fades::new(1.0, Vec::new(), 1, &plan);
    let retarget = Fades::new(1.0, target(), 1, &plan);
    let cut = Fades::new(0.0, target(), 1, &plan);

    let mut spent = Vec::new();
    let mut calls = Vec::new();
    for (fades, label) in [
        (starting, "start"),
        (kept, "keep"),
        (retarget, "retarget"),
        (cut, "cut"),
    ] {
        let mut out = None;
        calls.push((
            label,
            allocations(|| out = Some(show.executor.fades.swap(fades, &show.nodes, &[]))),
        ));
        spent.push(out);
        let running = show.executor.fades.running;
        assert_eq!(running, usize::from(label != "cut"), "{label}");
        tick(show, 5 + calls.len() as u64);
    }
    assert!(calls.iter().all(|(_, n)| *n == 0), "{calls:?}");
    // A swap sized for fewer fades than run (the control side's count was stale) cuts the
    // one it has no room for, and counts it
    assert_eq!(show.counters().fades_cut_for_room, 0);
    spent.push(Some(show.executor.fades.swap(
        Fades::new(1.0, target(), 0, &plan),
        &show.nodes,
        &[],
    )));
    tick(show, 20);
    let no_room = Fades::new(1.0, Vec::new(), 0, &plan);
    let mut out = None;
    let n = allocations(|| out = Some(show.executor.fades.swap(no_room, &show.nodes, &[])));
    spent.push(out);
    assert_eq!(n, 0);
    assert_eq!(show.executor.fades.running, 0);
    assert_eq!(show.counters().fades_cut_for_room, 1);
    drop(spent);
    tokio.block_on(rt.stop_nodes());
}

#[test]
fn test_events_of_nodes_failing_and_recovering_allocate_nothing_on_the_tick() {
    let tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let clock = SimClock::new();
    // a feeds the sink (which goes unpulled while a fails); b is a sink itself
    let ids = ["a", "b", "sink"];
    let plan = RunPlan::new(ids).connect(Edge::new("a", "out", "sink", "in"));
    let mut nodes: Vec<(String, Box<dyn Node>)> = Vec::new();
    for id in ids {
        let mut step = Step::new(id, (id != "a").then_some(100.0));
        step.flaky = id != "sink";
        nodes.push((id.into(), Box::new(step)));
    }
    let options = RuntimeOptions {
        clock: Some(Arc::new(clock.clone()) as Arc<dyn Clock>),
        show: ShowMode::Inline,
        ..RuntimeOptions::default()
    };
    let (mut rt, _updater) = Runtime::new(plan, nodes, options).unwrap();
    let mut rx = rt.events();
    tokio.block_on(rt.start_nodes()).unwrap();
    let show = rt.show_mut();
    let mut due = show.due_times(false);
    let mut sinks = crate::timing::DueSinks::default();
    let mut run = |rt: &mut Runtime, ticks: usize| {
        let show = rt.show_mut();
        for _ in 0..ticks {
            let target = due.next_into(&mut sinks).expect("a driver");
            clock.advance(target - clock.now());
            show.tick_due(target, sinks.as_slice(), &mut due);
        }
    };
    // Warm up: statistics reach their size, every node has failed and recovered
    run(&mut rt, 50);
    rt.publish_events();
    let mut calls = 0;
    let mut sent = 0;
    // Drained every 7 ticks, so some drains end in a run of failures and some after it
    for _ in 0..43 {
        calls += allocations(|| run(&mut rt, 7));
        sent += rt.publish_events();
    }
    assert_eq!(
        calls, 0,
        "allocator calls in 301 ticks of failures and recoveries"
    );
    assert!(sent >= 43, "{sent} events sent");
    let kinds: std::collections::HashSet<_> = std::iter::from_fn(|| rx.try_recv().ok())
        .map(|e| e.kind)
        .collect();
    assert!(kinds.contains(&crate::NodeEventKind::Failed));
    assert!(kinds.contains(&crate::NodeEventKind::Recovered));
    tokio.block_on(rt.stop_nodes());
}
