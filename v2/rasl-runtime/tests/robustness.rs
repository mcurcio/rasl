//! What the runtime does when the pieces it is given are wrong: node objects that do not
//! match the plan, nodes that panic, holders that release too often, and updates that race
//! a stop or each other. Python cannot get most of these wrong (its plan holds the nodes,
//! an exception is caught like any other); these tests pin the Rust answers.

mod common;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use common::*;
use rasl_graph::node::context::SharedResource;
use rasl_graph::{Node, NodeContext, NodeError, ResourceKey, TickContext};
use rasl_runtime::{
    InputProgram, PlanUpdate, RunPlan, RuntimeError, RuntimeOptions, SimClock, Ticker, UpdateError,
};
use rasl_signal::Frame;

fn refused(error: UpdateError) -> String {
    match error {
        UpdateError::Refused(e) => e.0,
        UpdateError::Pending(_) => panic!("expected a refusal, got pending"),
    }
}

mod test_node_objects {
    use super::*;

    #[test]
    fn test_a_runtime_refuses_a_plan_node_with_no_object() {
        let err = rasl_runtime::Runtime::new(
            plan(&["a", "b"], &[("a", "b")]),
            vec![Probe::new("a").boxed()],
            RuntimeOptions::default(),
        )
        .expect_err("refused");
        let RuntimeError::Nodes(e) = err else {
            panic!("expected Nodes, got {err:?}")
        };
        assert_eq!(e.missing, vec!["b"]);
    }

    #[test]
    fn test_a_runtime_refuses_an_unexpected_object_and_one_given_twice() {
        let err = rasl_runtime::Runtime::new(
            plan(&["a"], &[]),
            vec![
                Probe::new("a").boxed(),
                Probe::new("a").boxed(),
                Probe::new("z").boxed(),
            ],
            RuntimeOptions::default(),
        )
        .expect_err("refused");
        let RuntimeError::Nodes(e) = err else {
            panic!("expected Nodes, got {err:?}")
        };
        assert_eq!(
            (e.unexpected, e.duplicated),
            (vec!["z".into()], vec!["a".into()])
        );
    }

    #[tokio::test]
    async fn test_an_added_node_with_no_object_refuses_the_update_and_changes_nothing() {
        let sink = Probe::sink("sink", 50.0);
        let log = sink.log.clone();
        let mut rt = runtime(plan(&["sink"], &[]), vec![sink.boxed()]);
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        ticker.tick(0.0).await.unwrap();
        let mut update = PlanUpdate::new(plan(&["new", "sink"], &[("new", "sink")]));
        update.added = vec!["new".into()];
        let why = refused(ticker.runtime.apply_update(update).await.unwrap_err());
        assert!(why.contains("no object for new"), "{why}");
        assert_eq!(ticker.runtime.plan().node_order().len(), 1);
        ticker.tick(0.02).await.unwrap();
        ticker.finish().await;
        assert_eq!(log.lock().unwrap().ticks.len(), 2);
    }

    #[tokio::test]
    async fn test_an_object_for_a_kept_node_refuses_the_update_and_the_running_node_stays() {
        let (a, sink) = (Probe::new("a"), Probe::sink("sink", 50.0));
        let a_log = a.log.clone();
        let p = plan(&["a", "sink"], &[("a", "sink")]);
        let mut rt = runtime(p.clone(), vec![a.boxed(), sink.boxed()]);
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        let mut update = PlanUpdate::new(p);
        update.nodes = vec![("a".into(), Probe::new("a").boxed().1)];
        let why = refused(ticker.runtime.apply_update(update).await.unwrap_err());
        assert!(why.contains("an object not expected for a"), "{why}");
        ticker.tick(0.0).await.unwrap();
        ticker.finish().await;
        let log = a_log.lock().unwrap();
        // The running `a` was neither replaced nor stopped before the end of the run
        assert_eq!((log.starts, log.ticks.len()), (1, 1));
    }

    #[tokio::test]
    async fn test_a_kept_node_the_runtime_does_not_have_refuses_the_update() {
        let mut rt = runtime(
            plan(&["sink"], &[]),
            vec![Probe::sink("sink", 50.0).boxed()],
        );
        let update = PlanUpdate::new(plan(&["ghost", "sink"], &[]));
        let why = refused(rt.apply_update(update).await.unwrap_err());
        assert!(why.contains("no object for ghost"), "{why}");
    }
}

