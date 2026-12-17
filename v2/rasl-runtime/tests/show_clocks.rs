//! Show clocks at run time (time model T1, T3): a node on a declared clock sees that clock's
//! time in `tick.show`; rate commands ease it without a jump; nodes on the root see the wall
//! clock exactly.

mod common;

use common::*;
use rasl_graph::{ClockId, TickContext};
use rasl_runtime::{ClockCommand, ClockError, RunPlan, RuntimeError, SimClock};

fn shows(log: &SharedLog) -> Vec<(f64, f64, f64)> {
    log.lock()
        .unwrap()
        .ticks
        .iter()
        .map(|t| (t.show.t, t.show.dt, t.show.rate))
        .collect()
}

/// A plan of two sinks at 10 Hz: `slow` on a clock at half speed, `wall` on the root.
fn two_sinks() -> (RunPlan, ClockId) {
    let (plan, half) = RunPlan::new(["slow", "wall"]).with_clock("half", None, 0.5);
    (plan.on_clock("slow", half), half)
}

async fn run(
    plan: RunPlan,
    ticks: u64,
    mut between: impl FnMut(u64, &mut rasl_runtime::Runtime),
) -> (SharedLog, SharedLog) {
    let (slow, wall) = (Probe::sink("slow", 10.0), Probe::sink("wall", 10.0));
    let (slow_log, wall_log) = (slow.log.clone(), wall.log.clone());
    let clock = SimClock::new();
    let mut rt = sim_runtime(plan, vec![slow.boxed(), wall.boxed()], &clock, None);
    rt.start_nodes().await.unwrap();
    for n in 0..ticks {
        let t = n as f64 * 0.1;
        clock.set(t);
        between(n, &mut rt);
        rt.tick(&TickContext::new(n, t, 0.0, t), &["slow", "wall"])
            .await;
    }
    rt.stop_nodes().await;
    (slow_log, wall_log)
}

#[tokio::test]
async fn test_a_node_on_a_half_speed_clock_sees_half_the_time() {
    let (plan, _) = two_sinks();
    let (slow, wall) = run(plan, 5, |_, _| {}).await;
    let slow = shows(&slow);
    for (n, (t, dt, rate)) in slow.iter().enumerate().skip(1) {
        assert!(approx(*t, n as f64 * 0.05), "{slow:?}");
        assert!(approx(*dt, 0.05));
        assert_eq!(*rate, 0.5);
    }
    // The root clock is the wall clock, bit for bit
    let log = wall.lock().unwrap();
    for tick in &log.ticks {
        assert_eq!(tick.show.t, tick.t);
        assert_eq!(tick.show.dt, tick.dt);
        assert_eq!(tick.show.clock, ClockId::ROOT);
    }
}

#[tokio::test]
async fn test_a_stop_eases_the_clock_to_rest_and_a_start_brings_it_back() {
    let (plan, _) = two_sinks();
    let (slow, _) = run(plan, 41, |n, rt| match n {
        10 => rt
            .clock_command("half", ClockCommand::Stop { seconds: 1.0 })
            .unwrap(),
        30 => rt
            .clock_command("half", ClockCommand::Start { seconds: 0.0 })
            .unwrap(),
        _ => {}
    })
    .await;
    let slow = shows(&slow);
    // Before: half speed. The stop eases over 1 s (0.25 s of show time), then it holds
    assert!(approx(slow[10].0, 0.5));
    assert!(approx(slow[20].0, 0.75));
    assert!(approx(slow[29].0, 0.75));
    assert_eq!(slow[25].2, 0.0);
    // No jump anywhere: each step is at most half a tick of wall time
    for w in slow.windows(2) {
        assert!(w[1].0 >= w[0].0 && w[1].0 - w[0].0 <= 0.05 + 1e-12, "{w:?}");
    }
    // Started at once at 3 s: half speed again
    assert!(approx(slow[40].0, 0.75 + 0.5));
}

#[tokio::test]
async fn test_a_command_through_the_handle_is_applied_by_the_control_side() {
    let (plan, _) = two_sinks();
    let (slow, _) = run(plan, 21, |n, rt| {
        if n == 10 {
            rt.handle().clock(
                "half",
                ClockCommand::SetRate {
                    rate: 1.0,
                    seconds: 0.0,
                },
            );
            rt.apply_clock_commands();
        }
    })
    .await;
    let slow = shows(&slow);
    assert!(approx(slow[20].0, 0.5 + 1.0));
}

