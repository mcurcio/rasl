//! Listeners ([`rasl_graph::Node::listens`]): a node that sees what others publish and
//! changes nothing about what runs.
mod common;

use std::any::Any;
use std::sync::{Arc, Mutex};

use common::*;
use rasl_graph::{
    Edge, InputPortSpec, Node, NodeError, OutputPortSpec, PortIo, PortSpecs, TickContext, Wiring,
};
use rasl_runtime::{find_undriven, find_unheard, PlanUpdate, RunPlan, Ticker, Unheard};
use rasl_signal::MATRIX;

/// What a listener read in one tick: the tick, and per input its first value and whether it
/// was new.
type Heard = (u64, Vec<(Option<f32>, bool)>);

/// A listener with the given inputs, writing down what it hears.
struct Ear {
    heard: Arc<Mutex<Vec<Heard>>>,
    starts: Arc<Mutex<usize>>,
    names: Vec<&'static str>,
    rate: Option<f64>,
    fails: bool,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    base: rasl_graph::NodeBase,
}

impl Ear {
    fn new(id: &str, names: &[&'static str]) -> Self {
        Self {
            heard: Arc::default(),
            starts: Arc::default(),
            names: names.to_vec(),
            rate: None,
            fails: false,
            inputs: PortSpecs::new(names.iter().map(|n| (*n, InputPortSpec::new(&MATRIX)))),
            outputs: PortSpecs::empty(),
            base: test_base(id),
        }
    }
}

#[async_trait::async_trait]
impl Node for Ear {
    fn base(&self) -> &rasl_graph::NodeBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut rasl_graph::NodeBase {
        &mut self.base
    }
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }
    fn listens(&self) -> bool {
        true
    }
    fn pull_rate(&self, _: &Wiring) -> Option<f64> {
        self.rate
    }
    async fn start(&mut self, _: &rasl_graph::NodeContext) -> Result<(), NodeError> {
        *self.starts.lock().unwrap() += 1;
        Ok(())
    }
    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let mut row = Vec::new();
        for name in &self.names {
            row.push((first(io.read(name)?), io.updated(name)?));
        }
        self.heard.lock().unwrap().push((tick.tick, row));
        if self.fails {
            return Err(NodeError::new("full"));
        }
        Ok(())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn tap(plan: RunPlan, source: &str, ear: &str, port: &str) -> RunPlan {
    plan.connect(Edge::new(source, "out", ear, port))
}

/// `src` feeds `fast` and, through `mid`, `slow`. With `listen`, an ear on both.
type Ran = Vec<(u64, f64)>;
async fn run_two_rates(listen: bool) -> (Ran, Ran, Vec<Heard>) {
    let (src, mid) = (Probe::new("src"), Probe::new("mid"));
    let logs = (Arc::clone(&src.log), Arc::clone(&mid.log));
    let ear = Ear::new("ear", &["a", "b"]);
    let heard = Arc::clone(&ear.heard);
    // The ear comes first in the plan: its place there does not decide when it runs
    let mut ids = vec!["src", "mid", "fast", "slow"];
    let mut nodes = vec![
        src.boxed(),
        mid.boxed(),
        Probe::sink("fast", 20.0).boxed(),
        Probe::sink("slow", 10.0).boxed(),
    ];
    let edges = [("src", "fast"), ("src", "mid"), ("mid", "slow")];
    if listen {
        ids.insert(0, "ear");
        nodes.insert(0, ("ear".into(), Box::new(ear)));
    }
    let mut p = plan(&ids, &edges);
    if listen {
        p = tap(tap(p, "src", "ear", "a"), "mid", "ear", "b").listening("ear");
    }
    // A simulated clock, so that both runs count dt from the same start
    let clock = rasl_runtime::SimClock::new();
    let (mut rt, _updater) = sim_runtime(p, nodes, &clock, None);
    rt.start_nodes().await.unwrap();
    for n in 0..4u64 {
        let t = n as f64 * 0.05;
        let tick = TickContext::new(n, t, 0.05, 100.0 + t);
        let due: &[&str] = if n % 2 == 0 {
            &["fast", "slow"]
        } else {
            &["fast"]
        };
        rt.tick(&tick, due).await;
    }
    rt.stop_nodes().await;
    let ran = |log: &SharedLog| {
        let log = log.lock().unwrap();
        log.ticks.iter().map(|t| (t.tick, t.dt)).collect::<Ran>()
    };
    let heard = heard.lock().unwrap().clone();
    (ran(&logs.0), ran(&logs.1), heard)
}

#[tokio::test]
async fn a_listener_hears_each_publication_and_changes_when_nothing_runs() {
    let (src, mid, _) = run_two_rates(false).await;
    let (src_heard, mid_heard, heard) = run_two_rates(true).await;
    assert_eq!((src, mid), (src_heard, mid_heard), "same ticks, same dt");
    assert_eq!(
        heard,
        [
            (0, vec![(Some(1.0), true), (Some(1.0), true)]),
            // mid did not run: its last frame is there, and is not new
            (1, vec![(Some(2.0), true), (Some(1.0), false)]),
            (2, vec![(Some(3.0), true), (Some(2.0), true)]),
            (3, vec![(Some(4.0), true), (Some(2.0), false)]),
        ]
    );
}

#[tokio::test]
async fn a_failed_pull_and_a_node_that_wrote_nothing_bring_nothing_new() {
    let (bad, quiet) = (
        Probe::new("bad"),
        Probe::new("quiet").writes(Writes::Nothing),
    );
    let broken = Arc::clone(&bad.broken);
    let ear = Ear::new("ear", &["a", "b"]);
    let heard = Arc::clone(&ear.heard);
    let p = plan(
        &["bad", "quiet", "s1", "s2", "ear"],
        &[("bad", "s1"), ("quiet", "s2")],
    );
    let p = tap(tap(p, "bad", "ear", "a"), "quiet", "ear", "b").listening("ear");
    let (mut rt, _updater) = runtime(
        p,
        vec![
            bad.boxed(),
            quiet.boxed(),
            Probe::sink("s1", 10.0).boxed(),
            Probe::sink("s2", 10.0).boxed(),
            ("ear".into(), Box::new(ear)),
        ],
    );
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticker.tick(0.0).await.unwrap();
    broken.store(true, std::sync::atomic::Ordering::SeqCst);
    ticker.tick(0.1).await.unwrap();
    ticker.finish().await;
    assert_eq!(
        *heard.lock().unwrap(),
        [
            (0, vec![(Some(1.0), true), (None, false)]),
            (1, vec![(Some(1.0), false), (None, false)]),
        ]
    );
}

#[tokio::test]
async fn a_pushed_frame_is_heard_once_in_the_tick_that_publishes_it() {
    let source = Probe::push_source("net");
    let pusher = Arc::clone(&source.pusher);
    let ear = Ear::new("ear", &["a"]);
    let heard = Arc::clone(&ear.heard);
    let p = tap(plan(&["net", "sink", "ear"], &[]), "net", "ear", "a").listening("ear");
    let (mut rt, _updater) = runtime(
        p,
        vec![
            source.boxed(),
            Probe::sink("sink", 10.0).boxed(),
            ("ear".into(), Box::new(ear)),
        ],
    );
    assert!(rt.undriven().is_empty(), "net delivers by push");
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    let pusher = pusher.lock().unwrap().clone().unwrap();
    ticker.tick(0.0).await.unwrap();
    pusher.push(matrix_frame(5.0, 1));
    ticker.tick(0.1).await.unwrap();
    ticker.tick(0.2).await.unwrap();
    // The same value again is a publication of its own
    pusher.push(matrix_frame(5.0, 1));
    ticker.tick(0.3).await.unwrap();
    ticker.finish().await;
    let new: Vec<_> = heard.lock().unwrap().iter().map(|(_, r)| r[0]).collect();
    assert_eq!(
        new,
        [
            (None, false),
            (Some(5.0), true),
            (Some(5.0), false),
            (Some(5.0), true)
        ]
    );
}

#[tokio::test]
async fn a_failing_listener_fails_alone_and_is_disabled_alone() {
    let sink = Probe::sink("sink", 10.0);
    let log = Arc::clone(&sink.log);
    let mut ear = Ear::new("ear", &["a"]);
    ear.fails = true;
    let heard = Arc::clone(&ear.heard);
    let p = tap(
        plan(&["src", "sink", "ear"], &[("src", "sink")]),
        "src",
        "ear",
        "a",
    )
    .listening("ear");
    let clock = rasl_runtime::SimClock::new();
    let nodes = vec![
        Probe::new("src").boxed(),
        sink.boxed(),
        ("ear".to_string(), Box::new(ear) as Box<dyn Node>),
    ];
    let (mut rt, _updater) = sim_runtime(p, nodes, &clock, Some(2));
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    for n in 0..4 {
        ticker.tick(f64::from(n) * 0.1).await.unwrap();
    }
    assert_eq!(
        ticker
            .runtime
            .executor()
            .disabled
            .iter()
            .collect::<Vec<_>>(),
        ["ear"]
    );
    ticker.finish().await;
    assert_eq!(heard.lock().unwrap().len(), 2);
    assert_eq!(
        log.lock().unwrap().seen,
        [Some(1.0), Some(2.0), Some(3.0), Some(4.0)]
    );
}

#[test]
fn a_listener_that_drives_or_writes_is_refused() {
    let refused = |ear: Ear| {
        let p = plan(&["ear"], &[]).listening("ear");
        let nodes = vec![("ear".to_string(), Box::new(ear) as Box<dyn Node>)];
        rasl_runtime::Runtime::new(p, nodes, rasl_runtime::RuntimeOptions::default())
            .expect_err("refused")
            .to_string()
    };
    let mut drives = Ear::new("ear", &["a"]);
    drives.rate = Some(10.0);
    assert!(refused(drives).contains("listens"));
    let mut writes = Ear::new("ear", &["a"]);
    writes.outputs = PortSpecs::new([("out", OutputPortSpec::new(&MATRIX))]);
    assert!(refused(writes).contains("listens"));
}

#[test]
fn an_input_whose_source_never_runs_is_named_and_the_listener_is_not() {
    let p = plan(&["src", "sink", "stray", "ear", "net"], &[("src", "sink")]);
    let p = tap(
        tap(tap(p, "src", "ear", "a"), "stray", "ear", "b"),
        "net",
        "ear",
        "c",
    )
    .listening("ear");
    let nodes: Vec<(Arc<str>, Box<dyn Node>)> = vec![
        ("src".into(), Probe::new("src").boxed().1),
        ("sink".into(), Probe::sink("sink", 10.0).boxed().1),
        ("stray".into(), Probe::new("stray").boxed().1),
        ("ear".into(), Box::new(Ear::new("ear", &["a", "b", "c"]))),
        ("net".into(), Probe::push_source("net").boxed().1),
    ];
    let undriven = find_undriven(&p, &nodes, &[("sink".into(), 10.0)]);
    assert_eq!(undriven, ["stray"]);
    assert_eq!(
        find_unheard(&p, &undriven),
        [Unheard {
            listener: "ear".into(),
            port: "b".into(),
            source: "stray".into()
        }]
    );
    // With nothing ticking, nothing runs, the listener included
    assert_eq!(find_undriven(&p, &nodes, &[]).len(), 5);
}

#[tokio::test]
async fn a_listener_added_to_and_taken_from_a_running_show_restarts_nothing() {
    let (src, sink) = (Probe::new("src"), Probe::sink("sink", 10.0));
    let (src_log, sink_log) = (Arc::clone(&src.log), Arc::clone(&sink.log));
    let bare = plan(&["src", "sink"], &[("src", "sink")]);
    let (mut rt, mut updater) = runtime(bare.clone(), vec![src.boxed(), sink.boxed()]);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticker.tick(0.0).await.unwrap();

    let ear = Ear::new("ear", &["a"]);
    let heard = Arc::clone(&ear.heard);
    let tapped = tap(
        plan(&["src", "sink", "ear"], &[("src", "sink")]),
        "src",
        "ear",
        "a",
    )
    .listening("ear");
    let mut update = PlanUpdate::new(tapped);
    update.added = vec!["ear".into()];
    update.nodes = vec![("ear".into(), Box::new(ear))];
    update.transition = 1.0;
    updater.update_now(ticker.runtime, update).await.unwrap();
    ticker.tick(0.1).await.unwrap();

    let mut update = PlanUpdate::new(bare);
    update.removed = vec!["ear".into()];
    update.transition = 1.0;
    updater.update_now(ticker.runtime, update).await.unwrap();
    ticker.tick(0.2).await.unwrap();
    ticker.finish().await;

    assert_eq!(*heard.lock().unwrap(), [(1, vec![(Some(2.0), true)])]);
    assert_eq!(src_log.lock().unwrap().starts, 1);
    // No fade touched what the sink was given
    assert_eq!(
        sink_log.lock().unwrap().seen,
        [Some(1.0), Some(2.0), Some(3.0)]
    );
    rasl_runtime::testing::assert_released(&rt).await;
}
