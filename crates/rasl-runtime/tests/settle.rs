//! Settle: the show reports a plan update settled at the first tick at which every ease the
//! updates started has ended and every running sink has shown the result, never earlier;
//! a live clock command never holds it; a node the show does not pull never holds it.
//!
//! The ticks run by hand on a simulated clock whose time is the tick's (`t == wall_time ==
//! clock.now()`), eight a second, so every time here is exact in binary.

mod common;

use std::any::Any;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use common::*;
use rasl_graph::{
    CountSpec, InputPortSpec, Node, NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec,
    PortIo, PortSpecs, TickContext, UpdatePlan,
};
use rasl_runtime::{
    ClockCommand, Generation, NewSettings, NodeSettings, PlanUpdate, RunPlan, Runtime,
    RuntimeOptions, ShowMode, ShowThreadOptions, SimClock, Updater,
};
use rasl_signal::MATRIX;
use serde_json::json;

/// Ticks a second.
const HZ: f64 = 8.0;
const DT: f64 = 1.0 / HZ;

/// What an [`Easer`] answers to `fading()`.
const ALWAYS: u8 = 1;
const PANICS: u8 = 2;

/// A source of one value that takes `level` in place (a continuous setting: no crossfade
/// below it) and answers `fading()` as its mode says.
struct Easer {
    mode: Arc<AtomicU8>,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    base: rasl_graph::NodeBase,
}

fn easer(id: &str, mode: u8) -> (String, Box<dyn Node>) {
    (
        id.into(),
        Box::new(Easer {
            mode: Arc::new(AtomicU8::new(mode)),
            inputs: PortSpecs::empty(),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&MATRIX).count(CountSpec::Fixed(1)),
            )]),
            base: test_base(id),
        }),
    )
}

#[async_trait::async_trait]
impl Node for Easer {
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
    fn fading(&self) -> bool {
        match self.mode.load(Ordering::SeqCst) {
            ALWAYS => true,
            PANICS => panic!("fading exploded"),
            _ => false,
        }
    }
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        io.write("out", matrix_frame(1.0, 1))
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

static EASER: NodeType = NodeType::new(
    "Easer",
    NodeKind::Source,
    |_| Err(NodeConfigError::field("id", "built by the test")),
    || json!({}),
)
.with_update(|_, new| Ok(UpdatePlan::InPlace(Box::new(new.clone()))))
.with_continuous(&["level"]);

/// `plan` with `node`'s settings, so an update can give it new ones in place.
fn with_easer(mut plan: RunPlan, node: &str) -> RunPlan {
    plan.settings.insert(
        node.into(),
        NodeSettings {
            node_type: &EASER,
            config: json!({"id": node, "level": 1}),
        },
    );
    plan
}

/// An update of `plan` (with [`with_easer`]) giving `node` new settings in place.
fn ease(plan: RunPlan, node: &str, transition: f64) -> PlanUpdate {
    let mut update = PlanUpdate::new(plan);
    update.updated = vec![NewSettings {
        id: node.into(),
        node_type: &EASER,
        config: json!({"id": node, "level": 2}),
    }];
    update.transition = transition;
    update
}

/// Replace `old` by a new source `new` in front of `sink`, in `plan` (the new plan).
fn replace(plan: RunPlan, old: &str, new: &str, sink: &str, transition: f64) -> PlanUpdate {
    let mut update = PlanUpdate::new(plan);
    update.nodes = vec![(new.into(), Probe::new(new).boxed().1)];
    update.added = vec![new.into()];
    update.removed = vec![old.into()];
    update.rerouted = vec![sink.into()];
    update.transition = transition;
    update
}

/// A runtime ticked by hand on a simulated clock, `HZ` ticks a second; a sink with a rate
/// of 1 Hz is pulled on whole seconds only.
struct Show {
    rt: Runtime,
    updater: Updater,
    clock: SimClock,
    n: u64,
    /// When each settled generation was first seen, after the tick at that time.
    settled: Vec<(f64, Generation)>,
}

impl Show {
    async fn start(plan: RunPlan, nodes: Nodes) -> Self {
        let clock = SimClock::new();
        let (mut rt, updater) = sim_runtime(plan, nodes, &clock, None);
        rt.start_nodes().await.unwrap();
        Self {
            rt,
            updater,
            clock,
            n: 0,
            settled: Vec::new(),
        }
    }

    fn t(&self) -> f64 {
        self.n as f64 * DT
    }

