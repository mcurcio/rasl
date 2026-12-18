//! What the runtime does when the pieces it is given are wrong: node objects that do not
//! match the plan, nodes that panic, holders that release too often, and updates that race
//! a stop or each other. Python cannot get most of these wrong (its plan holds the nodes,
//! an exception is caught like any other); these tests pin the Rust answers.

mod common;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use common::*;
use rasl_graph::NodeError;
use rasl_runtime::{
    InputProgram, PlanUpdate, RunPlan, RuntimeError, RuntimeOptions, SimClock, Ticker, UpdateError,
};
use rasl_signal::Frame;

fn refused(error: UpdateError) -> String {
    match error {
        UpdateError::Refused(rasl_runtime::UpdateRefused::Invalid(why)) => why,
        UpdateError::Refused(e) => panic!("expected an invalid update, got {e}"),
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
        rasl_runtime::testing::assert_released(&rt).await;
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
        rasl_runtime::testing::assert_released(&rt).await;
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
        assert!(ticker.runtime.executor().disabled.contains("bad"));
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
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
        rasl_runtime::testing::assert_released(&rt).await;
        assert_eq!(log.lock().unwrap().ticks.len(), 1);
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
        rasl_runtime::testing::assert_released(&rt).await;
    }
}

mod test_reloads {
    use super::*;
    use rasl_graph::{NodeConfigError, NodeKind, NodeType};
    use rasl_runtime::{NewSettings, NodeSettings};
    use serde_json::json;

    /// Builds a 25 Hz sink from settings, sharing its log through `BUILT`; `"mode": "typo"`
    /// refuses to build.
    static BUILT: Mutex<Vec<SharedLog>> = Mutex::new(Vec::new());

    fn build(
        config: &rasl_graph::ConfigValue,
    ) -> Result<Box<dyn rasl_graph::Node>, NodeConfigError> {
        if config["mode"] == "typo" {
            return Err(NodeConfigError::field("mode", "no such mode"));
        }
        let probe = Probe::sink(config["id"].as_str().unwrap(), 25.0);
        BUILT.lock().unwrap().push(probe.log.clone());
        Ok(probe.boxed().1)
    }

    static PROBE: NodeType =
        NodeType::new("Probe", NodeKind::Sink, build, || json!({})).with_update(probe_update);

    fn settings(id: &str, mode: &str) -> NewSettings {
        NewSettings {
            id: id.into(),
            node_type: &PROBE,
            config: json!({"id": id, "mode": mode}),
        }
    }

    /// Two sinks, with the settings they were built from in the plan.
    fn two_sinks() -> (RunPlan, Probe, Probe) {
        let mut p = plan(&["a", "b"], &[]);
        for id in ["a", "b"] {
            p.settings.insert(
                id.into(),
                NodeSettings {
                    node_type: &PROBE,
                    config: json!({"id": id, "mode": "start"}),
                },
            );
        }
        (p, Probe::sink("a", 50.0), Probe::sink("b", 50.0))
    }

    #[tokio::test]
    async fn test_new_settings_for_a_node_whose_settings_are_not_known_are_refused() {
        let (_, a, b) = two_sinks();
        let p = plan(&["a", "b"], &[]);
        let mut rt = runtime(p.clone(), vec![a.boxed(), b.boxed()]);
        let ticker = Ticker::start(&mut rt).await.unwrap();
        let mut update = PlanUpdate::new(p);
        update.updated = vec![settings("a", "brighter")];
        let why = refused(ticker.runtime.apply_update(update).await.unwrap_err());
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
        assert_eq!(
            why,
            "node a has new settings but its current settings are not known"
        );
    }

    #[tokio::test]
    async fn test_settings_taken_in_place_are_the_old_ones_of_the_next_update() {
        let (p, a, b) = two_sinks();
        let mut rt = runtime(p.clone(), vec![a.boxed(), b.boxed()]);
        let ticker = Ticker::start(&mut rt).await.unwrap();
        let mut update = PlanUpdate::new(p.clone());
        update.updated = vec![settings("a", "brighter")];
        ticker.runtime.apply_update(update).await.unwrap();
        assert_eq!(
            ticker.runtime.plan().settings["a"].config["mode"],
            "brighter"
        );
        assert_eq!(ticker.runtime.plan().settings["b"].config["mode"], "start");
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
    }

    #[tokio::test]
    async fn test_settings_a_node_takes_in_place_are_applied_and_it_keeps_running() {
        let (p, a, b) = two_sinks();
        let (applied, log) = (Arc::clone(&a.applied), a.log.clone());
        let mut rt = runtime(p.clone(), vec![a.boxed(), b.boxed()]);
        let ticker = Ticker::start(&mut rt).await.unwrap();
        let mut update = PlanUpdate::new(p);
        update.updated = vec![settings("a", "brighter")];
        ticker.runtime.apply_update(update).await.unwrap();
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
        assert_eq!(applied.lock().unwrap()[0]["mode"], "brighter");
        assert_eq!(log.lock().unwrap().starts, 1);
    }

