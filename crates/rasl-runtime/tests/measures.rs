//! What the runtime measures about each node (`RuntimeHandle::node_measures`): pulls and how
//! they fail, the pulls an upstream failure cost, background work, and what the node reports
//! itself; and what becomes of the numbers when the node is replaced or fails to start.

mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use common::*;
use rasl_graph::NodeCount;
use rasl_runtime::{
    FailureCause, InputProgram, NodeMeasures, NodeState, PlanUpdate, Runtime, SimClock, Ticker,
};
use rasl_signal::Frame;

/// The numbers of `node` now.
fn measures(rt: &Runtime, node: &str) -> NodeMeasures {
    rt.handle().node_measures()[node].clone()
}

fn failures(m: &NodeMeasures) -> [u64; 3] {
    m.failures.map(|(_, n)| n)
}

fn count(m: &NodeMeasures, kind: NodeCount) -> Option<u64> {
    m.counters.iter().find(|(k, _)| *k == kind).map(|(_, n)| *n)
}

#[tokio::test]
async fn a_failing_node_and_the_pulls_it_costs_downstream_are_counted_apart() {
    let clock = SimClock::new();
    let source = Probe::new("source");
    let source_broken = source.broken.clone();
    let source_panics = source.pull_panics.clone();
    // Real time inside the pull, so a duration has to be seen
    *source.during.lock().unwrap() = Some(Box::new(|| {
        std::thread::sleep(Duration::from_millis(20));
    }));
    let (mut rt, _u) = sim_runtime(
        plan(
            &["source", "middle", "sink"],
            &[("source", "middle"), ("middle", "sink")],
        ),
        vec![
            source.boxed(),
            Probe::new("middle").boxed(),
            Probe::sink("sink", 10.0).boxed(),
        ],
        &clock,
        None,
    );
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    for (n, broken, panics) in [(0, false, false), (1, true, false), (2, false, true)] {
        source_broken.store(broken, Ordering::SeqCst);
        source_panics.store(panics, Ordering::SeqCst);
        clock.set(f64::from(n) * 0.1);
        ticker.tick(f64::from(n) * 0.1).await.unwrap();
    }
    ticker.finish().await;

    let source = measures(&rt, "source");
    assert_eq!(source.pulls.count, 3, "failed pulls are timed too");
    assert!(source.pulls.sum_seconds >= 0.06, "{source:?}");
    assert_eq!(failures(&source), [0, 1, 1], "input, pull, panic");
    assert_eq!(source.abandoned, 0);
    assert!((source.last_failure_at.unwrap() - 0.2).abs() < 1e-9);
    for id in ["middle", "sink"] {
        let node = measures(&rt, id);
        assert_eq!((node.pulls.count, node.abandoned), (1, 2), "{id}");
        assert_eq!((failures(&node), node.last_failure_at), ([0; 3], None));
        // Its own time only, not the 20 ms its source took
        assert!(node.pulls.sum_seconds < 0.02, "{id}: {node:?}");
    }
}

#[tokio::test]
async fn an_input_that_cannot_take_its_frame_is_an_input_failure_of_the_node() {
    #[derive(Debug)]
    struct Refuses;
    impl InputProgram for Refuses {
        fn populate(
            &mut self,
            _: &rasl_runtime::plan::Resolve<'_>,
        ) -> Result<Option<Frame>, rasl_graph::NodeError> {
            Err(rasl_graph::NodeError::new("3 columns, not 4"))
        }

        fn box_clone(&self) -> Box<dyn InputProgram> {
            Box::new(Refuses)
        }
    }
    let clock = SimClock::new();
    let mut plan = plan(&["source", "sink"], &[("source", "sink")]);
    plan.input_programs
        .insert(("sink".into(), "in".into()), Box::new(Refuses));
    let nodes = vec![
        Probe::new("source").boxed(),
        Probe::sink("sink", 10.0).boxed(),
    ];
    let (mut rt, _u) = sim_runtime(plan, nodes, &clock, None);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticker.tick(0.0).await.unwrap();
    ticker.finish().await;
    let sink = measures(&rt, "sink");
    assert_eq!(sink.failures[0], (FailureCause::Input, 1));
    assert_eq!(failures(&measures(&rt, "source")), [0; 3]);
}

