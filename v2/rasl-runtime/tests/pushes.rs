//! Pushed outputs written in batches ([`rasl_graph::Pusher::push_all`]): every frame of a
//! batch becomes visible at the same tick start, and a later push wins.

mod common;

use std::sync::Arc;

use common::{matrix_frame, plan, runtime, values, Probe};
use rasl_graph::{Pusher, TickContext};
use rasl_runtime::Runtime;

fn tick(n: u64) -> TickContext {
    let t = n as f64 * 0.02;
    TickContext::new(n, t, 0.0, t)
}

fn latest(rt: &Runtime, node: &str) -> Option<Vec<f32>> {
    values(rt.executor().latest.get(&(node.into(), "out".into())))
}

#[tokio::test]
async fn test_a_batch_across_pushers_is_published_at_one_tick_start() {
    let (a, b) = (Probe::push_source("a"), Probe::push_source("b"));
    let (pa, pb) = (Arc::clone(&a.pusher), Arc::clone(&b.pusher));
    let reader = Probe::sink("reader", 50.0);
    let p = plan(&["a", "b", "reader"], &[("a", "reader")]);
    let (mut rt, _updater) = runtime(p, vec![a.boxed(), b.boxed(), reader.boxed()]);
    rt.start_nodes().await.unwrap();
    let (pa, pb) = (
        pa.lock().unwrap().clone().unwrap(),
        pb.lock().unwrap().clone().unwrap(),
    );
    Pusher::push_all(vec![
        (pa.clone(), matrix_frame(1.0, 1)),
        (pb.clone(), matrix_frame(2.0, 1)),
    ])
    .unwrap();
    assert_eq!(
        latest(&rt, "a"),
        None,
        "nothing is published before the tick starts"
    );
    rt.tick(&tick(0), &["reader"]).await;
    assert_eq!(
        (latest(&rt, "a"), latest(&rt, "b")),
        (Some(vec![1.0]), Some(vec![2.0]))
    );

    // Later pushes win, a batch's as much as a single push's
    pa.push(matrix_frame(3.0, 1));
    Pusher::push_all(vec![
        (pa.clone(), matrix_frame(4.0, 1)),
        (pb, matrix_frame(5.0, 1)),
    ])
    .unwrap();
    pa.push(matrix_frame(6.0, 1));
    rt.tick(&tick(1), &["reader"]).await;
    assert_eq!(
        (latest(&rt, "a"), latest(&rt, "b")),
        (Some(vec![6.0]), Some(vec![5.0]))
    );
    rt.stop_nodes().await;
    rasl_runtime::testing::assert_released(&rt).await;
}

#[tokio::test]
async fn test_a_batch_mixing_runtimes_is_refused_whole() {
    let mut pushers = Vec::new();
    let mut runtimes = Vec::new();
    for _ in 0..2 {
        let src = Probe::push_source("src");
        let held = Arc::clone(&src.pusher);
        let (mut rt, _updater) = runtime(plan(&["src"], &[]), vec![src.boxed()]);
        rt.start_nodes().await.unwrap();
        pushers.push(held.lock().unwrap().clone().unwrap());
        runtimes.push(rt);
    }
    let batch = pushers
        .iter()
        .map(|p| (p.clone(), matrix_frame(1.0, 1)))
        .collect();
    assert!(Pusher::push_all(batch).is_err());
    for rt in &mut runtimes {
        rt.tick(&tick(0), &Vec::<&str>::new()).await;
        assert_eq!(
            latest(rt, "src"),
            None,
            "nothing of a refused batch is pushed"
        );
        rt.stop_nodes().await;
        rasl_runtime::testing::assert_released(rt).await;
    }
}

#[tokio::test]
async fn test_a_push_source_an_update_adds_reaches_the_graph() {
    let reader = Probe::sink("reader", 50.0);
    let (mut rt, mut updater) = runtime(plan(&["reader"], &[]), vec![reader.boxed()]);
    rt.start_nodes().await.unwrap();
    rt.tick(&tick(0), &["reader"]).await;

    let src = Probe::push_source("src");
    let held = Arc::clone(&src.pusher);
    let mut update = rasl_runtime::PlanUpdate::new(plan(&["src", "reader"], &[("src", "reader")]));
    update.added = vec!["src".into()];
    update.nodes = vec![("src".into(), src.boxed().1)];
    updater.update_now(&mut rt, update).await.unwrap();
    let pusher = held.lock().unwrap().clone().unwrap();
    pusher.push(matrix_frame(9.0, 1));
    rt.tick(&tick(1), &["reader"]).await;
    assert_eq!(latest(&rt, "src"), Some(vec![9.0]));
    rt.stop_nodes().await;
    rasl_runtime::testing::assert_released(&rt).await;
}

#[tokio::test]
async fn test_a_restarted_push_source_publishes_through_its_new_pusher_only() {
    let src = Probe::push_source("src");
    let old_held = Arc::clone(&src.pusher);
    let reader = Probe::sink("reader", 50.0);
    let p = plan(&["src", "reader"], &[("src", "reader")]);
    let (mut rt, mut updater) = runtime(p.clone(), vec![src.boxed(), reader.boxed()]);
    rt.start_nodes().await.unwrap();
    let old = old_held.lock().unwrap().clone().unwrap();

    let new = Probe::push_source("src");
    let new_held = Arc::clone(&new.pusher);
    let mut update = rasl_runtime::PlanUpdate::new(p);
    update.restarted = vec!["src".into()];
    update.nodes = vec![("src".into(), new.boxed().1)];
    updater.update_now(&mut rt, update).await.unwrap();
    let new = new_held.lock().unwrap().clone().unwrap();
    new.push(matrix_frame(2.0, 1));
    old.push(matrix_frame(1.0, 1));
    rt.tick(&tick(0), &["reader"]).await;
    assert_eq!(
        latest(&rt, "src"),
        Some(vec![2.0]),
        "the stopped node's push goes nowhere"
    );
    rt.stop_nodes().await;
    rasl_runtime::testing::assert_released(&rt).await;
}
