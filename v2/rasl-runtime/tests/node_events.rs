//! The nodes' coalesced events ([`rasl_runtime::NodeEvent`]) and the leak check
//! ([`rasl_runtime::testing`]): what subscribers are told, and what a stopped runtime must
//! have let go of. Rust-only: Python has neither.

mod common;

use std::any::Any;
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock, Mutex};

use common::*;
use rasl_graph::mailbox::Mailbox;
use rasl_graph::node::context::SharedResource;
use rasl_graph::{
    ConfigValue, InputPortSpec, Lease, Node, NodeConfigError, NodeContext, NodeError, NodeKind,
    NodeType, OutputPortSpec, PortIo, PortSpecs, ResourceKey, TickContext,
};
use rasl_runtime::testing::{assert_released, leaks};
use rasl_runtime::{
    NewSettings, NodeEvent, NodeEventKind, NodeSettings, NodeState, PlanUpdate, Runtime,
    RuntimeOptions, SimClock, Ticker,
};
use serde_json::json;
use tokio::sync::broadcast;

use NodeEventKind::*;

/// Everything received so far.
fn received(rx: &mut broadcast::Receiver<NodeEvent>) -> Vec<NodeEvent> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

/// The (node, kind) of each event.
fn kinds(events: &[NodeEvent]) -> Vec<(String, NodeEventKind)> {
    events
        .iter()
        .map(|e| (e.node.to_string(), e.kind))
        .collect()
}

fn of(events: &[NodeEvent], node: &str) -> Vec<NodeEvent> {
    events
        .iter()
        .filter(|e| &*e.node == node)
        .cloned()
        .collect()
}

mod test_events {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn test_a_run_reports_each_node_started_then_stopped() {
        let (mut rt, _updater) = runtime(
            plan(&["src", "sink"], &[("src", "sink")]),
            vec![Probe::new("src").boxed(), Probe::sink("sink", 50.0).boxed()],
        );
        let mut rx = rt.handle().events();
        run_for(&mut rt, 0.3).await;
        let events = received(&mut rx);
        for node in ["src", "sink"] {
            let seen: Vec<_> = of(&events, node)
                .iter()
                .map(|e| (e.kind, e.state, e.seq))
                .collect();
            assert_eq!(
                seen,
                [
                    (Started, NodeState::Running, 1),
                    (Stopped, NodeState::Stopped, 2)
                ],
                "{node}"
            );
        }
    }

