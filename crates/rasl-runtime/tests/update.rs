//! The updater ([`rasl_runtime::Updater`]): the runtime's one sender of plan updates, and
//! the report it answers with.
mod common;

use std::pin::pin;

use common::*;
use rasl_graph::{NodeConfigError, NodeKind, NodeType};
use rasl_runtime::{
    Generation, NewSettings, NodeSettings, PlanUpdate, RunPlan, Ticker, UpdateError,
};
use serde_json::json;

fn build(config: &rasl_graph::ConfigValue) -> Result<Box<dyn rasl_graph::Node>, NodeConfigError> {
    Ok(Probe::sink(config["id"].as_str().unwrap(), 25.0).boxed().1)
}

static PROBE: NodeType =
    NodeType::new("Probe", NodeKind::Sink, build, || json!({})).with_update(probe_update);
static OTHER: NodeType =
    NodeType::new("Other", NodeKind::Sink, build, || json!({})).with_update(probe_update);

fn settings(id: &str, node_type: &'static NodeType, mode: &str) -> NewSettings {
    NewSettings {
        id: id.into(),
        node_type,
        config: json!({"id": id, "mode": mode}),
    }
}

/// Sink `a` with the settings it was built from in the plan.
fn one_sink() -> RunPlan {
    let mut p = plan(&["a"], &[]);
    p.settings.insert(
        "a".into(),
        NodeSettings {
            node_type: &PROBE,
            config: json!({"id": "a", "mode": "start"}),
        },
    );
    p
}

fn names(list: &[std::sync::Arc<str>]) -> Vec<&str> {
    list.iter().map(|id| &**id).collect()
}

/// Poll `future` once, so it hands its update over, then drop it.
async fn hand_over_and_drop<F: std::future::Future>(future: F) {
    let mut future = pin!(future);
    tokio::select! {
        biased;
        _ = &mut future => panic!("answered before the runtime applied it"),
        () = std::future::ready(()) => {}
    }
}

/// A setting the type takes in place is reported in place; a type change is reported
/// restarted (the runtime rebuilt the node), never also in place. Each applied update
/// gets the next generation; a refused one gets none.
#[tokio::test]
async fn the_report_says_how_each_node_changed_and_counts_generations() {
    let p = one_sink();
    let (mut rt, mut updater) = runtime(p.clone(), vec![Probe::sink("a", 25.0).boxed()]);
    let ticker = Ticker::start(&mut rt).await.unwrap();

    let mut update = PlanUpdate::new(p.clone());
    update.updated = vec![settings("a", &PROBE, "brighter")];
    update.transition = 2.0;
    let report = updater.update_now(ticker.runtime, update).await.unwrap();
    assert_eq!(report.generation, Generation(1));
    assert_eq!(names(&report.summary.updated_in_place), ["a"]);
    assert!(report.summary.restarted.is_empty());
    assert_eq!(report.summary.fade_seconds, 2.0);

    let mut refused = PlanUpdate::new(p.clone());
    refused.updated = vec![settings("a", &PROBE, "refuse")];
    assert!(matches!(
        updater.update_now(ticker.runtime, refused).await,
        Err(UpdateError::Refused(_))
    ));

    let mut update = PlanUpdate::new(p.clone());
    update.updated = vec![settings("a", &OTHER, "brighter")];
    let report = updater.update_now(ticker.runtime, update).await.unwrap();
    assert_eq!(
        report.generation,
        Generation(2),
        "the refusal took no number"
    );
    assert_eq!(names(&report.summary.restarted), ["a"]);
    assert!(report.summary.updated_in_place.is_empty());

    let report = updater
        .update_now(ticker.runtime, PlanUpdate::new(p))
        .await
        .unwrap();
    assert_eq!(report.generation, Generation(3));
    ticker.finish().await;
    rasl_runtime::testing::assert_released(&rt).await;
}