#[tokio::test(start_paused = true)]
async fn pushes_and_the_time_of_a_background_task_are_counted() {
    let source = Probe::push_source("source");
    let mut source = source.with_outputs(rasl_graph::PortSpecs::new([(
        "out",
        rasl_graph::OutputPortSpec::new(&rasl_signal::MATRIX)
            .count(rasl_graph::CountSpec::Fixed(1))
            .pushed(),
    )]));
    source.push_every = Some(0.01);
    let pushes = source.pushes.clone();
    let (mut rt, _u) = runtime(
        plan(&["source", "sink"], &[("source", "sink")]),
        vec![source.boxed(), Probe::sink("sink", 50.0).boxed()],
    );
    run_for(&mut rt, 0.1).await;
    let source = measures(&rt, "source");
    let pushed = count(&source, NodeCount::FramesPushed).expect("it has a pushed output");
    assert_eq!(pushed, pushes.load(Ordering::SeqCst) as u64);
    assert!(pushed > 1, "{pushed}");
    assert!(source.background_seconds > 0.0);
    assert_eq!((source.pulls.count, source.task_panics), (0, 0));
    let sink = measures(&rt, "sink");
    assert_eq!(count(&sink, NodeCount::FramesPushed), None);
    assert_eq!(sink.background_seconds, 0.0);
}

#[tokio::test]
async fn a_node_that_will_not_start_and_one_that_is_disabled_say_so() {
    let clock = SimClock::new();
    let mut bad = Probe::sink("bad", 10.0).broken();
    bad.max_errors = Some(3);
    let (mut rt, mut updater) = sim_runtime(plan(&["bad"], &[]), vec![bad.boxed()], &clock, None);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    let mut late = Probe::sink("late", 10.0);
    late.start_failures = usize::MAX;
    let mut update = PlanUpdate::new(plan(&["bad", "late"], &[]));
    update.nodes = vec![("late".into(), late.boxed().1)];
    update.added = vec!["late".into()];
    updater.update_now(ticker.runtime, update).await.unwrap();
    for n in 0..5 {
        ticker.tick(f64::from(n) * 0.1).await.unwrap();
    }
    let (bad, late) = (
        measures(ticker.runtime, "bad"),
        measures(ticker.runtime, "late"),
    );
    ticker.finish().await;
    assert_eq!(late.state, NodeState::StartFailed);
    assert_eq!((late.start_failures, late.pulls.count), (1, 0));
    assert_eq!((bad.state, bad.disabled), (NodeState::Disabled, 1));
    assert_eq!(failures(&bad), [0, 3, 0], "not pulled once disabled");
}

#[tokio::test]
async fn a_replaced_node_starts_from_zero_and_its_neighbour_goes_on() {
    let clock = SimClock::new();
    let (mut rt, mut updater) = sim_runtime(
        plan(&["old", "kept"], &[]),
        vec![
            Probe::sink("old", 10.0).broken().boxed(),
            Probe::sink("kept", 10.0).boxed(),
        ],
        &clock,
        None,
    );
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticker.tick(0.0).await.unwrap();
    let mut update = PlanUpdate::new(plan(&["old", "kept"], &[]));
    update.nodes = vec![("old".into(), Probe::sink("old", 10.0).boxed().1)];
    update.restarted = vec!["old".into()];
    updater.update_now(ticker.runtime, update).await.unwrap();
    ticker.tick(0.1).await.unwrap();
    ticker.finish().await;
    let (old, kept) = (measures(&rt, "old"), measures(&rt, "kept"));
    assert_eq!((old.pulls.count, failures(&old)), (1, [0; 3]));
    assert_eq!(kept.pulls.count, 2);
}