    #[tokio::test]
    async fn test_a_running_node_gets_the_updates_transition_and_zero_by_default() {
        let (p, a, b) = two_sinks();
        let transitions = Arc::clone(&a.transitions);
        let mut rt = runtime(p.clone(), vec![a.boxed(), b.boxed()]);
        let ticker = Ticker::start(&mut rt).await.unwrap();
        let mut update = PlanUpdate::new(p.clone());
        update.updated = vec![settings("a", "brighter")];
        ticker.runtime.apply_update(update).await.unwrap();
        let mut update = PlanUpdate::new(p);
        update.updated = vec![settings("a", "dimmer")];
        update.transition = 0.75;
        ticker.runtime.apply_update(update).await.unwrap();
        ticker.finish().await;
        assert_eq!(*transitions.lock().unwrap(), vec![0.0, 0.75]);
    }

    #[tokio::test]
    async fn test_a_transition_below_zero_or_not_finite_is_refused_and_applies_nothing() {
        for bad in [-0.5, f64::NAN, f64::INFINITY, 3600.5, 1e300] {
            let (p, a, b) = two_sinks();
            let applied = Arc::clone(&a.applied);
            let mut rt = runtime(p.clone(), vec![a.boxed(), b.boxed()]);
            let ticker = Ticker::start(&mut rt).await.unwrap();
            let mut update = PlanUpdate::new(p);
            update.updated = vec![settings("a", "brighter")];
            update.transition = bad;
            let why = refused(ticker.runtime.apply_update(update).await.unwrap_err());
            ticker.finish().await;
            assert!(
                why.starts_with("transition must be 0 to 3600 seconds"),
                "{why}"
            );
            assert!(applied.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn test_one_refused_setting_refuses_the_whole_update_and_applies_none() {
        let (p, a, b) = two_sinks();
        let applied = Arc::clone(&a.applied);
        let mut rt = runtime(p.clone(), vec![a.boxed(), b.boxed()]);
        let ticker = Ticker::start(&mut rt).await.unwrap();
        let mut update = PlanUpdate::new(p);
        update.updated = vec![settings("a", "brighter"), settings("b", "refuse")];
        let why = refused(ticker.runtime.apply_update(update).await.unwrap_err());
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
        assert_eq!(why, "node b: refused");
        assert!(applied.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_a_node_that_cannot_take_its_settings_in_place_is_restarted_as_built() {
        let (p, a, b) = two_sinks();
        let old = a.log.clone();
        let mut rt = runtime(p.clone(), vec![a.boxed(), b.boxed()]);
        let ticker = Ticker::start(&mut rt).await.unwrap();
        let mut update = PlanUpdate::new(p);
        update.updated = vec![settings("a", "restart")];
        ticker.runtime.apply_update(update).await.unwrap();
        let rates = ticker.runtime.rate_drivers().clone();
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
        assert_eq!(old.lock().unwrap().stops, 1);
        let built = BUILT.lock().unwrap();
        let fresh = built.iter().find(|l| l.lock().unwrap().starts == 1);
        assert!(
            fresh.is_some(),
            "the node built while preparing was started"
        );
        assert_eq!(
            rates,
            vec![("a".to_string(), 25.0), ("b".to_string(), 50.0)]
        );
    }

    #[tokio::test]
    async fn test_a_restart_whose_new_node_cannot_be_built_refuses_the_update() {
        let (p, a, b) = two_sinks();
        let log = a.log.clone();
        let mut rt = runtime(p.clone(), vec![a.boxed(), b.boxed()]);
        let ticker = Ticker::start(&mut rt).await.unwrap();
        let mut update = PlanUpdate::new(p);
        // A changed id is a restart; the new node's settings do not build
        update.updated = vec![NewSettings {
            config: json!({"id": "renamed", "mode": "typo"}),
            ..settings("a", "")
        }];
        let why = refused(ticker.runtime.apply_update(update).await.unwrap_err());
        assert_eq!(why, "node a: no such mode");
        assert_eq!(log.lock().unwrap().stops, 0);
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
    }

    #[tokio::test]
    async fn test_a_running_node_refusing_its_settings_refuses_the_whole_update() {
        let (p, a, b) = two_sinks();
        let applied = Arc::clone(&a.applied);
        let mut rt = runtime(p.clone(), vec![a.boxed(), b.boxed()]);
        let ticker = Ticker::start(&mut rt).await.unwrap();
        let mut update = PlanUpdate::new(p);
        update.updated = vec![settings("a", "brighter"), settings("b", "busy")];
        let why = refused(ticker.runtime.apply_update(update).await.unwrap_err());
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
        assert_eq!(why, "node b: not now");
        assert!(applied.lock().unwrap().is_empty(), "a committed nothing");
    }

    #[tokio::test]
    async fn test_a_panicking_prepare_refuses_the_update() {
        let (p, a, b) = two_sinks();
        let mut rt = runtime(p.clone(), vec![a.boxed(), b.boxed()]);
        let ticker = Ticker::start(&mut rt).await.unwrap();
        let mut update = PlanUpdate::new(p);
        update.updated = vec![settings("b", "panic")];
        let why = refused(ticker.runtime.apply_update(update).await.unwrap_err());
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
        assert_eq!(why, "node b: panicked: prepare exploded");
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
        rasl_runtime::testing::assert_released(&rt).await;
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
        rasl_runtime::testing::assert_released(&rt).await;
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
    rasl_runtime::testing::assert_released(&rt).await;
    assert_eq!(kept, Some(vec![7.0, 7.0]));
    // The failed fill failed the sink's pull: it ran once
    assert_eq!(log.lock().unwrap().ticks.len(), 1);
}