#[tokio::test]
async fn test_bad_clocks_are_refused() {
    let (plan, _) = RunPlan::new(["a"]).with_clock("c", None, -1.0);
    let result = rasl_runtime::Runtime::new(
        plan,
        vec![Probe::sink("a", 10.0).boxed()],
        Default::default(),
    );
    assert!(matches!(
        result,
        Err(RuntimeError::Clocks(ClockError::Rate { .. }))
    ));
    let (plan, _) = two_sinks();
    let clock = SimClock::new();
    let mut rt = sim_runtime(
        plan,
        vec![
            Probe::sink("slow", 10.0).boxed(),
            Probe::sink("wall", 10.0).boxed(),
        ],
        &clock,
        None,
    );
    assert!(matches!(
        rt.clock_command("nope", ClockCommand::Stop { seconds: 1.0 }),
        Err(ClockError::NoSuchClock(_))
    ));
}

#[tokio::test]
async fn test_a_kept_node_moved_to_a_clock_showing_another_time_is_restarted() {
    // Moving `wall` onto the half-speed clock would send its show time back: the runtime
    // restarts it there, built from its settings (time model decision 2). These test nodes
    // have none, so the update is refused, saying why
    let (plan, half) = two_sinks();
    let moved = plan.clone().on_clock("wall", half);
    let clock = SimClock::new();
    let mut rt = sim_runtime(
        plan.clone(),
        vec![
            Probe::sink("slow", 10.0).boxed(),
            Probe::sink("wall", 10.0).boxed(),
        ],
        &clock,
        None,
    );
    rt.start_nodes().await.unwrap();
    clock.set(1.0);
    rt.tick(&TickContext::new(0, 1.0, 0.0, 1.0), &["slow", "wall"])
        .await;
    let refused = rt
        .apply_update(rasl_runtime::PlanUpdate::new(moved.clone()))
        .await;
    assert!(
        format!("{refused:?}").contains("node wall moves to another show clock"),
        "{refused:?}"
    );
    // Restarting it there explicitly is allowed
    let mut update = rasl_runtime::PlanUpdate::new(moved);
    update.restarted = vec!["wall".into()];
    let (id, node) = Probe::sink("wall", 10.0).boxed();
    update.nodes = vec![(id.into(), node)];
    rt.apply_update(update).await.unwrap();
    rt.stop_nodes().await;
}

#[tokio::test]
async fn test_a_kept_node_wrapped_in_a_new_clock_at_rate_one_keeps_running_on_its_time() {
    // A new clock starts at its parent's time, so `wall` shows the same time there and is
    // neither restarted nor moved in time (decision 2)
    let (plan, _) = two_sinks();
    let (wrapped, same) = plan.clone().with_clock("same", None, 1.0);
    let wrapped = wrapped.on_clock("wall", same);
    let (slow, wall) = (Probe::sink("slow", 10.0), Probe::sink("wall", 10.0));
    let wall_log = wall.log.clone();
    let clock = SimClock::new();
    let mut rt = sim_runtime(plan, vec![slow.boxed(), wall.boxed()], &clock, None);
    rt.start_nodes().await.unwrap();
    for n in 0..10 {
        let t = n as f64 * 0.1;
        clock.set(t);
        if n == 5 {
            rt.apply_update(rasl_runtime::PlanUpdate::new(wrapped.clone()))
                .await
                .unwrap();
        }
        rt.tick(&TickContext::new(n, t, 0.0, t), &["slow", "wall"])
            .await;
    }
    rt.stop_nodes().await;
    // The same object ran every tick, and its show time stayed the wall clock's
    let log = wall_log.lock().unwrap();
    assert_eq!(log.ticks.len(), 10);
    for tick in &log.ticks {
        assert!(approx(tick.show.t, tick.t), "{} {}", tick.show.t, tick.t);
    }
}

/// Removing a clock a node runs on (time model decision 2, the node falling back to the
/// root): with settings known, the runtime builds the node anew when the times differ.
mod removed_clock {
    use std::sync::{LazyLock, Mutex};

    use rasl_graph::{ConfigValue, Node, NodeConfigError, NodeKind, NodeType};
    use rasl_runtime::{NodeSettings, PlanUpdate};
    use serde_json::json;

    use super::*;