    /// The next tick.
    async fn tick(&mut self) {
        self.n += 1;
        let t = self.t();
        self.clock.set(t);
        let due: Vec<String> = self
            .rt
            .rate_drivers()
            .iter()
            .filter(|(_, hz)| *hz >= HZ || (t * hz).fract() == 0.0)
            .map(|(id, _)| id.clone())
            .collect();
        self.rt
            .tick(&TickContext::new(self.n, t, DT, t), &due)
            .await;
        let last = self.updater.last_settled();
        if self.settled.last().map_or(Generation::START, |s| s.1) != last {
            self.settled.push((t, last));
        }
    }

    /// Tick up to and including `t`.
    async fn until(&mut self, t: f64) {
        while self.t() < t {
            self.tick().await;
        }
    }

    async fn update(&mut self, update: PlanUpdate) -> Generation {
        self.updater
            .update_now(&mut self.rt, update)
            .await
            .unwrap()
            .generation
    }

    async fn finish(mut self) -> Vec<(f64, Generation)> {
        self.rt.stop_nodes().await;
        rasl_runtime::testing::assert_released(&self.rt).await;
        self.settled
    }
}

type Nodes = Vec<(String, Box<dyn Node>)>;

/// `a -> sink` at `HZ`.
fn one_chain() -> (RunPlan, Nodes) {
    (
        plan(&["a", "sink"], &[("a", "sink")]),
        vec![Probe::new("a").boxed(), Probe::sink("sink", HZ).boxed()],
    )
}

/// The module page's sentence: with a 2 s transition, SETTLED comes at the first fill of the
/// sink at or past the fade's end, never earlier. The fade starts at the first tick after
/// the swap (1.125) and ends 2 s later.
#[tokio::test]
async fn a_crossfade_settles_at_the_first_fill_past_its_end_never_earlier() {
    let (p, nodes) = one_chain();
    let mut show = Show::start(p, nodes).await;
    show.until(1.0).await;
    let g = show
        .update(replace(
            plan(&["b", "sink"], &[("b", "sink")]),
            "a",
            "b",
            "sink",
            2.0,
        ))
        .await;
    assert_eq!(g, Generation(1));
    show.until(3.5).await;
    assert_eq!(show.finish().await, [(3.125, g)]);
}

/// A clock config rate edit the update started holds SETTLED until it ends (2 s after the
/// commit, at the swap) and the sink has filled after that.
#[tokio::test]
async fn a_clock_rate_edit_the_update_started_holds_it() {
    let (p, half) = plan(&["sink"], &[]).with_clock("half", None, 0.5);
    let mut show = Show::start(
        p.on_clock("sink", half),
        vec![Probe::sink("sink", HZ).boxed()],
    )
    .await;
    show.until(1.0).await;
    let (edited, half) = plan(&["sink"], &[]).with_clock("half", None, 1.0);
    let mut update = PlanUpdate::new(edited.on_clock("sink", half));
    update.transition = 2.0;
    let g = show.update(update).await;
    show.until(3.5).await;
    assert_eq!(show.finish().await, [(3.0, g)]);
}

/// A live command on a clock is never an ease an update started: a 10 s speed drag after an
/// update holds nothing, and SETTLED comes at the sink's first fill after the swap. A live
/// command on a clock whose rate the update edits cuts that edit where it starts.
#[tokio::test]
async fn a_live_clock_command_never_holds_it() {
    let (p, half) = plan(&["sink"], &[]).with_clock("half", None, 0.5);
    let p = p.on_clock("sink", half);
    let mut show = Show::start(p.clone(), vec![Probe::sink("sink", HZ).boxed()]).await;
    show.until(1.0).await;
    let g = show.update(PlanUpdate::new(p)).await;
    let drag = ClockCommand::SetRate {
        rate: 2.0,
        seconds: 10.0,
    };
    show.rt.clock_command("half", drag).unwrap();
    show.until(2.0).await;
    let (edited, half) = plan(&["sink"], &[]).with_clock("half", None, 1.0);
    let mut update = PlanUpdate::new(edited.on_clock("sink", half));
    update.transition = 4.0;
    let cut = show.update(update).await;
    show.until(2.5).await;
    show.rt.clock_command("half", drag).unwrap();
    show.until(3.5).await;
    assert_eq!(show.finish().await, [(1.125, g), (2.625, cut)]);
}

/// Only the newest update is reported: one a newer update overtook before it settled never
/// is, and the newer settles when its own fade ends (it replaced the older's on that input).
#[tokio::test]
async fn a_newer_update_before_the_first_settles_replies_only_for_the_newer() {
    let (p, nodes) = one_chain();
    let mut show = Show::start(p, nodes).await;
    show.until(1.0).await;
    let first = show
        .update(replace(
            plan(&["b", "sink"], &[("b", "sink")]),
            "a",
            "b",
            "sink",
            2.0,
        ))
        .await;
    show.until(1.5).await;
    let second = show
        .update(replace(
            plan(&["c", "sink"], &[("c", "sink")]),
            "b",
            "c",
            "sink",
            1.0,
        ))
        .await;
    assert_eq!((first, second), (Generation(1), Generation(2)));
    show.until(4.0).await;
    assert_eq!(show.finish().await, [(2.625, second)]);
}

/// A plan with no rate driver shows nothing and ticks nothing: it settles at the swap.
#[tokio::test]
async fn a_plan_with_no_rate_driver_settles_at_the_swap_inline() {
    let p = with_easer(plan(&["e"], &[]), "e");
    let (mut rt, mut updater) = runtime(p.clone(), vec![easer("e", ALWAYS)]);
    rt.start_nodes().await.unwrap();
    let g = updater
        .update_now(&mut rt, ease(p, "e", 2.0))
        .await
        .unwrap()
        .generation;
    assert_eq!(updater.last_settled(), g);
    assert_eq!(updater.settled().await, Some(g));
    rt.stop_nodes().await;
}

/// The same on the show thread: the reply comes back with the swap's, and wakes the updater.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plan_with_no_rate_driver_settles_at_the_swap_on_the_show_thread() {
    let p = with_easer(plan(&["e"], &[]), "e");
    let options = RuntimeOptions {
        show: ShowMode::Thread(ShowThreadOptions::default()),
        ..RuntimeOptions::default()
    };
    let (mut rt, mut updater) = Runtime::new(p.clone(), [easer("e", ALWAYS)], options).unwrap();
    let handle = rt.handle();
    let driver = tokio::spawn(async move {
        let g = updater.update(ease(p, "e", 2.0)).await.unwrap().generation;
        let settled = tokio::time::timeout(std::time::Duration::from_secs(5), updater.settled())
            .await
            .expect("the reply comes");
        handle.stop();
        (g, settled)
    });
    rt.run().await.unwrap();
    let (g, settled) = driver.await.unwrap();
    assert_eq!(settled, Some(g));
    rasl_runtime::testing::assert_released(&rt).await;
}