mod test_panics {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn test_a_panicking_pull_fails_only_that_node() {
        let bad = Probe::new("bad").panicking();
        let (other, sink) = (Probe::sink("other", 50.0), Probe::sink("sink", 50.0));
        let (other_log, sink_log) = (other.log.clone(), sink.log.clone());
        let mut rt = runtime(
            plan(&["bad", "sink", "other"], &[("bad", "sink")]),
            vec![bad.boxed(), sink.boxed(), other.boxed()],
        );
        run_for(&mut rt, 0.1).await;
        let stats = rt.monitor().get_stats("bad").cloned().unwrap();
        assert_eq!(stats.success_count, 0);
        assert!(stats.failure_count >= 5);
        assert_eq!(
            stats.last_error.as_deref(),
            Some("panicked: index out of bounds")
        );
        // The sink it feeds is not pulled; every other node runs on
        assert!(sink_log.lock().unwrap().ticks.is_empty());
        assert!(other_log.lock().unwrap().ticks.len() >= 5);
        // The run stopped normally: every node was stopped
        assert_eq!(other_log.lock().unwrap().stops, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_panicking_pull_counts_toward_disabling_the_node() {
        let clock = SimClock::new();
        let bad = Probe::new("bad").panicking();
        let mut rt = sim_runtime(
            plan(&["bad", "sink"], &[("bad", "sink")]),
            vec![bad.boxed(), Probe::sink("sink", 50.0).boxed()],
            &clock,
            Some(3),
        );
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        for n in 0..4 {
            ticker.tick(f64::from(n) * 0.02).await.unwrap();
        }
        assert!(ticker.runtime.executor.disabled.contains("bad"));
        ticker.finish().await;
    }

    #[tokio::test]
    async fn test_a_rate_function_that_panics_during_an_update_refuses_it() {
        let sink = Probe::sink("sink", 50.0);
        let log = sink.log.clone();
        let p = plan(&["sink"], &[]);
        let mut rt = runtime(p.clone(), vec![sink.boxed()]);
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        let replacement = Probe::sink("sink", 50.0);
        replacement.rate_panics.store(true, Ordering::SeqCst);
        let mut update = PlanUpdate::new(p);
        update.restarted = vec!["sink".into()];
        update.nodes = vec![replacement.boxed()]
            .into_iter()
            .map(|(id, n)| (id.into(), n))
            .collect();
        let why = refused(ticker.runtime.apply_update(update).await.unwrap_err());
        assert!(
            why.contains("panicked") && why.contains("an interval"),
            "{why}"
        );
        // The old sink was never stopped and still runs at its rate
        assert_eq!(
            ticker.runtime.rate_drivers(),
            &vec![("sink".to_string(), 50.0)]
        );
        ticker.tick(0.0).await.unwrap();
        ticker.finish().await;
        assert_eq!(log.lock().unwrap().ticks.len(), 1);
    }

    #[tokio::test]
    async fn test_a_panicking_end_tick_is_that_nodes_failure() {
        let sink = Probe::sink("sink", 50.0);
        sink.end_tick_panics.store(true, Ordering::SeqCst);
        let mut rt = runtime(plan(&["sink"], &[]), vec![sink.boxed()]);
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        ticker.tick(0.0).await.unwrap();
        ticker.tick(0.02).await.unwrap();
        let stats = ticker.runtime.monitor().get_stats("sink").cloned().unwrap();
        ticker.finish().await;
        assert_eq!(stats.failure_count, 2);
        assert_eq!(
            stats.last_error.as_deref(),
            Some("panicked: end of tick exploded")
        );
    }

    #[tokio::test]
    async fn test_a_panicking_start_in_an_update_is_a_failed_start() {
        let sink = Probe::sink("sink", 50.0);
        let mut rt = runtime(plan(&["sink"], &[]), vec![sink.boxed()]);
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        let added = Probe::sink("added", 50.0);
        added.start_panics.store(true, Ordering::SeqCst);
        let mut update = PlanUpdate::new(plan(&["sink", "added"], &[]));
        update.added = vec!["added".into()];
        update.nodes = vec![("added".into(), added.boxed().1)];
        ticker.runtime.apply_update(update).await.unwrap();
        assert_eq!(ticker.runtime.unstarted(), vec!["added"]);
        ticker.tick(0.0).await.unwrap();
        ticker.finish().await;
    }
}

mod test_resource_holds {
    use super::*;

    fn shared() -> ResourceKey {
        ResourceKey {
            kind: "test.sender".into(),
            params: vec![],
        }
    }

    /// Holds the shared sender from `start`; releases it in `stop` whether or not it got it.
    struct Sharer {
        probe: Probe,
        fail_start: bool,
    }

