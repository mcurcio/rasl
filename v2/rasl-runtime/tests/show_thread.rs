//! The show on its own thread ([`ShowMode::Thread`]), on real time: short runs that check
//! the thread split itself. Everything else about ticks is tested inline, on simulated time.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{plan, Probe, Writes};
use rasl_graph::Node;
use rasl_runtime::{
    PlanUpdate, Runtime, RuntimeError, RuntimeOptions, ShowMode, ShowThreadOptions, SimClock,
};

fn threaded(plan: rasl_runtime::RunPlan, nodes: Vec<(String, Box<dyn Node>)>) -> Runtime {
    Runtime::new(plan, nodes, RuntimeOptions::default()).unwrap()
}

/// Names of the threads a probe's pulls ran on.
fn record_threads(probe: &Probe) -> Arc<Mutex<Vec<String>>> {
    let names: Arc<Mutex<Vec<String>>> = Arc::default();
    let n = Arc::clone(&names);
    *probe.during.lock().unwrap() = Some(Box::new(move || {
        let name = std::thread::current().name().unwrap_or("?").to_string();
        n.lock().unwrap().push(name);
    }));
    names
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_ticks_run_on_the_show_thread_at_the_sinks_rate() {
    let sink = Probe::sink("sink", 100.0);
    let (log, names) = (sink.log.clone(), record_threads(&sink));
    let mut rt = threaded(plan(&["sink"], &[]), vec![sink.boxed()]);
    rt.stop_after(0.3);
    rt.run().await.unwrap();
    rasl_runtime::testing::assert_released(&rt).await;
    let ticks = log.lock().unwrap().ticks.len();
    assert!(
        (28..=31).contains(&ticks),
        "{ticks} ticks in 0.3 s at 100 Hz"
    );
    assert!(names.lock().unwrap().iter().all(|n| n == "rasl-show"));
    // The show came back: its statistics and nodes are readable, and every node stopped
    assert_eq!(
        rt.monitor().get_stats("sink").unwrap().success_count as usize,
        ticks
    );
    assert_eq!(log.lock().unwrap().stops, 1);
    // Ticks run on the plan's grid
    let times: Vec<f64> = log.lock().unwrap().ticks.iter().map(|t| t.t).collect();
    for (n, t) in times.iter().enumerate() {
        assert!((t - n as f64 * 0.01).abs() < 1e-9, "tick {n} at {t}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_an_update_starts_the_new_node_before_it_stops_the_old_one() {
    let (old, sink) = (Probe::new("old"), Probe::sink("sink", 100.0));
    let old_log = old.log.clone();
    let mut rt = threaded(
        plan(&["old", "sink"], &[("old", "sink")]),
        vec![old.boxed(), sink.boxed()],
    );
    let handle = rt.handle();

    let new = Probe::new("new").writes(Writes::PullCount);
    let new_log = new.log.clone();
    let old_running_at_start: Arc<Mutex<Option<bool>>> = Arc::default();
    {
        let (seen, old_log) = (Arc::clone(&old_running_at_start), Arc::clone(&old_log));
        *new.on_start.lock().unwrap() = Some(Box::new(move || {
            *seen.lock().unwrap() = Some(old_log.lock().unwrap().stops == 0);
        }));
    }
    let mut update = PlanUpdate::new(plan(&["new", "sink"], &[("new", "sink")]));
    update.added = vec!["new".into()];
    update.removed = vec!["old".into()];
    update.nodes = vec![("new".into(), new.boxed().1)];

    let driver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let applied = handle.request_update(update).unwrap();
        applied.await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        handle.stop();
    });
    rt.run().await.unwrap();
    rasl_runtime::testing::assert_released(&rt).await;
    driver.await.unwrap();

    assert_eq!(
        *old_running_at_start.lock().unwrap(),
        Some(true),
        "make before break"
    );
    assert_eq!(old_log.lock().unwrap().stops, 1);
    assert!(
        new_log.lock().unwrap().ticks.len() >= 3,
        "the new node is pulled"
    );
    assert!(rt.plan().contains("new") && !rt.plan().contains("old"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_refused_update_leaves_the_running_plan() {
    let sink = Probe::sink("sink", 100.0);
    let log = sink.log.clone();
    let mut rt = threaded(plan(&["sink"], &[]), vec![sink.boxed()]);
    let handle = rt.handle();
    let driver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        // Names a node it brings no object for
        let applied = handle
            .request_update(PlanUpdate::new(plan(&["ghost", "sink"], &[])))
            .unwrap();
        let refused = applied.await.unwrap().is_err();
        tokio::time::sleep(Duration::from_millis(30)).await;
        handle.stop();
        refused
    });
    rt.run().await.unwrap();
    rasl_runtime::testing::assert_released(&rt).await;
    assert!(driver.await.unwrap());
    assert!(!rt.plan().contains("ghost"));
    assert!(log.lock().unwrap().ticks.len() >= 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_pushes_and_statistics_cross_between_the_sides() {
    let src = Probe::push_source("src");
    let pusher = Arc::clone(&src.pusher);
    let reader = Probe::sink("reader", 200.0).writes(Writes::Nothing);
    let log = reader.log.clone();
    let mut rt = threaded(
        plan(&["src", "reader"], &[("src", "reader")]),
        vec![src.boxed(), reader.boxed()],
    );
    let handle = rt.handle();
    let driver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        let p = pusher.lock().unwrap().clone().unwrap();
        p.push(common::matrix_frame(7.0, 1));
        tokio::time::sleep(Duration::from_millis(250)).await;
        let stats = handle.stats();
        handle.stop();
        stats
    });
    rt.run().await.unwrap();
    rasl_runtime::testing::assert_released(&rt).await;
    let stats = driver.await.unwrap();
    assert!(log.lock().unwrap().seen.contains(&Some(7.0)));
    let seen = stats
        .monitor
        .get_stats("reader")
        .map_or(0, |s| s.success_count);
    assert!(
        seen >= 20,
        "published statistics lag by at most 0.1 s: {seen}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_push_source_an_update_adds_reaches_the_show() {
    let reader = Probe::sink("reader", 200.0).writes(Writes::Nothing);
    let log = reader.log.clone();
    let mut rt = threaded(plan(&["reader"], &[]), vec![reader.boxed()]);
    let handle = rt.handle();
    let src = Probe::push_source("src");
    let pusher = Arc::clone(&src.pusher);
    let mut update = PlanUpdate::new(plan(&["src", "reader"], &[("src", "reader")]));
    update.added = vec!["src".into()];
    update.nodes = vec![("src".into(), src.boxed().1)];
    let driver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        handle
            .request_update(update)
            .unwrap()
            .await
            .unwrap()
            .unwrap();
        let p = pusher.lock().unwrap().clone().unwrap();
        p.push(common::matrix_frame(9.0, 1));
        tokio::time::sleep(Duration::from_millis(50)).await;
        handle.stop();
    });
    rt.run().await.unwrap();
    rasl_runtime::testing::assert_released(&rt).await;
    driver.await.unwrap();
    assert!(log.lock().unwrap().seen.contains(&Some(9.0)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_node_whose_start_failed_joins_the_show_when_a_retry_starts_it() {
    let sink = Probe::sink("sink", 100.0);
    let mut rt = threaded(plan(&["sink"], &[]), vec![sink.boxed()]);
    let handle = rt.handle();
    let mut late = Probe::new("late");
    late.start_failures = 1;
    let late_log = late.log.clone();
    let mut update = PlanUpdate::new(plan(&["late", "sink"], &[("late", "sink")]));
    update.added = vec!["late".into()];
    update.nodes = vec![("late".into(), late.boxed().1)];
    let driver = tokio::spawn(async move {
        handle
            .request_update(update)
            .unwrap()
            .await
            .unwrap()
            .unwrap();
        // The retry is due a second after the failed start
        tokio::time::sleep(Duration::from_millis(1300)).await;
        handle.stop();
    });
    rt.run().await.unwrap();
    rasl_runtime::testing::assert_released(&rt).await;
    driver.await.unwrap();
    let log = late_log.lock().unwrap();
    assert_eq!(log.starts, 2);
    assert!(!log.ticks.is_empty(), "pulled once started");
    assert!(rt.unstarted().is_empty());
}

#[tokio::test]
async fn test_real_time_settings_are_tried_and_logged_and_the_show_runs_either_way() {
    // Priority 1 (the lowest) and the memory lock: harmless where the process may use them,
    // logged and skipped where it may not (an unprivileged run, a finite memlock limit).
    // The control side runs on this thread, so a scoped subscriber sees the show's log
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let _logging = tracing::subscriber::set_default(Capture(Arc::clone(&seen)));
    let sink = Probe::sink("sink", 100.0);
    let log = sink.log.clone();
    let options = RuntimeOptions {
        show: ShowMode::Thread(ShowThreadOptions {
            fifo_priority: Some(1),
            cpu: Some(0),
            lock_memory: true,
            ..ShowThreadOptions::default()
        }),
        ..RuntimeOptions::default()
    };
    let mut rt = Runtime::new(plan(&["sink"], &[]), [sink.boxed()], options).unwrap();
    rt.stop_after(0.05);
    rt.run().await.unwrap();
    rasl_runtime::testing::assert_released(&rt).await;
    assert!(log.lock().unwrap().ticks.len() >= 4);
    let seen = seen.lock().unwrap();
    for setting in [
        "show_thread_pinned",
        "show_thread_realtime",
        "show_memory_locked",
    ] {
        let refused = setting
            .replace("show_thread_", "show_thread_not_")
            .replace("show_memory_", "show_memory_not_");
        assert!(
            seen.iter()
                .any(|e| e.starts_with(setting) || e.starts_with(&refused)),
            "{setting}: {seen:?}"
        );
    }
}

#[test]
fn test_a_show_thread_needs_a_real_time_clock() {
    let options = RuntimeOptions {
        clock: Some(Arc::new(SimClock::new())),
        ..RuntimeOptions::default()
    };
    let error = Runtime::new(
        plan(&["sink"], &[]),
        [Probe::sink("sink", 10.0).boxed()],
        options,
    )
    .expect_err("refused");
    assert!(matches!(error, RuntimeError::Clock));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_with_no_rate_driver_the_show_thread_waits_for_the_stop() {
    // No rate driver: the show thread parks until the stop
    let node = Probe::new("idle");
    let mut rt = threaded(plan(&["idle"], &[]), vec![node.boxed()]);
    let handle = rt.handle();
    let stopper = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        handle.stop();
    });
    tokio::time::timeout(Duration::from_secs(2), rt.run())
        .await
        .expect("stops")
        .unwrap();
    stopper.await.unwrap();
}

/// Records the text of the show events that reach the application's subscriber.
struct Capture(Arc<Mutex<Vec<String>>>);

struct EventName<'a>(&'a mut Option<String>);

impl tracing::field::Visit for EventName<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            *self.0 = Some(format!("{value:?}"));
        }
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
        if event.metadata().target() != "rasl_runtime::show" {
            return;
        }
        let mut name = None;
        event.record(&mut EventName(&mut name));
        if let Some(name) = name {
            self.0.lock().unwrap().push(name);
        }
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_the_show_threads_log_events_reach_the_applications_subscriber() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    tracing::subscriber::set_global_default(Capture(Arc::clone(&seen))).unwrap();
    let sink = Probe::sink("sink", 100.0).broken();
    let mut rt = threaded(plan(&["sink"], &[]), vec![sink.boxed()]);
    rt.stop_after(0.05);
    rt.run().await.unwrap();
    rasl_runtime::testing::assert_released(&rt).await;
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|e| e.starts_with("pull_failed node_id=sink")),
        "{seen:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_stop_during_an_update_still_stops_the_nodes_it_replaced() {
    let (old, sink) = (Probe::new("old"), Probe::sink("sink", 100.0));
    let old_log = old.log.clone();
    let mut rt = threaded(
        plan(&["old", "sink"], &[("old", "sink")]),
        vec![old.boxed(), sink.boxed()],
    );
    let handle = rt.handle();
    let new = Probe::new("new");
    let new_log = new.log.clone();
    {
        // The stop arrives while the control side starts the new node
        let stopper = rt.handle();
        *new.on_start.lock().unwrap() = Some(Box::new(move || stopper.stop()));
    }
    let mut update = PlanUpdate::new(plan(&["new", "sink"], &[("new", "sink")]));
    update.added = vec!["new".into()];
    update.removed = vec!["old".into()];
    update.nodes = vec![("new".into(), new.boxed().1)];
    let driver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        handle.request_update(update).unwrap().await.unwrap()
    });
    rt.run().await.unwrap();
    rasl_runtime::testing::assert_released(&rt).await;
    assert!(driver.await.unwrap().is_ok(), "the update was applied");
    assert_eq!(
        old_log.lock().unwrap().stops,
        1,
        "the replaced node stopped"
    );
    assert_eq!(
        new_log.lock().unwrap().stops,
        1,
        "the new node stopped with the run"
    );
    assert!(rt.plan().contains("new"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_more_retried_starts_than_the_queue_holds_all_join_the_show() {
    let sink = Probe::sink("sink", 100.0);
    let mut rt = threaded(plan(&["sink"], &[]), vec![sink.boxed()]);
    let handle = rt.handle();
    let ids: Vec<String> = (0..12).map(|n| format!("late{n}")).collect();
    let mut logs = Vec::new();
    let mut nodes = Vec::new();
    for id in &ids {
        let mut late = Probe::sink(id, 100.0);
        late.start_failures = 1;
        logs.push(late.log.clone());
        nodes.push((id.as_str().into(), late.boxed().1));
    }
    let mut all: Vec<&str> = ids.iter().map(String::as_str).collect();
    all.push("sink");
    let mut update = PlanUpdate::new(plan(&all, &[]));
    update.added = ids.iter().map(|id| id.as_str().into()).collect();
    update.nodes = nodes;
    let driver = tokio::spawn(async move {
        handle
            .request_update(update)
            .unwrap()
            .await
            .unwrap()
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1300)).await;
        handle.stop();
    });
    rt.run().await.unwrap();
    rasl_runtime::testing::assert_released(&rt).await;
    driver.await.unwrap();
    for (id, log) in ids.iter().zip(&logs) {
        let log = log.lock().unwrap();
        assert_eq!(log.starts, 2, "{id}");
        assert!(!log.ticks.is_empty(), "{id} is pulled once started");
        // Once after the failed start, once at the end of the run
        assert_eq!(log.stops, 2, "{id}");
    }
    assert!(rt.unstarted().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_clock_command_sent_during_an_update_applies_to_the_clocks_it_installs() {
    let (p, one) = plan(&["sink"], &[]).with_clock("one", None, 1.0);
    let mut rt = threaded(
        p.on_clock("sink", one),
        vec![Probe::sink("sink", 100.0).boxed()],
    );
    let handle = rt.handle();
    let new = Probe::new("new");
    {
        // Sent while the control side starts the update's new node: after the update took
        // its clocks, before the show swapped them in. It waits for the swap
        let sender = rt.handle();
        *new.on_start.lock().unwrap() = Some(Box::new(move || {
            sender.clock(
                "one",
                rasl_runtime::ClockCommand::SetRate {
                    rate: 2.0,
                    seconds: 0.0,
                },
            );
        }));
    }
    let (next, _) = plan(&["new", "sink"], &[]).with_clock("one", None, 1.0);
    let (next, _) = next.with_clock("two", None, 0.5);
    let mut update = PlanUpdate::new(next.on_clock("sink", one));
    update.added = vec!["new".into()];
    update.nodes = vec![("new".into(), new.boxed().1)];
    let driver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        let applied = handle.request_update(update).unwrap().await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        handle.stop();
        applied
    });
    rt.run().await.unwrap();
    assert!(driver.await.unwrap().is_ok(), "the update was applied");
    let set = rt.clock_set();
    assert_eq!(set.len(), 3, "the update's clocks");
    assert_eq!(set.at(one, 1e6).1, 2.0, "the command reached clock one");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_clock_command_waits_for_an_update_that_kept_a_moved_node() {
    // `moved` goes from clock one to clock two, both at rate 1 and never eased: the update
    // keeps it running. A stop on two sent just after the update must wait for the swap.
    // Applied while the show is still preparing the update (its pulls are slow here), two
    // would freeze from then while `moved` runs on one until the swap, and go back in show
    // time there
    let (p, one) = plan(&["moved"], &[]).with_clock("one", None, 1.0);
    let (p, two) = p.with_clock("two", None, 1.0);
    let moved = Probe::sink("moved", 100.0);
    *moved.during.lock().unwrap() = Some(Box::new(|| {
        std::thread::sleep(Duration::from_millis(40));
    }));
    let log = moved.log.clone();
    let mut rt = threaded(p.on_clock("moved", one), vec![moved.boxed()]);
    let handle = rt.handle();
    // The update's new node starts slowly, so the show runs on the old plan a while
    let new = Probe::new("new");
    *new.on_start.lock().unwrap() = Some(Box::new(|| {
        std::thread::sleep(Duration::from_millis(150));
    }));
    let (next, _) = plan(&["new", "moved"], &[]).with_clock("one", None, 1.0);
    let (next, _) = next.with_clock("two", None, 1.0);
    let mut update = PlanUpdate::new(next.on_clock("moved", two));
    update.added = vec!["new".into()];
    update.nodes = vec![("new".into(), new.boxed().1)];
    let driver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let done = handle.request_update(update).unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        handle.clock("two", rasl_runtime::ClockCommand::Stop { seconds: 0.0 });
        let applied = done.await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        handle.stop();
        applied
    });
    rt.run().await.unwrap();
    assert!(driver.await.unwrap().is_ok(), "the update was applied");
    let log = log.lock().unwrap();
    assert_eq!(log.starts, 1, "the moved node was not restarted");
    for w in log.ticks.windows(2) {
        assert!(w[1].show.t >= w[0].show.t, "show time went back: {w:?}");
    }
    // The stop did reach clock two, after the swap
    let last = log.ticks.last().unwrap();
    assert_eq!(last.show.clock, two);
    assert_eq!(last.show.rate, 0.0);
}