/// SETTLED waits for every running sink to fill past the end: a 1 Hz sink beside the faded
/// `HZ` one holds it until its own next fill (4.0), though the fade ended at 3.125.
#[tokio::test]
async fn the_reply_waits_for_the_slowest_sinks_fill_past_the_end() {
    let p = plan(&["a", "sink", "slow"], &[("a", "sink")]);
    let nodes = vec![
        Probe::new("a").boxed(),
        Probe::sink("sink", HZ).boxed(),
        Probe::sink("slow", 1.0).boxed(),
    ];
    let mut show = Show::start(p, nodes).await;
    show.until(1.0).await;
    let g = show
        .update(replace(
            plan(&["b", "sink", "slow"], &[("b", "sink")]),
            "a",
            "b",
            "sink",
            2.0,
        ))
        .await;
    show.until(4.5).await;
    assert_eq!(show.finish().await, [(4.0, g)]);
}

/// Liveness: a node that always says it is fading holds the reply, while pulled, for its
/// transition from the first tick it was seen fading (1.125 to 2.125) and no longer.
#[tokio::test]
async fn an_always_fading_node_holds_it_for_its_transition_and_no_longer() {
    let p = with_easer(plan(&["e", "sink"], &[("e", "sink")]), "e");
    let mut show = Show::start(
        p.clone(),
        vec![easer("e", ALWAYS), Probe::sink("sink", HZ).boxed()],
    )
    .await;
    show.until(1.0).await;
    let g = show.update(ease(p, "e", 1.0)).await;
    show.until(3.0).await;
    assert_eq!(show.finish().await, [(2.125, g)]);
}