    /// The ids and logs of the probes built from settings (tests run in parallel).
    static BUILT: Mutex<Vec<(String, SharedLog)>> = Mutex::new(Vec::new());

    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        let id = config["id"].as_str().unwrap();
        let probe = Probe::sink(id, 10.0);
        BUILT
            .lock()
            .unwrap()
            .push((id.to_owned(), probe.log.clone()));
        Ok(probe.boxed().1)
    }

    static PROBE: LazyLock<NodeType> = LazyLock::new(|| {
        NodeType::new("Probe", NodeKind::Sink, build, || json!({})).with_update(probe_update)
    });

    /// Run `wall` on a clock at `rate` for 5 ticks, then remove the clock. Returns the
    /// running probe's log, and the log of a probe built for the update, if any.
    async fn remove_clock_at(rate: f64, id: &str) -> (SharedLog, Option<SharedLog>) {
        let (plan, one) = RunPlan::new([id]).with_clock("one", None, rate);
        let mut plan = plan.on_clock(id, one);
        plan.settings.insert(
            id.into(),
            NodeSettings {
                node_type: &PROBE,
                config: json!({"id": id}),
            },
        );
        let mut removed = RunPlan::new([id]);
        removed.settings = plan.settings.clone();
        let wall = Probe::sink(id, 10.0);
        let log = wall.log.clone();
        let clock = SimClock::new();
        let mut rt = sim_runtime(plan, vec![wall.boxed()], &clock, None);
        rt.start_nodes().await.unwrap();
        for n in 0..10 {
            let t = n as f64 * 0.1;
            clock.set(t);
            if n == 5 {
                rt.apply_update(PlanUpdate::new(removed.clone()))
                    .await
                    .unwrap();
            }
            rt.tick(&TickContext::new(n, t, 0.0, t), &[id]).await;
        }
        rt.stop_nodes().await;
        let fresh = BUILT
            .lock()
            .unwrap()
            .iter()
            .find(|(built, _)| built == id)
            .map(|(_, log)| log.clone());
        (log, fresh)
    }

    #[tokio::test]
    async fn test_a_node_on_a_removed_clock_at_rate_one_keeps_running() {
        let (log, fresh) = remove_clock_at(1.0, "steady").await;
        assert!(fresh.is_none(), "no node was built");
        let log = log.lock().unwrap();
        assert_eq!(log.ticks.len(), 10);
        assert_eq!(log.stops, 1, "stopped only with the run");
        for tick in &log.ticks {
            assert!(approx(tick.show.t, tick.t), "{} {}", tick.show.t, tick.t);
        }
    }

    #[tokio::test]
    async fn test_a_node_on_a_removed_clock_showing_another_time_is_rebuilt_on_the_root() {
        let (log, fresh) = remove_clock_at(0.5, "halved").await;
        let old = log.lock().unwrap();
        assert_eq!(old.ticks.len(), 5, "the old node ran until the update");
        assert_eq!(old.stops, 1);
        assert!(approx(old.ticks[4].show.t, 0.2));
        let fresh = fresh.expect("a node built from its settings");
        let fresh = fresh.lock().unwrap();
        assert_eq!(fresh.ticks.len(), 5);
        assert_eq!(fresh.starts, 1);
        for tick in &fresh.ticks {
            assert_eq!(tick.show.t, tick.t);
            assert_eq!(tick.show.clock, ClockId::ROOT);
        }
    }
}

/// Matt's option C for decision 2: a moved node whose clock shows another time is restarted
/// only if it is Stateful and does not rebase; one that rebases is told the two times at
/// the swap; a Pure or External one keeps running as it is.
mod moved_by_time_model {
    use rasl_graph::TimeModel;
    use rasl_runtime::{NodeTime, PlanUpdate};

    use super::*;

    /// Move `wall` from the root onto the half-speed clock before tick 5, with `time` as
    /// its time in the new plan. Returns its log.
    async fn move_wall(time: NodeTime) -> SharedLog {
        let (plan, half) = two_sinks();
        let mut moved = plan.clone().on_clock("wall", half);
        moved.node_time.insert("wall".into(), time);
        let (slow, wall) = (Probe::sink("slow", 10.0), Probe::sink("wall", 10.0));
        let log = wall.log.clone();
        let clock = SimClock::new();
        let mut rt = sim_runtime(plan, vec![slow.boxed(), wall.boxed()], &clock, None);
        rt.start_nodes().await.unwrap();
        for n in 0..10 {
            let t = n as f64 * 0.1;
            clock.set(t);
            if n == 5 {
                rt.apply_update(PlanUpdate::new(moved.clone()))
                    .await
                    .unwrap();
            }
            rt.tick(&TickContext::new(n, t, 0.0, t), &["slow", "wall"])
                .await;
        }
        rt.stop_nodes().await;
        log
    }

    #[tokio::test]
    async fn test_a_moved_node_that_rebases_is_told_both_clocks_times_at_the_swap() {
        let log = move_wall(NodeTime {
            model: TimeModel::Stateful,
            rebases: true,
        })
        .await;
        let log = log.lock().unwrap();
        assert_eq!(log.ticks.len(), 10, "kept running");
        assert_eq!(log.stops, 1);
        // At the last tick before the swap (0.4 s) the root showed 0.4, the half clock 0.2
        assert_eq!(log.rebases.len(), 1);
        let (from, to) = log.rebases[0];
        assert!(approx(from, 0.4) && approx(to, 0.2), "{from} {to}");
        assert!(approx(log.ticks[5].show.t, 0.25));
    }

