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
        let (rt, _updater) = runtime(
            plan(&["src", "out"], &[("src", "out")]),
            vec![Probe::new("src").boxed(), Probe::sink("out", 25.0).boxed()],
        );
        assert_eq!(rt.rate_drivers(), &vec![("out".to_string(), 25.0)]);
    }

    #[test]
    fn test_a_rate_must_be_positive_and_finite() {
        for hz in [0.0, -1.0, f64::INFINITY, f64::NAN] {
            let nodes: std::collections::HashMap<Arc<str>, Box<dyn rasl_graph::Node>> =
                [("out".into(), Probe::sink("out", hz).boxed().1)]
                    .into_iter()
                    .collect();
            let error = find_rate_drivers(&plan(&["out"], &[]), &nodes).unwrap_err();
            assert!(error.0.contains("pull rate"), "{}", error.0);
        }
    }

    #[test]
    fn test_nodes_not_upstream_of_a_rate_driver_are_undriven() {
        let (rt, _updater) = runtime(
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
        let (mut rt, _updater) = runtime(
            plan(&["src", "out"], &[("src", "out")]),
            vec![src.boxed(), out.boxed()],
        );
        run_for(&mut rt, 0.15).await;
        assert!(
            src_log.lock().unwrap().ticks.is_empty() && out_log.lock().unwrap().ticks.is_empty()
        );
        assert_eq!(src_log.lock().unwrap().starts, 1);
        assert_eq!(rt.scheduler().tick_count, 0);
    }
}

