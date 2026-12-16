//! Runtime: when ticks happen, what nodes are told, and what never runs. A port of
//! `tests/runtime/test_runtime.py`; each test keeps its Python name.

mod common;

use std::sync::atomic::Ordering;
use std::sync::Arc;

use common::*;
use rasl_graph::{CountSpec, Edge, OutputPortSpec, PortSpecs, Slice};
use rasl_runtime::{
    find_rate_drivers, find_undriven, start_retry_delay, PlanUpdate, RunPlan, SimClock, Ticker,
};
use rasl_signal::MATRIX;

mod test_what_is_driven {
    use super::*;

    #[test]
    fn test_rate_drivers_are_the_nodes_that_declare_a_rate() {
        let rt = runtime(
            plan(&["src", "out"], &[("src", "out")]),
            vec![Probe::new("src").boxed(), Probe::sink("out", 25.0).boxed()],
        );
        assert_eq!(rt.rate_drivers(), &vec![("out".to_string(), 25.0)]);
    }

    #[test]
    fn test_a_rate_must_be_positive_and_finite() {
        for hz in [0.0, -1.0, f64::INFINITY, f64::NAN] {
            let nodes: std::collections::HashMap<Arc<str>, Box<dyn rasl_graph::Node>> =
                [("out".into(), Probe::sink("out", hz).boxed().1)].into_iter().collect();
            let error = find_rate_drivers(&plan(&["out"], &[]), &nodes).unwrap_err();
            assert!(error.0.contains("pull rate"), "{}", error.0);
        }
    }

    #[test]
    fn test_nodes_not_upstream_of_a_rate_driver_are_undriven() {
        let rt = runtime(
            plan(
                &["src", "mid", "out", "stray", "dead_end"],
                &[("src", "mid"), ("mid", "out"), ("src", "dead_end")],
            ),
            vec![
                Probe::new("src").boxed(),
                Probe::new("mid").boxed(),
                Probe::sink("out", 10.0).boxed(),
                Probe::new("stray").boxed(),
                Probe::new("dead_end").boxed(),
            ],
        );
        let mut undriven = rt.undriven().to_vec();
        undriven.sort();
        assert_eq!(undriven, vec!["dead_end", "stray"]);
    }

    #[test]
    fn test_with_no_rate_driver_every_node_is_undriven() {
        let p = plan(&["src", "out"], &[("src", "out")]);
        let nodes: std::collections::HashMap<Arc<str>, Box<dyn rasl_graph::Node>> = [
            ("src".into(), Probe::new("src").boxed().1),
            ("out".into(), Probe::new("out").boxed().1),
        ]
        .into_iter()
        .collect();
        assert_eq!(find_undriven(&p, &nodes, &[]), vec!["src", "out"]);
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_graph_nothing_drives_loads_and_idles() {
        let (src, out) = (Probe::new("src"), Probe::new("out"));
        let (src_log, out_log) = (src.log.clone(), out.log.clone());
        let mut rt = runtime(plan(&["src", "out"], &[("src", "out")]), vec![src.boxed(), out.boxed()]);
        run_for(&mut rt, 0.15).await;
        assert!(src_log.lock().unwrap().ticks.is_empty() && out_log.lock().unwrap().ticks.is_empty());
        assert_eq!(src_log.lock().unwrap().starts, 1);
        assert_eq!(rt.scheduler.tick_count, 0);
    }
}

mod test_ticks {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn test_t_and_dt_are_the_due_times_not_the_wake_up_times() {
        let sink = Probe::sink("out", 50.0);
        let log = sink.log.clone();
        let mut rt = runtime(plan(&["out"], &[]), vec![sink.boxed()]);
        run_for(&mut rt, 0.25).await;
        let ticks = &log.lock().unwrap().ticks;
        assert!(ticks.len() >= 8);
        for (n, tick) in ticks.iter().enumerate() {
            assert_eq!(tick.tick, n as u64);
            assert!(approx(tick.t, n as f64 / 50.0));
        }
        // A sink is told its own dt, like any node
        assert_eq!(ticks[0].dt, 0.0);
        assert!(ticks[1..].iter().all(|t| approx(t.dt, 1.0 / 50.0)));
    }