/// No "already pending": an update whose call was dropped is still applied, and the next
/// call waits for it, so both apply in order.
#[tokio::test]
async fn an_update_after_a_dropped_one_waits_for_it_and_both_apply_in_order() {
    let (mut rt, mut updater) = runtime(
        plan(&["sink"], &[]),
        vec![Probe::sink("sink", 50.0).boxed()],
    );
    let ticker = Ticker::start(&mut rt).await.unwrap();
    let mut first = PlanUpdate::new(plan(&["one", "sink"], &[]));
    first.added = vec!["one".into()];
    first.nodes = vec![("one".into(), Probe::new("one").boxed().1)];
    hand_over_and_drop(updater.update(first)).await;
    let mut second = PlanUpdate::new(plan(&["one", "two", "sink"], &[]));
    second.added = vec!["two".into()];
    second.nodes = vec![("two".into(), Probe::new("two").boxed().1)];
    let report = updater.update_now(ticker.runtime, second).await.unwrap();
    assert_eq!(
        report.generation,
        Generation(2),
        "the dropped one went first"
    );
    assert!(ticker.runtime.plan().contains("one") && ticker.runtime.plan().contains("two"));
    ticker.finish().await;
    rasl_runtime::testing::assert_released(&rt).await;
}

/// The same through a running runtime: the second call waits for the first to end.
#[tokio::test(start_paused = true)]
async fn on_a_running_runtime_a_dropped_update_still_applies_first() {
    let (mut rt, mut updater) = runtime(
        plan(&["sink"], &[]),
        vec![Probe::sink("sink", 50.0).boxed()],
    );
    let handle = rt.handle();
    let driver = async {
        let mut first = PlanUpdate::new(plan(&["one", "sink"], &[]));
        first.added = vec!["one".into()];
        first.nodes = vec![("one".into(), Probe::new("one").boxed().1)];
        hand_over_and_drop(updater.update(first)).await;
        let mut second = PlanUpdate::new(plan(&["one", "two", "sink"], &[]));
        second.added = vec!["two".into()];
        second.nodes = vec![("two".into(), Probe::new("two").boxed().1)];
        let report = updater.update(second).await;
        handle.stop();
        report
    };
    let (ran, report) = tokio::join!(rt.run(), driver);
    ran.unwrap();
    assert_eq!(report.unwrap().generation, Generation(2));
    assert!(rt.plan().contains("one") && rt.plan().contains("two"));
    rasl_runtime::testing::assert_released(&rt).await;
}

/// An update waiting when the run ends is never applied: `Stopped`.
#[tokio::test(start_paused = true)]
async fn an_update_waiting_when_the_run_ends_is_stopped() {
    let p = plan(&["sink"], &[]);
    let (mut rt, mut updater) = runtime(p.clone(), vec![Probe::sink("sink", 50.0).boxed()]);
    rt.handle().stop();
    let mut update = pin!(updater.update(PlanUpdate::new(p)));
    tokio::select! {
        biased;
        _ = &mut update => panic!("answered before a run"),
        () = std::future::ready(()) => {}
    }
    rt.run().await.unwrap();
    rasl_runtime::testing::assert_released(&rt).await;
    assert_eq!(update.await, Err(UpdateError::Stopped));
}

/// Dropping the runtime answers the update waiting `Stopped`, and every later one at once.
#[tokio::test]
async fn a_dropped_runtime_stops_the_waiting_update_and_every_later_one() {
    let p = plan(&["sink"], &[]);
    let (rt, mut updater) = runtime(p.clone(), vec![Probe::sink("sink", 50.0).boxed()]);
    let waiting = async {
        let answer = updater.update(PlanUpdate::new(p.clone())).await;
        (answer, updater)
    };
    let dropper = async {
        tokio::task::yield_now().await;
        drop(rt);
    };
    let ((answer, mut updater), ()) =
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(waiting, dropper)
        })
        .await
        .expect("the waiting update is answered when the runtime drops");
    assert_eq!(answer, Err(UpdateError::Stopped));
    let later = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        updater.update(PlanUpdate::new(p)),
    )
    .await
    .expect("an update sent after the drop is answered");
    assert_eq!(later, Err(UpdateError::Stopped), "sent after the drop");
}