    #[async_trait::async_trait]
    impl Node for Sharer {
        fn id(&self) -> &str {
            &self.probe.id
        }
        fn inputs(&self) -> &rasl_graph::PortSpecs<rasl_graph::InputPortSpec> {
            self.probe.inputs()
        }
        fn outputs(&self) -> &rasl_graph::PortSpecs<rasl_graph::OutputPortSpec> {
            self.probe.outputs()
        }
        fn metadata(&self) -> &rasl_signal::Metadata {
            self.probe.metadata()
        }
        fn pull_rate(&self, w: &rasl_graph::Wiring) -> Option<f64> {
            self.probe.pull_rate(w)
        }
        async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
            if self.fail_start {
                return Err(NodeError::new("bad address"));
            }
            ctx.resources
                .acquire(
                    shared(),
                    Box::new(|| Box::pin(async { Ok(Arc::new(()) as SharedResource) })),
                    Box::new(|_| Box::pin(async {})),
                )
                .await
                .map_err(|e| NodeError::new(e.0))?;
            Ok(())
        }
        async fn stop(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
            ctx.resources.release(&shared()).await;
            Ok(())
        }
        fn pull(
            &mut self,
            _tick: &TickContext,
            _io: &mut dyn rasl_graph::PortIo,
        ) -> Result<(), NodeError> {
            Ok(())
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    fn sharer(id: &str, fail_start: bool) -> (std::sync::Arc<str>, Box<dyn Node>) {
        (
            id.into(),
            Box::new(Sharer {
                probe: Probe::sink(id, 50.0),
                fail_start,
            }),
        )
    }

    #[tokio::test]
    async fn test_a_failed_start_cannot_release_a_resource_another_node_holds() {
        let (id, node) = sharer("a", false);
        let mut rt = runtime(plan(&["a"], &[]), vec![(id.to_string(), node)]);
        let ticker = Ticker::start(&mut rt).await.unwrap();
        assert_eq!(ticker.runtime.resources().holders(&shared()), Some(1));
        // `b`'s start fails before it acquires; its stop releases anyway
        let mut update = PlanUpdate::new(plan(&["a", "b"], &[]));
        update.added = vec!["b".into()];
        update.nodes = vec![sharer("b", true)];
        ticker.runtime.apply_update(update).await.unwrap();
        assert_eq!(ticker.runtime.unstarted(), vec!["b"]);
        assert_eq!(ticker.runtime.resources().holders(&shared()), Some(1));
        ticker.finish().await;
    }
}

mod test_update_races {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn test_a_waiting_update_is_dropped_when_the_run_stops() {
        let p = plan(&["sink"], &[]);
        let mut rt = runtime(p.clone(), vec![Probe::sink("sink", 50.0).boxed()]);
        let handle = rt.handle();
        handle.stop();
        let done = handle.request_update(PlanUpdate::new(p)).unwrap();
        rt.run().await.unwrap();
        assert!(
            done.await.is_err(),
            "the update's receiver ends with the run"
        );
    }

    #[tokio::test]
    async fn test_a_second_update_is_refused_while_one_is_being_applied() {
        let p = plan(&["sink"], &[]);
        let mut rt = runtime(p.clone(), vec![Probe::sink("sink", 50.0).boxed()]);
        let handle = rt.handle();
        let ticker = Ticker::start(&mut rt).await.unwrap();
        // The added node asks for another update from inside its start, mid-swap
        let added = Probe::new("added");
        let answer: Arc<Mutex<Option<bool>>> = Arc::default();
        {
            let (answer, p) = (Arc::clone(&answer), p.clone());
            *added.on_start.lock().unwrap() = Some(Box::new(move || {
                let refused = handle.request_update(PlanUpdate::new(p.clone())).is_err();
                *answer.lock().unwrap() = Some(refused);
            }));
        }
        let mut update = PlanUpdate::new(plan(&["added", "sink"], &[]));
        update.added = vec!["added".into()];
        update.nodes = vec![("added".into(), added.boxed().1)];
        ticker.runtime.apply_update(update).await.unwrap();
        ticker.finish().await;
        assert_eq!(*answer.lock().unwrap(), Some(true));
    }
}

/// An input program that fills its port once, then fails as a source of the wrong type would.
#[derive(Clone)]
struct GoodThenBad {
    calls: usize,
}

impl InputProgram for GoodThenBad {
    fn populate(
        &mut self,
        _resolve: &rasl_runtime::plan::Resolve<'_>,
    ) -> Result<Option<Frame>, NodeError> {
        self.calls += 1;
        if self.calls == 1 {
            Ok(Some(matrix_frame(7.0, 2)))
        } else {
            Err(NodeError::new("the port does not take MatrixPayload"))
        }
    }

    fn box_clone(&self) -> Box<dyn InputProgram> {
        Box::new(self.clone())
    }
}

/// Python's routing test of this name also checks the port keeps its last good frame when a
/// fill fails; in Rust keeping it is the runtime's job (rasl-graph's `populate` returns `Err`).
#[tokio::test]
async fn test_a_source_that_fails_its_type_check_publishes_nothing() {
    let mut p: RunPlan = plan(&["a", "sink"], &[("a", "sink")]);
    p.input_programs.insert(
        ("sink".into(), "in".into()),
        Box::new(GoodThenBad { calls: 0 }),
    );
    let sink = Probe::sink("sink", 50.0);
    let log = sink.log.clone();
    let mut rt = runtime(p, vec![Probe::new("a").boxed(), sink.boxed()]);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticker.tick(0.0).await.unwrap();
    ticker.tick(0.02).await.unwrap();
    let kept = values(ticker.runtime.node_runtime("sink").unwrap().input("in"));
    ticker.finish().await;
    assert_eq!(kept, Some(vec![7.0, 7.0]));
    // The failed fill failed the sink's pull: it ran once
    assert_eq!(log.lock().unwrap().ticks.len(), 1);
}