mod test_ticks {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn test_t_and_dt_are_the_due_times_not_the_wake_up_times() {
        let sink = Probe::sink("out", 50.0);
        let log = sink.log.clone();
        let (mut rt, _updater) = runtime(plan(&["out"], &[]), vec![sink.boxed()]);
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
        let (mut rt, _updater) =
            runtime(plan(&["out"], &[]), vec![Probe::sink("out", 50.0).boxed()]);
        assert!(rt.scheduler().run_started_at == 0.0 && rt.scheduler().last_tick_at.is_none());
        let before = rt.clock().now();
        run_for(&mut rt, 0.2).await;
        let now = rt.clock().now();
        let s = &rt.scheduler();
        assert!(before <= s.run_started_at && s.run_started_at <= now);
        let last = s.last_tick_at.unwrap();
        assert!(s.run_started_at <= last && last <= now);
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_rate_below_one_hz_is_not_pulled_every_second() {
        let (slow, fast) = (Probe::sink("slow", 2.5), Probe::sink("fast", 20.0));
        let log = slow.log.clone();
        let (mut rt, _updater) = runtime(
            plan(&["slow", "fast"], &[]),
            vec![slow.boxed(), fast.boxed()],
        );
        run_for(&mut rt, 0.9).await;
        let ts: Vec<f64> = log
            .lock()
            .unwrap()
            .ticks
            .iter()
            .map(|t| (t.t * 1e6).round() / 1e6)
            .collect();
        assert_eq!(ts, vec![0.0, 0.4, 0.8]);
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_shared_upstream_node_runs_once_per_tick_with_its_own_dt() {
        let (src, a, b) = (
            Probe::new("src"),
            Probe::sink("a", 30.0),
            Probe::sink("b", 20.0),
        );
        let (sl, al, bl) = (src.log.clone(), a.log.clone(), b.log.clone());
        let (mut rt, _updater) = runtime(
            plan(&["src", "a", "b"], &[("src", "a"), ("src", "b")]),
            vec![src.boxed(), a.boxed(), b.boxed()],
        );
        run_for(&mut rt, 0.3).await;
        let round = |t: f64| (t * 1e6).round() as i64;
        let mut expected: Vec<i64> = al
            .lock()
            .unwrap()
            .ticks
            .iter()
            .chain(&bl.lock().unwrap().ticks)
            .map(|t| round(t.t))
            .collect();
        expected.sort();
        expected.dedup();
        let src_ticks = sl.lock().unwrap().ticks.clone();
        assert_eq!(
            src_ticks.iter().map(|t| round(t.t)).collect::<Vec<_>>(),
            expected
        );
        // 0, 1/30, 1/20, 2/30, 1/10: the step is uneven, and dt says so
        let dts: Vec<f64> = src_ticks[1..5].iter().map(|t| t.dt).collect();
        for (dt, want) in dts
            .iter()
            .zip([1.0 / 30.0, 1.0 / 60.0, 1.0 / 60.0, 1.0 / 30.0])
        {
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
        let (mut rt, _updater) = runtime(
            plan(&["src", "out"], &[("src", "out")]),
            vec![src.boxed(), out.boxed()],
        );
        run_for(&mut rt, 0.3).await;
        let seen: Vec<f32> = log.lock().unwrap().seen.iter().flatten().copied().collect();
        assert!(seen.len() >= 4, "{seen:?}");
        assert!(seen.windows(2).all(|w| w[0] <= w[1]) && seen[seen.len() - 1] > seen[0]);
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_push_never_causes_a_tick_or_wakes_the_scheduler() {
        let (src, out) = (Probe::pusher("src", 0.002), Probe::sink("out", 10.0));
        let (pushes, log) = (Arc::clone(&src.pushes), out.log.clone());
        let (mut rt, _updater) = runtime(
            plan(&["src", "out"], &[("src", "out")]),
            vec![src.boxed(), out.boxed()],
        );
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
        let (mut rt, _updater) = sim_runtime(plan(&["out"], &[]), vec![sink.boxed()], &clock, None);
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

    fn bad_out(
        max: Option<u32>,
        own: Option<u32>,
    ) -> (rasl_runtime::Runtime, SharedLog, SharedLog) {
        let mut bad = Probe::new("bad").broken();
        bad.max_errors = own;
        let out = Probe::sink("out", 100.0);
        let (bl, ol) = (bad.log.clone(), out.log.clone());
        let rt = Runtime_new(
            plan(&["bad", "out"], &[("bad", "out")]),
            vec![bad.boxed(), out.boxed()],
            max,
        );
        (rt, bl, ol)
    }

    #[allow(non_snake_case)]
    fn Runtime_new(
        p: RunPlan,
        nodes: Vec<(String, Box<dyn rasl_graph::Node>)>,
        max: Option<u32>,
    ) -> rasl_runtime::Runtime {
        rasl_runtime::Runtime::new(
            p,
            nodes,
            rasl_runtime::RuntimeOptions {
                max_consecutive_errors: max,
                clock: None,
                show: rasl_runtime::ShowMode::Inline,
                transition: 0.0,
            },
        )
        .unwrap()
        .0
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_failure_is_recorded_against_the_node_that_raised() {
        let bad = Probe::new("bad").broken();
        let (out, other) = (Probe::sink("out", 50.0), Probe::sink("other", 50.0));
        let out_log = out.log.clone();
        let (mut rt, _updater) = runtime(
            plan(
                &["src", "bad", "out", "other"],
                &[("src", "bad"), ("bad", "out")],
            ),
            vec![
                Probe::new("src").boxed(),
                bad.boxed(),
                out.boxed(),
                other.boxed(),
            ],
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
        assert!(rt.executor().disabled.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_node_that_keeps_failing_is_disabled_and_the_rest_goes_on() {
        let (mut rt, bl, ol) = bad_out(Some(3), None);
        run_for(&mut rt, 0.2).await;
        assert_eq!(bl.lock().unwrap().ticks.len(), 3); // pulled three times, then left alone
        assert_eq!(
            rt.executor().disabled.iter().collect::<Vec<_>>(),
            vec!["bad"]
        );
        let out = ol.lock().unwrap();
        assert!(out.ticks.len() >= 10); // the sink runs again once the node is out of the way
        assert!(out.seen.iter().all(Option::is_none)); // it never wrote a frame
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_nodes_own_limit_overrides_the_runtimes() {
        let (mut rt, bl, _) = bad_out(Some(5), Some(2));
        run_for(&mut rt, 0.2).await;
        assert_eq!(bl.lock().unwrap().ticks.len(), 2);
        assert_eq!(
            rt.executor().disabled.iter().collect::<Vec<_>>(),
            vec!["bad"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_nodes_own_limit_of_zero_never_disables_it() {
        let (mut rt, bl, _) = bad_out(Some(3), Some(0));
        run_for(&mut rt, 0.2).await;
        assert!(bl.lock().unwrap().ticks.len() >= 10 && rt.executor().disabled.is_empty());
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
        let mut rt = Runtime_new(
            plan(&["bad", "out"], &[("bad", "out")]),
            vec![bad.boxed(), out.boxed()],
            Some(3),
        );
        run_for(&mut rt, 0.2).await;
        assert!(rt.executor().disabled.is_empty());
        assert_eq!(
            rt.monitor().get_stats("bad").unwrap().consecutive_failures,
            0
        );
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
        let sinks: Vec<_> = ["s1", "s2", "s3"]
            .iter()
            .map(|s| Probe::sink(s, 50.0))
            .collect();
        let logs: Vec<SharedLog> = sinks.iter().map(|s| s.log.clone()).collect();
        let mut nodes = vec![a.boxed(), b.boxed(), c.writes(Writes::Nothing).boxed()];
        nodes.extend(sinks.into_iter().map(Probe::boxed));
        let (mut rt, _updater) = runtime(
            plan(
                &["low", "high", "ramp", "s1", "s2", "s3"],
                &[("low", "s1"), ("high", "s2"), ("ramp", "s3")],
            ),
            nodes,
        );
        run_for(&mut rt, 0.2).await;
        let s1 = logs[0].lock().unwrap();
        let s2 = logs[1].lock().unwrap();
        let s3 = logs[2].lock().unwrap();
        assert_eq!(s1.read.last().unwrap(), &Some(vec![s1.ticks.len() as f32]));
        assert_eq!(
            s2.read.last().unwrap(),
            &Some(vec![(s2.ticks.len() - 1) as f32; 2])
        );
        assert!(s3.read.iter().all(Option::is_none));
    }

    #[tokio::test(start_paused = true)]
    async fn test_an_unconnected_input_does_not_read_a_sibling_nodes_frame() {
        let (a, b) = (Probe::new("a"), Probe::new("b"));
        let (al, bl) = (a.log.clone(), b.log.clone());
        let (mut rt, _updater) = runtime(
            plan(
                &["src", "a", "b", "out_a", "out_b"],
                &[("src", "a"), ("a", "out_a"), ("b", "out_b")],
            ),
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
            monitor.record_failure(id, &"x", 1.0);
            monitor.record_failure(id, &"x", 1.0);
        }
        monitor.forget(["a"]);
        monitor.end_streak(["b"]);
        assert!(monitor.get_stats("a").is_none());
        let b = monitor.get_stats("b").unwrap();
        assert!(b.consecutive_failures == 0 && b.failure_count == 2);
    }
}

mod nodes {
    //! Small single-purpose nodes for the tests below.
    use std::any::Any;
    use std::sync::{Arc, Mutex};

    use crate::common::test_base;
    use rasl_graph::{
        InputPortSpec, Node, NodeError, OutputPortSpec, PortIo, PortSpecs, TickContext, Wiring,
    };
    use rasl_signal::{Frame, Payload, RollingCounter, COUNTER, MATRIX};

    /// Writes a counter of its pull count to `out`.
    pub struct Counter {
        pub written: Arc<Mutex<Vec<RollingCounter>>>,
        inputs: PortSpecs<InputPortSpec>,
        outputs: PortSpecs<OutputPortSpec>,
        base: rasl_graph::NodeBase,
    }

    impl Counter {
        pub fn new() -> Self {
            Self {
                written: Arc::default(),
                inputs: PortSpecs::empty(),
                outputs: PortSpecs::new([("out", OutputPortSpec::new(&COUNTER))]),
                base: test_base("count"),
            }
        }
    }

    #[async_trait::async_trait]
    impl Node for Counter {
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
        fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
            let mut written = self.written.lock().unwrap();
            let counter = RollingCounter::start().advanced(written.len() as i64);
            written.push(counter);
            io.write("out", Frame::new("count", 0.0, counter))
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    /// A 50 Hz sink that records the payloads its `in` reads.
    pub struct PayloadReader {
        pub read: Arc<Mutex<Vec<Option<Payload>>>>,
        inputs: PortSpecs<InputPortSpec>,
        outputs: PortSpecs<OutputPortSpec>,
        base: rasl_graph::NodeBase,
    }

    impl PayloadReader {
        pub fn new(accepts: &'static rasl_signal::PayloadType) -> Self {
            Self {
                read: Arc::default(),
                inputs: PortSpecs::new([("in", InputPortSpec::new(accepts))]),
                outputs: PortSpecs::empty(),
                base: test_base("reader"),
            }
        }
    }

    #[async_trait::async_trait]
    impl Node for PayloadReader {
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
        fn pull_rate(&self, _wiring: &Wiring) -> Option<f64> {
            Some(50.0)
        }
        fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
            let payload = io.read("in")?.map(|f| f.payload().clone());
            self.read.lock().unwrap().push(payload);
            Ok(())
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    /// Writes one row of `value` to `out`, retyped as the type the plan gives `out`.
    pub struct Typed {
        pub carried: Arc<Mutex<Vec<&'static str>>>,
        inputs: PortSpecs<InputPortSpec>,
        outputs: PortSpecs<OutputPortSpec>,
        base: rasl_graph::NodeBase,
    }

    impl Typed {
        pub fn new(id: &str) -> Self {
            Self {
                carried: Arc::default(),
                inputs: PortSpecs::empty(),
                outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX))]),
                base: test_base(id),
            }
        }
    }

    #[async_trait::async_trait]
    impl Node for Typed {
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
        fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
            let ty = io.carries("out").unwrap_or(&MATRIX);
            self.carried.lock().unwrap().push(ty.class_name);
            let frame = super::common::matrix_frame(0.5, 1);
            let payload = frame.payload().as_matrix().unwrap().retyped(ty)?;
            io.write("out", frame.with_payload(payload))
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }
}

mod test_non_matrix_payloads {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn test_a_counter_reaches_its_reader_through_a_passthrough_untouched() {
        let counter = nodes::Counter::new();
        let reader = nodes::PayloadReader::new(&rasl_signal::COUNTER);
        let (written, read) = (Arc::clone(&counter.written), Arc::clone(&reader.read));
        let (mut rt, _updater) = runtime(
            plan(&["count", "reader"], &[("count", "reader")]),
            vec![
                ("count".into(), Box::new(counter)),
                ("reader".into(), Box::new(reader)),
            ],
        );
        run_for(&mut rt, 0.15).await;
        let (read, written) = (read.lock().unwrap(), written.lock().unwrap());
        assert!(!read.is_empty() && read.len() == written.len());
        for (got, sent) in read.iter().zip(written.iter()) {
            assert_eq!(got.as_ref().and_then(|p| p.as_counter()), Some(sent));
        }
    }
}

mod test_end_of_tick {
    use super::*;
    use rasl_graph::{EndOfTick, NodeContext, NodeError, ResourceKey, TickContext};
    use std::sync::Mutex;

    struct Recorder(Arc<Mutex<Vec<String>>>);
    impl EndOfTick for Recorder {
        fn end_tick(&self, tick: &TickContext) -> Result<(), rasl_graph::ResourceError> {
            self.0
                .lock()
                .unwrap()
                .push(format!("end {}", (tick.t * 1e6).round() / 1e6));
            Ok(())
        }
    }

    /// A sink that holds the shared recorder and logs its pulls.
    struct Holder {
        probe: Probe,
        log: Arc<Mutex<Vec<String>>>,
        lease: Option<rasl_graph::Lease>,
    }

    #[async_trait::async_trait]
    impl rasl_graph::Node for Holder {
        fn inputs(&self) -> &rasl_graph::PortSpecs<rasl_graph::InputPortSpec> {
            self.probe.inputs()
        }
        fn outputs(&self) -> &rasl_graph::PortSpecs<rasl_graph::OutputPortSpec> {
            self.probe.outputs()
        }
        fn base(&self) -> &rasl_graph::NodeBase {
            self.probe.base()
        }
        fn base_mut(&mut self) -> &mut rasl_graph::NodeBase {
            self.probe.base_mut()
        }
        fn pull_rate(&self, w: &rasl_graph::Wiring) -> Option<f64> {
            self.probe.pull_rate(w)
        }
        async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
            let key = ResourceKey {
                kind: "test.recorder".into(),
                params: vec![],
            };
            let log = Arc::clone(&self.log);
            let lease = ctx
                .acquire(
                    key.clone(),
                    Box::new(move || {
                        Box::pin(async move {
                            Ok(Arc::new(()) as rasl_graph::node::context::SharedResource)
                        })
                    }),
                    Box::new(|_| Box::pin(async {})),
                )
                .await
                .map_err(|e| NodeError::new(e.0))?;
            lease.on_end_tick(Arc::new(Recorder(log)));
            self.lease = Some(lease);
            Ok(())
        }
        async fn stop(&mut self, _ctx: &NodeContext) -> Result<(), NodeError> {
            if let Some(lease) = self.lease.take() {
                lease.release().await;
            }
            Ok(())
        }
        fn pull(
            &mut self,
            tick: &TickContext,
            _io: &mut dyn rasl_graph::PortIo,
        ) -> Result<(), NodeError> {
            self.log.lock().unwrap().push(format!(
                "pull {} {}",
                self.probe.id,
                (tick.t * 1e6).round() / 1e6
            ));
            Ok(())
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    #[tokio::test(start_paused = true)]
    async fn test_end_tick_runs_after_every_due_pull_of_each_tick() {
        let log: Arc<Mutex<Vec<String>>> = Arc::default();
        let holder = |id: &str| -> (String, Box<dyn rasl_graph::Node>) {
            (
                id.into(),
                Box::new(Holder {
                    probe: Probe::sink(id, 20.0),
                    log: Arc::clone(&log),
                    lease: None,
                }),
            )
        };
        let (mut rt, _updater) = runtime(plan(&["a", "b"], &[]), vec![holder("a"), holder("b")]);
        run_for(&mut rt, 0.12).await;
        let log = log.lock().unwrap();
        assert_eq!(
            log[..6].to_vec(),
            vec![
                "pull a 0",
                "pull b 0",
                "end 0",
                "pull a 0.05",
                "pull b 0.05",
                "end 0.05"
            ]
        );
    }
}

mod test_pushed_outputs {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn test_a_reader_of_a_pushed_output_does_not_pull_its_writer() {
        // Pushes on 'live' outside pull; a rate driver of its own at 5 Hz
        let mut writer = Probe::sink("w", 5.0).with_outputs(PortSpecs::new([
            (
                "out",
                OutputPortSpec::new(&MATRIX).count(CountSpec::Fixed(1)),
            ),
            (
                "live",
                OutputPortSpec::new(&MATRIX)
                    .count(CountSpec::Fixed(1))
                    .pushed(),
            ),
        ]));
        writer.writes = Writes::Nothing;
        let reader = Probe::sink("r", 50.0);
        let (wl, rl) = (writer.log.clone(), reader.log.clone());
        let p = RunPlan::new(["src", "w", "r"])
            .connect(Edge::new("src", "out", "w", "in"))
            .connect(Edge::new("w", "live", "r", "in"));
        let (mut rt, _updater) = runtime(
            p,
            vec![Probe::new("src").boxed(), writer.boxed(), reader.boxed()],
        );
        assert!(rt.undriven().is_empty()); // w delivers by push; src feeds w, a driver
        run_for(&mut rt, 0.5).await;
        // w runs at its own 5 Hz (0, 0.2, 0.4), not at the reader's 50 Hz
        let ts: Vec<f64> = wl
            .lock()
            .unwrap()
            .ticks
            .iter()
            .map(|t| (t.t * 1e6).round() / 1e6)
            .collect();
        assert_eq!(ts, vec![0.0, 0.2, 0.4]);
        assert!(rl.lock().unwrap().ticks.len() >= 20);
    }
}

mod test_routed_inputs {
    use super::*;

    /// Python's version routes colour payloads; rasl-color is another stream's, so this
    /// one assembles matrices. The routing itself is rasl-graph's (`InputPortProgram`).
    #[tokio::test(start_paused = true)]
    async fn test_sliced_color_edges_from_three_nodes_of_one_class_assemble_in_order() {
        let strip = Probe::sink("strip", 50.0);
        let log = strip.log.clone();
        let mut p = RunPlan::new(["f0", "f1", "f2", "strip"]);
        for i in 0..3 {
            let mut edge = Edge::new(format!("f{i}"), "out", "strip", "in");
            edge.target_slice = Some(Slice {
                start: 2 * i,
                end: Some(2 * i + 2),
            });
            p = p.connect(edge);
        }
        let mut nodes = vec![];
        for i in 0..3 {
            let mut fill = Probe::new(&format!("f{i}")).writes(Writes::TickNumber);
            fill.id = format!("f{i}");
            nodes.push(fill.boxed());
        }
        nodes.push(strip.boxed());
        let (mut rt, _updater) = runtime(p, nodes);
        run_for(&mut rt, 0.1).await;
        let log = log.lock().unwrap();
        assert!(!log.read.is_empty() && log.read.iter().all(Option::is_some));
        assert_eq!(log.read.last().unwrap().as_ref().unwrap().len(), 6);
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_sliced_back_edge_reads_the_previous_ticks_frame() {
        let (a, b, out) = (Probe::new("a"), Probe::new("b"), Probe::sink("out", 50.0));
        let al = a.log.clone();
        let mut back = Edge::new("b", "out", "a", "in");
        back.source_slice = Some(Slice {
            start: 0,
            end: Some(1),
        });
        back.target_slice = Some(Slice {
            start: 0,
            end: Some(1),
        });
        let p = RunPlan::new(["a", "b", "out"])
            .connect(Edge::new("a", "out", "b", "in"))
            .connect(Edge::new("b", "out", "out", "in"))
            .connect_back(back);
        let (mut rt, _updater) = runtime(p, vec![a.boxed(), b.boxed(), out.boxed()]);
        run_for(&mut rt, 0.12).await;
        // b writes 1, 2, 3... at ticks 0, 1, 2...; a reads b's write from the tick before
        let seen = al.lock().unwrap().seen.clone();
        assert!(seen.len() >= 4);
        assert_eq!(seen[0], None);
        let want: Vec<Option<f32>> = (1..seen.len()).map(|n| Some(n as f32)).collect();
        assert_eq!(seen[1..].to_vec(), want);
    }
}

mod test_port_publishing {
    use super::*;

    fn push_reader() -> (RunPlan, Probe, Probe) {
        let src = Probe::push_source("src").with_outputs(PortSpecs::new([(
            "out",
            OutputPortSpec::new(&MATRIX).count(CountSpec::Fixed(2)),
        )]));
        let reader = Probe::sink("reader", 50.0).writes(Writes::Nothing);
        (plan(&["src", "reader"], &[("src", "reader")]), src, reader)
    }

    fn push(src: &Probe, value: f32) {
        src.pusher
            .lock()
            .unwrap()
            .as_ref()
            .expect("started")
            .push(matrix_frame(value, 2));
    }

    fn latest(rt: &rasl_runtime::Runtime, node: &str, port: &str) -> Option<Vec<f32>> {
        values(rt.executor().latest.get(&(node.into(), port.into())))
    }

    #[test]
    fn test_a_node_without_its_own_pull_has_every_output_pushed() {
        let (p, src, reader) = push_reader();
        let (rt, _updater) = runtime(p, vec![src.boxed(), reader.boxed()]);
        // Its reader does not pull it: it delivers by push, and is not undriven
        assert!(rt.undriven().is_empty());
        assert!(!rt.node("src").unwrap().has_pull());
    }

    #[tokio::test]
    async fn test_a_push_is_published_when_the_tick_starts_before_anything_is_pulled() {
        let (p, src, reader) = push_reader();
        let pusher = Arc::clone(&src.pusher);
        let (mut rt, _updater) = runtime(p, vec![src.boxed(), reader.boxed()]);
        rt.start_nodes().await.unwrap();
        let push = |v: f32| {
            pusher
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .push(matrix_frame(v, 2))
        };
        push(1.0);
        rt.begin_tick();
        assert_eq!(latest(&rt, "src", "out"), Some(vec![1.0, 1.0]));
        push(2.0); // mid-tick: not visible until the next tick starts
        assert_eq!(latest(&rt, "src", "out"), Some(vec![1.0, 1.0]));
        rt.stop_nodes().await;
    }

    #[tokio::test]
    async fn test_pushes_during_a_pull_do_not_change_the_frame_it_read() {
        let (p, src, reader) = push_reader();
        let (pusher, log, during) = (
            Arc::clone(&src.pusher),
            reader.log.clone(),
            Arc::clone(&reader.during),
        );
        let (mut rt, _updater) = runtime(p, vec![src.boxed(), reader.boxed()]);
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        let src_pusher = pusher.lock().unwrap().clone().unwrap();
        src_pusher.push(matrix_frame(1.0, 2));
        ticker.tick(0.00).await.unwrap();
        let mid = src_pusher.clone();
        *during.lock().unwrap() = Some(Box::new(move || {
            mid.push(matrix_frame(2.0, 2));
            mid.push(matrix_frame(3.0, 2));
        }));
        ticker.tick(0.02).await.unwrap();
        *during.lock().unwrap() = None;
        ticker.tick(0.04).await.unwrap();
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
        assert_eq!(
            log.lock().unwrap().read,
            vec![
                Some(vec![1.0, 1.0]),
                Some(vec![1.0, 1.0]),
                Some(vec![3.0, 3.0])
            ]
        );
    }

    #[tokio::test]
    async fn test_a_push_becomes_visible_at_the_next_tick_not_mid_tick() {
        let (_, src, _) = push_reader();
        let early = Probe::sink("early", 50.0).writes(Writes::Nothing);
        let late = Probe::sink("late", 50.0).writes(Writes::Nothing);
        let (el, ll, during) = (
            early.log.clone(),
            late.log.clone(),
            Arc::clone(&early.during),
        );
        let pusher = Arc::clone(&src.pusher);
        let (mut rt, _updater) = runtime(
            plan(
                &["src", "early", "late"],
                &[("src", "early"), ("src", "late")],
            ),
            vec![src.boxed(), early.boxed(), late.boxed()],
        );
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        let src_pusher = pusher.lock().unwrap().clone().unwrap();
        src_pusher.push(matrix_frame(1.0, 2));
        ticker.tick(0.00).await.unwrap();
        let mid = src_pusher.clone();
        *during.lock().unwrap() = Some(Box::new(move || mid.push(matrix_frame(5.0, 2))));
        ticker.tick(0.02).await.unwrap();
        *during.lock().unwrap() = None;
        ticker.tick(0.04).await.unwrap();
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
        // Every reader in a tick sees the same pushed frame
        let want = vec![
            Some(vec![1.0, 1.0]),
            Some(vec![1.0, 1.0]),
            Some(vec![5.0, 5.0]),
        ];
        assert_eq!(el.lock().unwrap().read, want);
        assert_eq!(ll.lock().unwrap().read, want);
    }

    #[tokio::test]
    async fn test_an_unconnected_node_with_pull_publishes_in_its_own_tick() {
        let counter = Probe::new("count").writes(Writes::PullCount);
        let reader = Probe::sink("reader", 50.0).writes(Writes::Nothing);
        let log = reader.log.clone();
        let (mut rt, _updater) = runtime(
            plan(&["count", "reader"], &[("count", "reader")]),
            vec![counter.boxed(), reader.boxed()],
        );
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        for n in 0..3 {
            ticker.tick(f64::from(n) * 0.02).await.unwrap();
        }
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
        assert_eq!(
            log.lock().unwrap().read,
            vec![Some(vec![1.0]), Some(vec![2.0]), Some(vec![3.0])]
        );
    }

    #[tokio::test]
    async fn test_what_a_failed_pull_wrote_is_never_published() {
        // Writes 1, then writes 2 and fails, then writes nothing
        let flaky = Probe::new("flaky").writes(Writes::PullCount);
        let (broken, fl, during) = (
            Arc::clone(&flaky.broken),
            flaky.log.clone(),
            Arc::clone(&flaky.during),
        );
        *during.lock().unwrap() = Some(Box::new(move || {
            let n = fl.lock().map(|l| l.ticks.len()).unwrap_or(0);
            broken.store(n == 2, Ordering::SeqCst);
        }));
        // Python's Flaky writes before raising; Probe fails before writing, which publishes
        // the same nothing. A pull that writes and then fails is covered below.
        let reader = Probe::sink("reader", 50.0).writes(Writes::Nothing);
        let log = reader.log.clone();
        let (mut rt, _updater) = runtime(
            plan(&["flaky", "reader"], &[("flaky", "reader")]),
            vec![flaky.boxed(), reader.boxed()],
        );
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        for n in 0..3 {
            ticker.tick(f64::from(n) * 0.02).await.unwrap();
        }
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
        // Tick 1's pull failed, so the reader was not pulled; tick 2 reads tick 2's frame
        assert_eq!(
            log.lock().unwrap().read,
            vec![Some(vec![1.0]), Some(vec![3.0])]
        );
    }

    #[tokio::test]
    async fn test_forget_publishes_nothing_and_the_next_tick_does() {
        let (p, src, reader) = push_reader();
        let (pusher, log) = (Arc::clone(&src.pusher), reader.log.clone());
        let (mut rt, _updater) = runtime(p, vec![src.boxed(), reader.boxed()]);
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        let src_pusher = pusher.lock().unwrap().clone().unwrap();
        src_pusher.push(matrix_frame(1.0, 2));
        ticker.tick(0.00).await.unwrap();
        src_pusher.push(matrix_frame(2.0, 2));
        ticker.runtime.executor_mut().forget(Vec::<String>::new());
        assert_eq!(latest(ticker.runtime, "src", "out"), Some(vec![1.0, 1.0]));
        ticker.tick(0.02).await.unwrap();
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
        assert_eq!(
            log.lock().unwrap().read.last().unwrap(),
            &Some(vec![2.0, 2.0])
        );
    }

    /// Python checks that a kept node's port buffers survive a plan update; Rust ports have
    /// no reused buffers, so this checks what that protects: a kept node's pusher, handed
    /// out at start, still reaches its readers after an update.
    #[tokio::test]
    async fn test_a_plan_update_keeps_a_kept_nodes_buffers() {
        let (p, src, reader) = push_reader();
        let (pusher, log) = (Arc::clone(&src.pusher), reader.log.clone());
        let (mut rt, mut updater) = runtime(p.clone(), vec![src.boxed(), reader.boxed()]);
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        let src_pusher = pusher.lock().unwrap().clone().unwrap();
        src_pusher.push(matrix_frame(1.0, 2));
        ticker.tick(0.00).await.unwrap();
        let mut update = PlanUpdate::new(p);
        update.rerouted = vec!["reader".into()];
        updater.update_now(ticker.runtime, update).await.unwrap();
        src_pusher.push(matrix_frame(2.0, 2));
        ticker.tick(0.02).await.unwrap();
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
        assert_eq!(
            log.lock().unwrap().read.last().unwrap(),
            &Some(vec![2.0, 2.0])
        );
        let _ = push;
    }
}

mod test_start_retries {
    use super::*;

    #[test]
    fn test_the_delay_doubles_from_one_second_to_a_minute() {
        let delays: Vec<f64> = (1..9).map(start_retry_delay).collect();
        assert_eq!(delays, vec![1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 60.0, 60.0]);
    }

    fn sim(
        p: RunPlan,
        nodes: Vec<(String, Box<dyn rasl_graph::Node>)>,
        clock: &SimClock,
    ) -> (rasl_runtime::Runtime, rasl_runtime::Updater) {
        sim_runtime(p, nodes, clock, None)
    }

    #[tokio::test]
    async fn test_a_node_whose_start_fails_is_not_pulled_and_starts_on_a_later_retry() {
        let clock = SimClock::new();
        clock.set(1000.0);
        let reader = Probe::sink("reader", 50.0).writes(Writes::Nothing);
        let rl = reader.log.clone();
        let (mut rt, mut updater) = sim(plan(&["reader"], &[]), vec![reader.boxed()], &clock);
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        ticker.tick(0.00).await.unwrap();

        let mut flaky = Probe::new("flaky").writes(Writes::TickNumber);
        flaky.start_failures = 2;
        flaky.inputs_none();
        let fl = flaky.log.clone();
        let mut update = PlanUpdate::new(plan(&["flaky", "reader"], &[("flaky", "reader")]));
        update.nodes = vec![("flaky".into(), flaky.boxed().1)];
        update.added = vec!["flaky".into()];
        updater.update_now(ticker.runtime, update).await.unwrap();
        assert_eq!(ticker.runtime.unstarted(), vec!["flaky"]);
        assert_eq!(fl.lock().unwrap().stops, 1); // half-started node stopped

        ticker.tick(0.02).await.unwrap(); // retry not due yet (1 s)
        assert!(fl.lock().unwrap().starts == 1 && fl.lock().unwrap().ticks.is_empty());
        assert_eq!(rl.lock().unwrap().read.last().unwrap(), &None);
        clock.advance(1.0);
        ticker.tick(0.04).await.unwrap(); // second attempt fails: next in 2 s
        assert_eq!(fl.lock().unwrap().starts, 2);
        assert_eq!(ticker.runtime.unstarted(), vec!["flaky"]);
        clock.advance(1.0);
        ticker.tick(0.06).await.unwrap();
        assert_eq!(fl.lock().unwrap().starts, 2);
        clock.advance(1.0);
        ticker.tick(0.08).await.unwrap(); // third attempt starts it, and it is pulled in the same tick
        assert_eq!(fl.lock().unwrap().starts, 3);
        assert!(ticker.runtime.unstarted().is_empty());
        assert_eq!(fl.lock().unwrap().ticks.len(), 1);
        assert_eq!(
            rl.lock().unwrap().read.last().unwrap(),
            &Some(vec![4.0, 4.0])
        );
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
    }

    #[tokio::test]
    async fn test_a_later_update_that_removes_the_node_stops_retrying_it() {
        let clock = SimClock::new();
        let reader = Probe::sink("reader", 50.0);
        let (mut rt, mut updater) = sim(plan(&["reader"], &[]), vec![reader.boxed()], &clock);
        let ticker = Ticker::start(&mut rt).await.unwrap();
        let mut broken = Probe::new("broken");
        broken.start_failures = usize::MAX;
        let mut update = PlanUpdate::new(plan(&["broken", "reader"], &[("broken", "reader")]));
        update.nodes = vec![("broken".into(), broken.boxed().1)];
        update.added = vec!["broken".into()];
        updater.update_now(ticker.runtime, update).await.unwrap();
        assert_eq!(ticker.runtime.unstarted(), vec!["broken"]);
        let mut update = PlanUpdate::new(plan(&["reader"], &[]));
        update.removed = vec!["broken".into()];
        updater.update_now(ticker.runtime, update).await.unwrap();
        assert!(ticker.runtime.unstarted().is_empty() && ticker.runtime.start_retries.is_empty());
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
    }

    #[tokio::test(start_paused = true)]
    async fn test_with_nothing_ticking_starts_are_still_retried() {
        let mut late = Probe::new("late");
        late.start_failures = 1;
        let ll = late.log.clone();
        let (mut rt, mut updater) = runtime(RunPlan::new(Vec::<&str>::new()), vec![]);
        let handle = rt.handle();
        let mut update = PlanUpdate::new(plan(&["late"], &[]));
        update.nodes = vec![("late".into(), late.boxed().1)];
        update.added = vec!["late".into()];
        let stopper = tokio::spawn(async move {
            updater.update(update).await.unwrap();
            // The retry is due a second after the failed start; nothing ticks meanwhile
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            handle.stop();
        });
        rt.run().await.unwrap();
        rasl_runtime::testing::assert_released(&rt).await;
        stopper.await.unwrap();
        assert!(rt.rate_drivers().is_empty());
        assert_eq!(ll.lock().unwrap().starts, 2);
        assert!(rt.unstarted().is_empty());
    }
}

mod test_feedback_ports {
    use super::*;

    fn step(id: &str) -> Probe {
        Probe::new(id).writes(Writes::TickNumber)
    }

    #[tokio::test]
    async fn test_a_loop_through_a_feedback_port_runs_every_node_every_tick() {
        let (a, b, c) = (step("a").with_feedback(), step("b"), step("c"));
        let out = Probe::sink("out", 50.0).writes(Writes::TickNumber);
        let (al, cl) = (a.log.clone(), c.log.clone());
        let p = RunPlan::new(["a", "b", "c", "out"])
            .connect(Edge::new("a", "out", "b", "in"))
            .connect(Edge::new("b", "out", "c", "in"))
            .connect_back(Edge::new("c", "out", "a", "rate")) // c feeds nothing else
            .connect(Edge::new("b", "out", "out", "in"));
        let (mut rt, _updater) = runtime(p, vec![a.boxed(), b.boxed(), c.boxed(), out.boxed()]);
        assert!(rt.undriven().is_empty());
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        for n in 0..5 {
            ticker.tick(f64::from(n) * 0.02).await.unwrap();
        }
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
        let f = |v: &[f32]| v.iter().map(|x| Some(*x)).collect::<Vec<_>>();
        // c runs every tick, after b: it reads b's frame of the same tick
        assert_eq!(cl.lock().unwrap().seen, f(&[0.0, 1.0, 2.0, 3.0, 4.0]));
        // a reads nothing on tick 0, then on tick n what c wrote on tick n - 1
        let mut want = vec![None];
        want.extend(f(&[0.0, 1.0, 2.0, 3.0]));
        assert_eq!(al.lock().unwrap().seen_rate, want);
        for id in ["a", "b", "c", "out"] {
            assert_eq!(rt.monitor().get_stats(id).unwrap().failure_count, 0);
        }
    }

    #[tokio::test]
    async fn test_a_feedback_port_reads_the_previous_tick_when_its_source_ran_earlier() {
        let (src, mid) = (step("src"), step("mid"));
        let sink = Probe::sink("sink", 50.0)
            .writes(Writes::TickNumber)
            .with_feedback();
        let sl = sink.log.clone();
        let p = RunPlan::new(["src", "mid", "sink"])
            .connect(Edge::new("src", "out", "mid", "in"))
            .connect(Edge::new("mid", "out", "sink", "in"))
            .connect_back(Edge::new("src", "out", "sink", "rate"));
        let (mut rt, _updater) = runtime(p, vec![src.boxed(), mid.boxed(), sink.boxed()]);
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        for n in 0..5 {
            ticker.tick(f64::from(n) * 0.02).await.unwrap();
        }
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
        let log = sl.lock().unwrap();
        let f = |v: &[f32]| v.iter().map(|x| Some(*x)).collect::<Vec<_>>();
        assert_eq!(log.seen, f(&[0.0, 1.0, 2.0, 3.0, 4.0])); // src ran earlier in each tick
        let mut want = vec![None];
        want.extend(f(&[0.0, 1.0, 2.0, 3.0]));
        assert_eq!(log.seen_rate, want);
        assert_eq!(rt.monitor().get_stats("sink").unwrap().failure_count, 0);
    }

    #[tokio::test]
    async fn test_a_failing_back_edge_source_does_not_end_the_sinks_tick() {
        let a = step("a").with_feedback();
        let c = step("c").broken();
        let out = Probe::sink("out", 50.0).writes(Writes::TickNumber);
        let ol = out.log.clone();
        let p = RunPlan::new(["a", "c", "out"])
            .connect(Edge::new("a", "out", "c", "in"))
            .connect_back(Edge::new("c", "out", "a", "rate"))
            .connect(Edge::new("a", "out", "out", "in"));
        let (mut rt, _updater) = runtime(p, vec![a.boxed(), c.boxed(), out.boxed()]);
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        for n in 0..3 {
            ticker.tick(f64::from(n) * 0.02).await.unwrap();
        }
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
        assert_eq!(
            ol.lock().unwrap().seen,
            vec![Some(0.0), Some(1.0), Some(2.0)]
        );
        assert_eq!(rt.monitor().get_stats("c").unwrap().failure_count, 3);
    }
}

mod test_outputs_carry_the_plans_types {
    use super::*;
    use rasl_signal::LEVELS;

    /// Python's `tests/graph/test_ports.py::TestOutputPortCarries` test: in Rust the
    /// runtime's output slots carry the type, so it is tested here.
    #[tokio::test]
    async fn test_it_is_the_produced_type_until_the_runtime_binds_one() {
        let typed = nodes::Typed::new("m");
        let carried = Arc::clone(&typed.carried);
        let (mut rt, _updater) = runtime(
            plan(&["m", "sink"], &[("m", "sink")]),
            vec![
                ("m".into(), Box::new(typed)),
                Probe::sink("sink", 20.0).boxed(),
            ],
        );
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        ticker.tick(0.0).await.unwrap();
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
        assert_eq!(carried.lock().unwrap().as_slice(), &["MatrixPayload"]);
    }

    #[tokio::test]
    async fn test_the_runtime_binds_the_plans_types_and_a_plan_update_rebinds_them() {
        let typed = nodes::Typed::new("m");
        let carried = Arc::clone(&typed.carried);
        let mut first = plan(&["m", "sink"], &[("m", "sink")]);
        first
            .output_types
            .insert(("m".into(), "out".into()), &LEVELS);
        let (mut rt, mut updater) = runtime(
            first,
            vec![
                ("m".into(), Box::new(typed)),
                Probe::sink("sink", 20.0).boxed(),
            ],
        );
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        ticker.tick(0.00).await.unwrap();
        let key = ("m".into(), "out".into());
        assert_eq!(
            ticker.runtime.executor().latest[&key]
                .payload()
                .payload_type()
                .class_name,
            "LevelsPayload"
        );
        // the next plan gives the same node's output another type
        let mut second = plan(&["m", "sink"], &[("m", "sink")]);
        second
            .output_types
            .insert(("m".into(), "out".into()), &MATRIX);
        let mut update = PlanUpdate::new(second);
        update.rerouted = vec!["m".into()];
        updater.update_now(ticker.runtime, update).await.unwrap();
        ticker.tick(0.05).await.unwrap();
        assert_eq!(
            ticker.runtime.executor().latest[&key]
                .payload()
                .payload_type()
                .class_name,
            "MatrixPayload"
        );
        ticker.finish().await;
        rasl_runtime::testing::assert_released(&rt).await;
        assert_eq!(
            carried.lock().unwrap().as_slice(),
            &["LevelsPayload", "MatrixPayload"]
        );
    }
}

mod test_published_run_start {
    use super::*;

    /// Rust only: the handle says when ticks became due (the web server's stall check counts
    /// from it), from the run's start and again from each swap.
    #[tokio::test(start_paused = true)]
    async fn the_run_start_is_published_and_moves_with_a_swap() {
        let (mut rt, mut updater) =
            runtime(plan(&["out"], &[]), vec![Probe::sink("out", 50.0).boxed()]);
        let handle = rt.handle();
        assert_eq!(handle.run_started_at(), 0.0, "not before the run");
        let watcher = handle.clone();
        let checks = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let first = watcher.run_started_at();
            assert!(first > 0.0 && first <= watcher.now(), "{first}");
            let mut update = PlanUpdate::new(plan(&["extra", "out"], &[]));
            update.nodes = vec![("extra".into(), Probe::new("extra").boxed().1)];
            update.added = vec!["extra".into()];
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            updater.update(update).await.unwrap();
            let second = watcher.run_started_at();
            assert!(second > first, "{second} after {first}");
            watcher.stop();
        });
        rt.run().await.unwrap();
        checks.await.unwrap();
        rasl_runtime::testing::assert_released(&rt).await;
    }
}