    #[tokio::test(start_paused = true)]
    async fn test_the_scheduler_records_when_it_ran_and_last_ticked() {
        let mut rt = runtime(plan(&["out"], &[]), vec![Probe::sink("out", 50.0).boxed()]);
        assert!(rt.scheduler.run_started_at == 0.0 && rt.scheduler.last_tick_at.is_none());
        let before = rt.clock().now();
        run_for(&mut rt, 0.2).await;
        let now = rt.clock().now();
        let s = &rt.scheduler;
        assert!(before <= s.run_started_at && s.run_started_at <= now);
        let last = s.last_tick_at.unwrap();
        assert!(s.run_started_at <= last && last <= now);
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_rate_below_one_hz_is_not_pulled_every_second() {
        let (slow, fast) = (Probe::sink("slow", 2.5), Probe::sink("fast", 20.0));
        let log = slow.log.clone();
        let mut rt = runtime(plan(&["slow", "fast"], &[]), vec![slow.boxed(), fast.boxed()]);
        run_for(&mut rt, 0.9).await;
        let ts: Vec<f64> = log.lock().unwrap().ticks.iter().map(|t| (t.t * 1e6).round() / 1e6).collect();
        assert_eq!(ts, vec![0.0, 0.4, 0.8]);
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_shared_upstream_node_runs_once_per_tick_with_its_own_dt() {
        let (src, a, b) = (Probe::new("src"), Probe::sink("a", 30.0), Probe::sink("b", 20.0));
        let (sl, al, bl) = (src.log.clone(), a.log.clone(), b.log.clone());
        let mut rt = runtime(
            plan(&["src", "a", "b"], &[("src", "a"), ("src", "b")]),
            vec![src.boxed(), a.boxed(), b.boxed()],
        );
        run_for(&mut rt, 0.3).await;
        let round = |t: f64| (t * 1e6).round() as i64;
        let mut expected: Vec<i64> = al.lock().unwrap().ticks.iter().chain(&bl.lock().unwrap().ticks).map(|t| round(t.t)).collect();
        expected.sort();
        expected.dedup();
        let src_ticks = sl.lock().unwrap().ticks.clone();
        assert_eq!(src_ticks.iter().map(|t| round(t.t)).collect::<Vec<_>>(), expected);
        // 0, 1/30, 1/20, 2/30, 1/10: the step is uneven, and dt says so
        let dts: Vec<f64> = src_ticks[1..5].iter().map(|t| t.dt).collect();
        for (dt, want) in dts.iter().zip([1.0 / 30.0, 1.0 / 60.0, 1.0 / 60.0, 1.0 / 30.0]) {
            assert!(approx(*dt, want), "{dts:?}");
        }
        let mut sum = 0.0;
        for t in &src_ticks {
            sum += t.dt;
            assert!(approx(sum, t.t));
        }
    }
}

mod test_push {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn test_a_pushed_frame_is_read_at_the_next_tick() {
        let (src, out) = (Probe::pusher("src", 0.01), Probe::sink("out", 20.0));
        let log = out.log.clone();
        let mut rt = runtime(plan(&["src", "out"], &[("src", "out")]), vec![src.boxed(), out.boxed()]);
        run_for(&mut rt, 0.3).await;
        let seen: Vec<f32> = log.lock().unwrap().seen.iter().flatten().copied().collect();
        assert!(seen.len() >= 4, "{seen:?}");
        assert!(seen.windows(2).all(|w| w[0] <= w[1]) && seen[seen.len() - 1] > seen[0]);
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_push_never_causes_a_tick_or_wakes_the_scheduler() {
        let (src, out) = (Probe::pusher("src", 0.002), Probe::sink("out", 10.0));
        let (pushes, log) = (Arc::clone(&src.pushes), out.log.clone());
        let mut rt = runtime(plan(&["src", "out"], &[("src", "out")]), vec![src.boxed(), out.boxed()]);
        run_for(&mut rt, 0.45).await;
        assert!(pushes.load(Ordering::SeqCst) > 50);
        assert_eq!(log.lock().unwrap().ticks.len(), 5); // 0, 0.1, 0.2, 0.3, 0.4
    }
}

mod test_overload {
    use super::*;

    #[tokio::test]
    async fn test_a_sink_that_cannot_keep_up_drops_ticks_and_the_loop_stays_live() {
        let clock = SimClock::new();
        let mut sink = Probe::sink("out", 100.0);
        sink.work = Some((clock.clone(), 0.03)); // 30 ms of work every 10 ms
        let log = sink.log.clone();
        let mut rt = sim_runtime(plan(&["out"], &[]), vec![sink.boxed()], &clock, None);
        let others = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&others);
        let other = tokio::spawn(async move {
            loop {
                counter.fetch_add(1, Ordering::SeqCst);
                tokio::task::yield_now().await;
            }
        });
        run_for(&mut rt, 0.5).await;
        other.abort();
        assert!(others.load(Ordering::SeqCst) >= 5);
        assert!(rt.timing().dropped_ticks["out"] >= 10);
        // It runs as often as it can, in step with the clock: no backlog builds up
        let ticks = log.lock().unwrap().ticks.clone();
        assert!((10..=20).contains(&ticks.len()), "{}", ticks.len());
        assert!((ticks[ticks.len() - 1].t - clock.now_secs()).abs() < 0.2);
        // dt carries the real gap, so time-based nodes stay right
        let mut sum = 0.0;
        for t in &ticks {
            sum += t.dt;
            assert!(approx(sum, t.t));
        }
    }
}

trait NowSecs {
    fn now_secs(&self) -> f64;
}
impl NowSecs for SimClock {
    fn now_secs(&self) -> f64 {
        rasl_runtime::Clock::now(self)
    }
}

mod test_failures {
    use super::*;

    fn bad_out(max: Option<u32>, own: Option<u32>) -> (rasl_runtime::Runtime, SharedLog, SharedLog) {
        let mut bad = Probe::new("bad").broken();
        bad.max_errors = own;
        let out = Probe::sink("out", 100.0);
        let (bl, ol) = (bad.log.clone(), out.log.clone());
        let rt = Runtime_new(plan(&["bad", "out"], &[("bad", "out")]), vec![bad.boxed(), out.boxed()], max);
        (rt, bl, ol)
    }

    #[allow(non_snake_case)]
    fn Runtime_new(p: RunPlan, nodes: Vec<(String, Box<dyn rasl_graph::Node>)>, max: Option<u32>) -> rasl_runtime::Runtime {
        rasl_runtime::Runtime::new(p, nodes, rasl_runtime::RuntimeOptions { max_consecutive_errors: max, clock: None }).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_failure_is_recorded_against_the_node_that_raised() {
        let bad = Probe::new("bad").broken();
        let (out, other) = (Probe::sink("out", 50.0), Probe::sink("other", 50.0));
        let out_log = out.log.clone();
        let mut rt = runtime(
            plan(&["src", "bad", "out", "other"], &[("src", "bad"), ("bad", "out")]),
            vec![Probe::new("src").boxed(), bad.boxed(), out.boxed(), other.boxed()],
        );
        run_for(&mut rt, 0.15).await;
        let monitor = rt.monitor();
        let bad = monitor.get_stats("bad").unwrap();
        assert!(bad.failure_count >= 3 && bad.success_count == 0);
        assert_eq!(bad.last_error.as_deref(), Some("boom"));
        // Upstream of the failure ran; the sink it feeds was not reached
        let src = monitor.get_stats("src").unwrap();
        assert!(src.failure_count == 0 && src.success_count >= 3);
        assert!(monitor.get_stats("out").is_none() && out_log.lock().unwrap().ticks.is_empty());
        // A sink that does not depend on it is untouched
        let other = monitor.get_stats("other").unwrap();
        assert!(other.success_count >= 3 && other.failure_count == 0);
    }

    #[tokio::test(start_paused = true)]
    async fn test_by_default_a_failing_node_is_never_disabled() {
        let (mut rt, bl, ol) = bad_out(None, None);
        run_for(&mut rt, 0.2).await;
        assert!(bl.lock().unwrap().ticks.len() >= 10 && ol.lock().unwrap().ticks.is_empty());
        assert!(rt.executor.disabled.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_node_that_keeps_failing_is_disabled_and_the_rest_goes_on() {
        let (mut rt, bl, ol) = bad_out(Some(3), None);
        run_for(&mut rt, 0.2).await;
        assert_eq!(bl.lock().unwrap().ticks.len(), 3); // pulled three times, then left alone
        assert_eq!(rt.executor.disabled.iter().collect::<Vec<_>>(), vec!["bad"]);
        let out = ol.lock().unwrap();
        assert!(out.ticks.len() >= 10); // the sink runs again once the node is out of the way
        assert!(out.seen.iter().all(Option::is_none)); // it never wrote a frame
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_nodes_own_limit_overrides_the_runtimes() {
        let (mut rt, bl, _) = bad_out(Some(5), Some(2));
        run_for(&mut rt, 0.2).await;
        assert_eq!(bl.lock().unwrap().ticks.len(), 2);
        assert_eq!(rt.executor.disabled.iter().collect::<Vec<_>>(), vec!["bad"]);
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_nodes_own_limit_of_zero_never_disables_it() {
        let (mut rt, bl, _) = bad_out(Some(3), Some(0));
        run_for(&mut rt, 0.2).await;
        assert!(bl.lock().unwrap().ticks.len() >= 10 && rt.executor.disabled.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_success_resets_the_count() {
        let bad = Probe::new("bad").broken();
        let broken = Arc::clone(&bad.broken);
        let bl = bad.log.clone();
        // Heal after the second failure, inside the node's own pull
        *bad.during.lock().unwrap() = Some(Box::new(move || {
            if bl.lock().map(|l| l.ticks.len() >= 2).unwrap_or(false) {
                broken.store(false, Ordering::SeqCst);
            }
        }));
        let out = Probe::sink("out", 100.0);
        let ol = out.log.clone();
        let mut rt = Runtime_new(plan(&["bad", "out"], &[("bad", "out")]), vec![bad.boxed(), out.boxed()], Some(3));
        run_for(&mut rt, 0.2).await;
        assert!(rt.executor.disabled.is_empty());
        assert_eq!(rt.monitor().get_stats("bad").unwrap().consecutive_failures, 0);
        assert!(ol.lock().unwrap().ticks.len() >= 5);
    }
}

mod test_nodes_own_their_ports {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn test_three_sources_of_one_class_keep_their_own_values() {
        // Python builds three Waveform nodes from a config; here three probes of one type
        // write different values, and each sink reads its own
        let (a, b, c) = (Probe::new("low"), Probe::new("high"), Probe::new("ramp"));
        let mut b = b;
        b.writes = Writes::TickNumber;
        let sinks: Vec<_> = ["s1", "s2", "s3"].iter().map(|s| Probe::sink(s, 50.0)).collect();
        let logs: Vec<SharedLog> = sinks.iter().map(|s| s.log.clone()).collect();
        let mut nodes = vec![a.boxed(), b.boxed(), c.writes(Writes::Nothing).boxed()];
        nodes.extend(sinks.into_iter().map(Probe::boxed));
        let mut rt = runtime(
            plan(&["low", "high", "ramp", "s1", "s2", "s3"], &[("low", "s1"), ("high", "s2"), ("ramp", "s3")]),
            nodes,
        );
        run_for(&mut rt, 0.2).await;
        let s1 = logs[0].lock().unwrap();
        let s2 = logs[1].lock().unwrap();
        let s3 = logs[2].lock().unwrap();
        assert_eq!(s1.read.last().unwrap(), &Some(vec![s1.ticks.len() as f32]));
        assert_eq!(s2.read.last().unwrap(), &Some(vec![(s2.ticks.len() - 1) as f32; 2]));
        assert!(s3.read.iter().all(Option::is_none));
    }

    #[tokio::test(start_paused = true)]
    async fn test_an_unconnected_input_does_not_read_a_sibling_nodes_frame() {
        let (a, b) = (Probe::new("a"), Probe::new("b"));
        let (al, bl) = (a.log.clone(), b.log.clone());
        let mut rt = runtime(
            plan(&["src", "a", "b", "out_a", "out_b"], &[("src", "a"), ("a", "out_a"), ("b", "out_b")]),
            vec![
                Probe::pusher("src", 0.005).boxed(),
                a.boxed(),
                b.boxed(),
                Probe::sink("out_a", 50.0).boxed(),
                Probe::sink("out_b", 50.0).boxed(),
            ],
        );
        run_for(&mut rt, 0.15).await;
        assert!(al.lock().unwrap().seen.iter().any(Option::is_some));
        assert!(bl.lock().unwrap().seen.iter().all(Option::is_none));
        assert!(rt.plan().wiring("a").has_input("in") && !rt.plan().wiring("b").has_input("in"));
    }
}

mod test_monitor_on_updates {
    use rasl_runtime::NodeMonitor;

    #[test]
    fn test_forget_drops_and_end_streak_keeps_the_counts() {
        let mut monitor = NodeMonitor::new();
        for id in ["a", "b"] {
            monitor.record_success(id, 1.0);
            monitor.record_failure(id, "x", 1.0);
            monitor.record_failure(id, "x", 1.0);
        }
        monitor.forget(["a"]);
        monitor.end_streak(["b"]);
        assert!(monitor.get_stats("a").is_none());
        let b = monitor.get_stats("b").unwrap();
        assert!(b.consecutive_failures == 0 && b.failure_count == 2);
    }
}