    #[tokio::test]
    async fn test_a_moved_pure_or_external_node_keeps_running_on_the_new_clocks_time() {
        for model in [TimeModel::Pure, TimeModel::External] {
            let log = move_wall(NodeTime {
                model,
                rebases: false,
            })
            .await;
            let log = log.lock().unwrap();
            assert_eq!(log.ticks.len(), 10, "{model:?} kept running");
            assert!(log.rebases.is_empty());
            assert!(approx(log.ticks[5].show.t, 0.25));
        }
    }

    /// Run `n` on `old` for 5 ticks at 10 Hz, apply `new` (with `time` for `n`), run 2 more.
    async fn moved(old: RunPlan, mut new: RunPlan, time: NodeTime) -> SharedLog {
        new.node_time.insert("n".into(), time);
        let probe = Probe::sink("n", 10.0);
        let log = probe.log.clone();
        let clock = SimClock::new();
        let mut rt = sim_runtime(old, vec![probe.boxed()], &clock, None);
        rt.start_nodes().await.unwrap();
        for k in 0..7 {
            let t = k as f64 * 0.1;
            clock.set(t);
            if k == 5 {
                rt.apply_update(PlanUpdate::new(new.clone())).await.unwrap();
            }
            rt.tick(&TickContext::new(k, t, 0.0, t), &["n"]).await;
        }
        rt.stop_nodes().await;
        log
    }

    const REBASES: NodeTime = NodeTime {
        model: TimeModel::Stateful,
        rebases: true,
    };
    const PURE: NodeTime = NodeTime {
        model: TimeModel::Pure,
        rebases: false,
    };

    #[tokio::test]
    async fn test_a_move_to_another_clock_that_takes_the_same_id_starts_with_its_own_dt() {
        // `n` is on `a` (id 1); the update drops `a`, so `b` becomes id 1, and moves `n`
        // there. Same id, another clock: its first show.dt is `b`'s own, not `b` minus `a`
        let (old, a) = RunPlan::new(["n"]).with_clock("a", None, 1.0);
        let (old, _) = old.with_clock("b", None, 2.0);
        let (new, b) = RunPlan::new(["n"]).with_clock("b", None, 2.0);
        assert_eq!(a, b);
        for time in [REBASES, PURE] {
            let log = moved(
                old.clone().on_clock("n", a),
                new.clone().on_clock("n", b),
                time,
            )
            .await;
            let log = log.lock().unwrap();
            let first = &log.ticks[5].show;
            assert!(approx(first.dt, 0.2), "{time:?}: {}", first.dt);
            assert!(approx(log.ticks[6].show.dt, 0.2));
        }
    }

    #[tokio::test]
    async fn test_a_node_on_a_clock_whose_id_changes_keeps_its_show_dt() {
        // `a` goes, so `b` (with `n` on it) moves from id 2 to id 1: not a move at all
        let (old, _) = RunPlan::new(["n"]).with_clock("a", None, 1.0);
        let (old, b_old) = old.with_clock("b", None, 0.5);
        let (new, b_new) = RunPlan::new(["n"]).with_clock("b", None, 0.5);
        let log = moved(old.on_clock("n", b_old), new.on_clock("n", b_new), PURE).await;
        let log = log.lock().unwrap();
        assert!(log.rebases.is_empty());
        for tick in &log.ticks[1..] {
            assert!(approx(tick.show.dt, 0.05), "{}", tick.show.dt);
        }
        assert!(approx(log.ticks[6].show.t, 0.3));
    }

    #[tokio::test]
    async fn test_a_move_between_two_kept_clocks_rebases_from_both_their_times() {
        // The clocks do not change (no new clock tables): the times come from the same ones
        let (p, one) = RunPlan::new(["n"]).with_clock("one", None, 1.0);
        let (p, two) = p.with_clock("two", None, 0.5);
        let log = moved(p.clone().on_clock("n", one), p.on_clock("n", two), REBASES).await;
        let log = log.lock().unwrap();
        assert_eq!(log.rebases.len(), 1);
        let (from, to) = log.rebases[0];
        assert!(approx(from, 0.4) && approx(to, 0.2), "{from} {to}");
        // Its last show time is read on the new clock: dt is the new clock's own
        assert!(
            approx(log.ticks[5].show.dt, 0.05),
            "{}",
            log.ticks[5].show.dt
        );
    }
}