    #[tokio::test]
    async fn test_a_node_failing_every_tick_costs_one_event_per_interval() {
        let clock = SimClock::new();
        let sink = Probe::sink("sink", 100.0).broken();
        let (mut rt, _updater) =
            sim_runtime(plan(&["sink"], &[]), vec![sink.boxed()], &clock, None);
        let mut rx = rt.events();
        run_for(&mut rt, 1.0).await;
        let events = of(&received(&mut rx), "sink");
        let failed = events.iter().filter(|e| e.kind == Failed).count();
        // 100 failures in a second, sent every 0.1 s
        assert!(
            (9..=11).contains(&failed),
            "{failed} events for 100 failures"
        );
        let total: u64 = events.iter().map(|e| e.coalesced).sum();
        assert_eq!(
            total, 102,
            "the start, 100 failures and the stop, each counted once"
        );
        assert_eq!(events.last().unwrap().kind, Stopped);
        let counts: Vec<u32> = events.iter().map(|e| e.consecutive_failures).collect();
        assert!(
            counts.windows(2).all(|w| w[0] < w[1] || w[1] == 0),
            "{counts:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_failing_node_is_reported_failed_then_disabled_then_running_after_an_update() {
        let (p, a, b) = two_sinks();
        let broken = Arc::clone(&a.broken);
        broken.store(true, Ordering::SeqCst);
        let mut a = a;
        a.max_errors = Some(3);
        let (mut rt, mut updater) = runtime(p.clone(), vec![a.boxed(), b.boxed()]);
        let mut rx = rt.events();
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        ticker.runtime.publish_events();
        let _ = received(&mut rx);

        ticker.tick(0.0).await.unwrap();
        ticker.runtime.publish_events();
        let first = of(&received(&mut rx), "a");
        assert_eq!((first[0].kind, first[0].consecutive_failures), (Failed, 1));
        for n in 1..5 {
            ticker.tick(n as f64 * 0.02).await.unwrap();
        }
        ticker.runtime.publish_events();
        let disabled = of(&received(&mut rx), "a");
        assert_eq!(disabled.len(), 1, "coalesced: {disabled:?}");
        assert_eq!(
            (
                disabled[0].kind,
                disabled[0].consecutive_failures,
                disabled[0].coalesced
            ),
            (Disabled, 3, 2),
            "two more failures, the last of which disabled it; then it is not pulled"
        );

        // New settings give it another chance; it is mended meanwhile
        broken.store(false, Ordering::SeqCst);
        let mut update = PlanUpdate::new(p);
        update.updated = vec![settings("a", "brighter")];
        updater.update_now(ticker.runtime, update).await.unwrap();
        ticker.runtime.publish_events();
        assert_eq!(kinds(&received(&mut rx)), [("a".into(), UpdateApplied)]);
        ticker.tick(0.2).await.unwrap();
        ticker.runtime.publish_events();
        // The update ended its run of failures, so its next success is not a recovery
        assert!(received(&mut rx).is_empty());
        ticker.finish().await;
        assert_released(&rt).await;
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_node_that_succeeds_after_failing_is_reported_recovered() {
        let sink = Probe::sink("sink", 50.0).broken();
        let broken = Arc::clone(&sink.broken);
        let (mut rt, _updater) = runtime(plan(&["sink"], &[]), vec![sink.boxed()]);
        let mut rx = rt.events();
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        for n in 0..3 {
            ticker.tick(n as f64 * 0.02).await.unwrap();
        }
        broken.store(false, Ordering::SeqCst);
        ticker.tick(0.06).await.unwrap();
        ticker.runtime.publish_events();
        // The first tick sent its events (none were sent before); the rest wait for the
        // next interval, or for publish_events
        let events: Vec<_> = received(&mut rx)
            .iter()
            .map(|e| (e.kind, e.consecutive_failures, e.coalesced))
            .collect();
        assert_eq!(events, [(Failed, 1, 2), (Recovered, 3, 3)]);
        ticker.finish().await;
        assert_released(&rt).await;
    }

    #[tokio::test(start_paused = true)]
    async fn test_refused_settings_and_a_restart_are_reported_per_node_and_instance() {
        let (p, a, b) = two_sinks();
        let (mut rt, mut updater) = runtime(p.clone(), vec![a.boxed(), b.boxed()]);
        let mut rx = rt.events();
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        ticker.runtime.publish_events();
        let started = received(&mut rx);
        let old = of(&started, "a")[0].instance;

        // The running node refuses "busy": the whole update is refused
        let mut update = PlanUpdate::new(p.clone());
        update.updated = vec![settings("a", "busy")];
        assert!(updater.update_now(ticker.runtime, update).await.is_err());
        ticker.runtime.publish_events();
        assert_eq!(kinds(&received(&mut rx)), [("a".into(), UpdateRefused)]);

        // A restart: a new object, a new instance, started before the old one stops
        let mut update = PlanUpdate::new(p);
        update.updated = vec![settings("a", "restart")];
        updater.update_now(ticker.runtime, update).await.unwrap();
        ticker.runtime.publish_events();
        let restart = received(&mut rx);
        // Sent in the order the objects were made: the old one first
        let seen: Vec<_> = restart.iter().map(|e| (e.kind, e.instance)).collect();
        let new = restart[1].instance;
        assert!(new > old);
        assert_eq!(seen, [(Stopped, old), (Started, new)]);
        let states = ticker.runtime.handle().node_states();
        let a: Vec<_> = of(&states, "a")
            .iter()
            .map(|e| (e.instance, e.state))
            .collect();
        assert_eq!(
            a,
            [(new, NodeState::Running)],
            "the replaced object is freed"
        );
        ticker.tick(0.0).await.unwrap();
        ticker.finish().await;
        assert_released(&rt).await;
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_node_that_fails_to_start_is_reported_then_started_on_retry() {
        let sink = Probe::sink("sink", 50.0);
        let p = plan(&["sink"], &[]);
        let (mut rt, mut updater) = runtime(p.clone(), vec![sink.boxed()]);
        let mut rx = rt.events();
        let mut ticker = Ticker::start(&mut rt).await.unwrap();
        let mut late = Probe::new("late");
        late.start_failures = 1;
        let mut update = PlanUpdate::new(plan(&["late", "sink"], &[("late", "sink")]));
        update.added = vec!["late".into()];
        update.nodes = vec![("late".into(), late.boxed().1)];
        updater.update_now(ticker.runtime, update).await.unwrap();
        ticker.runtime.publish_events();
        let late_events = of(&received(&mut rx), "late");
        assert_eq!(late_events.last().unwrap().kind, StartFailed);
        // Retried after a second
        tokio::time::advance(std::time::Duration::from_secs(2)).await;
        ticker.tick(2.0).await.unwrap();
        ticker.runtime.publish_events();
        assert_eq!(kinds(&received(&mut rx)), [("late".into(), Started)]);
        ticker.finish().await;
        assert_released(&rt).await;
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_node_disabled_in_one_run_is_reported_disabled_in_the_next() {
        let mut sink = Probe::sink("sink", 50.0).broken();
        sink.max_errors = Some(2);
        let (mut rt, _updater) = runtime(plan(&["sink"], &[]), vec![sink.boxed()]);
        run_for(&mut rt, 0.1).await;
        let mut rx = rt.events();
        let ticker = Ticker::start(&mut rt).await.unwrap();
        ticker.runtime.publish_events();
        let e = received(&mut rx).pop().unwrap();
        assert_eq!(
            (e.kind, e.state, e.consecutive_failures),
            (Disabled, NodeState::Disabled, 2)
        );
        assert_eq!(e.counts.disabled, 1, "said again, not counted again");
        ticker.finish().await;
        assert_released(&rt).await;
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_run_that_cannot_start_still_reports_why() {
        let mut bad = Probe::new("bad");
        bad.start_failures = 1;
        let (mut rt, _updater) = runtime(
            plan(&["bad", "sink"], &[("bad", "sink")]),
            vec![bad.boxed(), Probe::sink("sink", 50.0).boxed()],
        );
        let mut rx = rt.events();
        assert!(rt.run().await.is_err());
        let bad = of(&received(&mut rx), "bad");
        let last = bad.last().unwrap();
        assert_eq!(
            (last.kind, last.state),
            (StartFailed, NodeState::StartFailed)
        );
        assert_eq!(last.counts.start_failures, 1);
        assert_released(&rt).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_the_show_thread_reports_failures_to_subscribers() {
        let sink = Probe::sink("sink", 100.0).broken();
        let (mut rt, _updater) = Runtime::new(
            plan(&["sink"], &[]),
            vec![sink.boxed()],
            RuntimeOptions::default(),
        )
        .unwrap();
        let mut rx = rt.handle().events();
        rt.stop_after(0.5);
        rt.run().await.unwrap();
        assert_released(&rt).await;
        let events = received(&mut rx);
        let failed: Vec<_> = events.iter().filter(|e| e.kind == Failed).collect();
        assert!(!failed.is_empty(), "{events:?}");
        assert!(
            failed.len() < 20,
            "about 50 failures arrive coalesced, not one by one: {}",
            failed.len()
        );
        assert_eq!(events.first().unwrap().kind, Started);
        assert_eq!(events.last().unwrap().kind, Stopped);
        let total: u64 = failed.iter().map(|e| e.coalesced).sum();
        assert_eq!(
            total,
            u64::from(failed.last().unwrap().consecutive_failures),
            "every failure counted once"
        );
    }
}

mod test_leaks {
    use super::*;

    fn key() -> ResourceKey {
        ResourceKey {
            kind: "test.leak".into(),
            params: vec![],
        }
    }

    /// What a [`Leaky`] node lets out of its own keeping, to outlive it.
    #[derive(Default, Clone)]
    struct Kept {
        contexts: Arc<Mutex<Vec<NodeContext>>>,
        mailboxes: Arc<Mutex<Vec<Mailbox<u32>>>>,
    }

    /// A sink that takes a resource, a background task, and optionally lets things out.
    struct Leaky {
        base: rasl_graph::NodeBase,
        inputs: PortSpecs<InputPortSpec>,
        outputs: PortSpecs<OutputPortSpec>,
        lease: Option<Lease>,
        /// Keeps its lease at stop instead of releasing it.
        keeps_lease: bool,
        keeps_context: bool,
        keeps_mailbox: bool,
        /// Gives its resource an end-of-tick hook that holds a mailbox, as the sACN
        /// transport's do.
        hooks: bool,
        /// Spawns a task of its own with `tokio::spawn`, which nothing stops.
        spawns_raw: bool,
        kept: Kept,
    }

    /// An end-of-tick hook holding a mailbox on the runtime's bell.
    struct Hook(#[allow(dead_code)] Mutex<Mailbox<u32>>);

    impl rasl_graph::EndOfTick for Hook {
        fn end_tick(&self, _: &TickContext) -> Result<(), rasl_graph::ResourceError> {
            Ok(())
        }
    }

    impl Leaky {
        fn new(kept: &Kept) -> Self {
            Self {
                base: test_base("leaky"),
                inputs: PortSpecs::empty(),
                outputs: PortSpecs::empty(),
                lease: None,
                keeps_lease: false,
                keeps_context: false,
                keeps_mailbox: false,
                hooks: false,
                spawns_raw: false,
                kept: kept.clone(),
            }
        }
    }

    #[async_trait::async_trait]
    impl Node for Leaky {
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
        fn pull_rate(&self, _: &rasl_graph::Wiring) -> Option<f64> {
            Some(50.0)
        }
        async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
            let lease = ctx
                .acquire(
                    key(),
                    Box::new(|| Box::pin(async { Ok(Arc::new(()) as SharedResource) })),
                    Box::new(|_| Box::pin(async {})),
                )
                .await
                .map_err(|e| NodeError::new(e.0))?;
            if self.hooks {
                let (mailbox, _) = rasl_graph::mailbox::mailbox(0u32, ctx.bell());
                lease.on_end_tick(Arc::new(Hook(Mutex::new(mailbox))));
            }
            self.lease = Some(lease);
            ctx.start_background(std::future::pending());
            if self.spawns_raw {
                tokio::spawn(std::future::pending::<()>());
            }
            let (mailbox, reader) = rasl_graph::mailbox::mailbox(0u32, ctx.bell());
            if self.keeps_mailbox {
                self.kept.mailboxes.lock().unwrap().push(mailbox);
            }
            drop(reader);
            if self.keeps_context {
                self.kept.contexts.lock().unwrap().push(ctx.clone());
            }
            Ok(())
        }
        async fn stop(&mut self, _ctx: &NodeContext) -> Result<(), NodeError> {
            if let Some(lease) = self.lease.take() {
                if self.keeps_lease {
                    std::mem::forget(lease);
                } else {
                    lease.release().await;
                }
            }
            Ok(())
        }
        fn pull(&mut self, _: &TickContext, _: &mut dyn PortIo) -> Result<(), NodeError> {
            Ok(())
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    fn leaky_runtime(node: Leaky) -> (Runtime, rasl_runtime::Updater) {
        runtime(
            plan(&["leaky"], &[]),
            vec![("leaky".into(), Box::new(node))],
        )
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_node_that_releases_everything_passes_and_its_task_counts_while_it_runs() {
        let kept = Kept::default();
        let (mut rt, _updater) = leaky_runtime(Leaky::new(&kept));
        let ticker = Ticker::start(&mut rt).await.unwrap();
        let running = leaks(ticker.runtime);
        assert_eq!(running.running, [("leaky".into(), 1)]);
        assert_eq!(running.tasks, [("leaky".into(), 1)]);
        assert_eq!(running.leases.len(), 1, "held while it runs");
        ticker.finish().await;
        assert_released(&rt).await;
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_lease_kept_past_stop_is_a_leak() {
        let kept = Kept::default();
        let mut node = Leaky::new(&kept);
        node.keeps_lease = true;
        let (mut rt, _updater) = leaky_runtime(node);
        run_for_unchecked(&mut rt, 0.1).await;
        assert_eq!(leaks(&rt).leases, [(key(), 1)]);
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_mailbox_kept_past_stop_is_a_leak() {
        let kept = Kept::default();
        let mut node = Leaky::new(&kept);
        node.keeps_mailbox = true;
        let (mut rt, _updater) = leaky_runtime(node);
        run_for_unchecked(&mut rt, 0.1).await;
        assert_eq!(leaks(&rt).mailboxes, 1);
        kept.mailboxes.lock().unwrap().clear();
        assert_released(&rt).await;
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_closed_resources_end_of_tick_hook_is_freed_when_the_run_ends() {
        // The show holds the hook list it last took until its next tick: after the run's
        // last tick, the runtime lets it go itself
        let kept = Kept::default();
        let mut node = Leaky::new(&kept);
        node.hooks = true;
        let (mut rt, _updater) = leaky_runtime(node);
        run_for(&mut rt, 0.1).await;
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_replaced_node_whose_context_is_still_held_is_not_freed() {
        let kept = Kept::default();
        let mut first = Leaky::new(&kept);
        first.keeps_context = true;
        let p = plan(&["leaky"], &[]);
        let (mut rt, mut updater) = leaky_runtime(first);
        let ticker = Ticker::start(&mut rt).await.unwrap();
        let mut update = PlanUpdate::new(p);
        update.restarted = vec!["leaky".into()];
        update.nodes = vec![("leaky".into(), Box::new(Leaky::new(&kept)))];
        updater.update_now(ticker.runtime, update).await.unwrap();
        ticker.finish().await;
        assert_eq!(leaks(&rt).unfreed, [("leaky".into(), 1, 0)]);
        kept.contexts.lock().unwrap().clear();
        assert_released(&rt).await;
    }

    #[tokio::test(start_paused = true)]
    #[should_panic(expected = "1 more tokio tasks alive than before the run")]
    async fn test_a_task_a_node_spawned_itself_is_caught_against_a_baseline() {
        let kept = Kept::default();
        let mut node = Leaky::new(&kept);
        node.spawns_raw = true;
        let (mut rt, _updater) = leaky_runtime(node);
        let baseline = rasl_runtime::testing::alive_tasks();
        run_for_unchecked(&mut rt, 0.1).await;
        assert_released(&rt).await;
        rasl_runtime::testing::assert_released_since(&rt, baseline).await;
    }

    #[tokio::test(start_paused = true)]
    async fn test_a_clean_run_passes_against_a_baseline() {
        let (mut rt, _updater) = leaky_runtime(Leaky::new(&Kept::default()));
        let baseline = rasl_runtime::testing::alive_tasks();
        run_for_unchecked(&mut rt, 0.1).await;
        rasl_runtime::testing::assert_released_since(&rt, baseline).await;
    }

    #[tokio::test(start_paused = true)]
    #[should_panic(expected = "resource test.leak")]
    async fn test_assert_released_names_what_leaked() {
        let kept = Kept::default();
        let mut node = Leaky::new(&kept);
        node.keeps_lease = true;
        let (mut rt, _updater) = leaky_runtime(node);
        run_for_unchecked(&mut rt, 0.1).await;
        assert_released(&rt).await;
    }

    async fn run_for_unchecked(rt: &mut Runtime, seconds: f64) {
        rt.stop_after(seconds);
        rt.run().await.unwrap();
    }
}

// The settings-update probe type, as in robustness.rs

fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    Ok(Probe::sink(config["id"].as_str().unwrap(), 25.0).boxed().1)
}

static PROBE: LazyLock<NodeType> = LazyLock::new(|| {
    NodeType::new("Probe", NodeKind::Sink, build, || json!({})).with_update(probe_update)
});

fn settings(id: &str, mode: &str) -> NewSettings {
    NewSettings {
        id: id.into(),
        node_type: &PROBE,
        config: json!({"id": id, "mode": mode}),
    }
}

/// Two sinks, with the settings they were built from in the plan.
fn two_sinks() -> (rasl_runtime::RunPlan, Probe, Probe) {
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