/// Liveness: an always-fading node the show does not pull holds nothing, whether nothing
/// reads it or the sink reading it is disabled.
#[tokio::test]
async fn an_unpulled_fading_node_never_holds_it() {
    // Read by nothing
    let p = with_easer(plan(&["e", "sink"], &[]), "e");
    let mut show = Show::start(
        p.clone(),
        vec![easer("e", ALWAYS), Probe::sink("sink", HZ).boxed()],
    )
    .await;
    show.until(1.0).await;
    let g = show.update(ease(p, "e", 1.0)).await;
    show.until(2.0).await;
    assert_eq!(show.finish().await, [(1.125, g)]);

    // Read by a sink disabled for failing; another sink runs
    let p = with_easer(plan(&["e", "dead", "sink"], &[("e", "dead")]), "e");
    let mut dead = Probe::sink("dead", HZ).broken();
    dead.max_errors = Some(1);
    let nodes = vec![
        easer("e", ALWAYS),
        dead.boxed(),
        Probe::sink("sink", HZ).boxed(),
    ];
    let mut show = Show::start(p.clone(), nodes).await;
    show.until(1.0).await;
    assert!(show.rt.executor().disabled.contains("dead"));
    let g = show.update(ease(p, "e", 1.0)).await;
    show.until(2.0).await;
    assert_eq!(show.finish().await, [(1.125, g)]);
}

/// A `fading()` that panics counts as not fading: no hold, the node is not failed, the show
/// runs on, and the panic is logged.
#[tokio::test]
async fn a_panicking_fading_counts_as_not_fading_and_is_logged() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let _logging = tracing::subscriber::set_default(Capture(Arc::clone(&seen)));
    let p = with_easer(plan(&["e", "sink"], &[("e", "sink")]), "e");
    let mut show = Show::start(
        p.clone(),
        vec![easer("e", PANICS), Probe::sink("sink", HZ).boxed()],
    )
    .await;
    show.until(1.0).await;
    let g = show.update(ease(p, "e", 1.0)).await;
    show.until(2.0).await;
    assert!(show.rt.executor().disabled.is_empty(), "not a node failure");
    assert_eq!(show.finish().await, [(1.125, g)]);
    let seen = seen.lock().unwrap();
    assert!(
        seen.iter()
            .any(|e| e.starts_with("node_fading_failed node_id=e")),
        "{seen:?}"
    );
}

/// Q1, as built (B): SETTLED for a second update waits for every ease an earlier update
/// started that still runs. Update 1 fades sink X over 10 s; update 2 fades sink Y over 1 s;
/// SETTLED (for update 2) comes when X's fade ends (11.125), not when Y's does (2.625).
#[tokio::test]
async fn every_running_ease_of_an_earlier_update_holds_a_later_ones_reply() {
    let p = plan(&["a", "x", "c", "y"], &[("a", "x"), ("c", "y")]);
    let nodes = vec![
        Probe::new("a").boxed(),
        Probe::sink("x", HZ).boxed(),
        Probe::new("c").boxed(),
        Probe::sink("y", HZ).boxed(),
    ];
    let mut show = Show::start(p, nodes).await;
    show.until(1.0).await;
    show.update(replace(
        plan(&["b", "x", "c", "y"], &[("b", "x"), ("c", "y")]),
        "a",
        "b",
        "x",
        10.0,
    ))
    .await;
    show.until(1.5).await;
    let second = show
        .update(replace(
            plan(&["b", "x", "d", "y"], &[("b", "x"), ("d", "y")]),
            "c",
            "d",
            "y",
            1.0,
        ))
        .await;
    show.until(12.0).await;
    assert_eq!(show.finish().await, [(11.125, second)]);
}

/// Once the runtime is dropped, `settled` says so at once, every time.
#[tokio::test]
async fn settled_is_none_once_the_runtime_is_dropped() {
    let (p, nodes) = one_chain();
    let (rt, mut updater) = runtime(p, nodes);
    drop(rt);
    for _ in 0..2 {
        let settled = tokio::time::timeout(std::time::Duration::from_secs(5), updater.settled());
        assert_eq!(settled.await.expect("at once"), None);
    }
}

/// Collects the runtime's settle log lines (`message` and fields).
struct Capture(Arc<Mutex<Vec<String>>>);

struct Line<'a>(&'a mut String);

impl tracing::field::Visit for Line<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0.insert_str(0, &format!("{value:?}"));
        } else {
            self.0.push_str(&format!(" {}={value:?}", field.name()));
        }
    }
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.record_debug(field, &format_args!("{value}"));
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if event.metadata().target() != "rasl_runtime::settle" {
            return;
        }
        let mut line = String::new();
        event.record(&mut Line(&mut line));
        self.0.lock().unwrap().push(line);
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}
