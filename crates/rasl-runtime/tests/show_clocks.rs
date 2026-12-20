//! Show clocks at run time: a node on a nested graph's clock sees that clock's time in
//! `tick.show`; rate commands ease it without a jump; nodes on the show's clock see the wall
//! clock exactly while it runs at rate 1; an update that moves a kept node to another clock,
//! or a kept clock inside another, is refused.

mod common;

use common::*;
use rasl_graph::{ClockId, TickContext};
use rasl_runtime::{ClockCommand, ClockError, RunPlan, RuntimeError, SimClock, UpdateRefused};

fn shows(log: &SharedLog) -> Vec<(f64, f64, f64)> {
    log.lock()
        .unwrap()
        .ticks
        .iter()
        .map(|t| (t.show.t, t.show.dt, t.show.rate))
        .collect()
}

/// A plan of two sinks at 10 Hz: `slow` on a clock at half speed, `wall` on the show's.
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
    let (mut rt, _updater) = sim_runtime(plan, vec![slow.boxed(), wall.boxed()], &clock, None);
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
    // The show's clock at rate 1 is the wall clock, bit for bit
    let log = wall.lock().unwrap();
    for tick in &log.ticks {
        assert_eq!(tick.show.t, tick.t);
        assert_eq!(tick.show.dt, tick.dt);
        assert_eq!(tick.show.clock, ClockId::SHOW);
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
            rt.handle()
                .clock(
                    "half",
                    ClockCommand::SetRate {
                        rate: 1.0,
                        seconds: 0.0,
                    },
                )
                .unwrap();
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
    let (mut rt, _updater) = sim_runtime(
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

/// Run both sinks of `plan` for 5 ticks, offer `update`, then run 5 more. Returns what
/// `update_now` said and the two logs.
async fn update_after_five(
    plan: RunPlan,
    update: rasl_runtime::PlanUpdate,
) -> (Result<(), rasl_runtime::UpdateError>, SharedLog, SharedLog) {
    let (slow, wall) = (Probe::sink("slow", 10.0), Probe::sink("wall", 10.0));
    let (slow_log, wall_log) = (slow.log.clone(), wall.log.clone());
    let clock = SimClock::new();
    let (mut rt, mut updater) = sim_runtime(plan, vec![slow.boxed(), wall.boxed()], &clock, None);
    rt.start_nodes().await.unwrap();
    let mut update = Some(update);
    let mut result = Ok(());
    for n in 0..10 {
        let t = n as f64 * 0.1;
        clock.set(t);
        if n == 5 {
            result = updater
                .update_now(&mut rt, update.take().unwrap())
                .await
                .map(drop);
        }
        rt.tick(&TickContext::new(n, t, 0.0, t), &["slow", "wall"])
            .await;
    }
    rt.stop_nodes().await;
    (result, slow_log, wall_log)
}

/// The old plan ran on through a refused update: each sink ticked every time, never
/// restarted, and `slow` stayed at half speed and `wall` on the wall clock.
fn ran_on_untouched(slow: &SharedLog, wall: &SharedLog) {
    let slow = slow.lock().unwrap();
    assert_eq!((slow.ticks.len(), slow.starts, slow.stops), (10, 1, 1));
    for (n, tick) in slow.ticks.iter().enumerate() {
        assert!(approx(tick.show.t, n as f64 * 0.05), "{}", tick.show.t);
    }
    let wall = wall.lock().unwrap();
    assert_eq!((wall.ticks.len(), wall.starts, wall.stops), (10, 1, 1));
    for tick in &wall.ticks {
        assert_eq!(tick.show.t, tick.t);
        assert_eq!(tick.show.clock, ClockId::SHOW);
    }
}

#[tokio::test]
async fn test_an_update_moving_a_kept_node_to_another_clock_is_refused_and_the_old_plan_runs() {
    let (plan, half) = two_sinks();
    let moved = plan.clone().on_clock("wall", half);
    let (result, slow, wall) =
        update_after_five(plan.clone(), rasl_runtime::PlanUpdate::new(moved)).await;
    match result {
        Err(rasl_runtime::UpdateError::Refused(UpdateRefused::ClockMoved { node, from, to })) => {
            assert_eq!((&*node, &*from, &*to), ("wall", "", "half"));
        }
        other => panic!("{other:?}"),
    }
    ran_on_untouched(&slow, &wall);
    // The same move restarting the node is not a move of a running node: it is applied
    let mut update = rasl_runtime::PlanUpdate::new(plan.clone().on_clock("wall", half));
    update.restarted = vec!["wall".into()];
    let (id, node) = Probe::sink("wall", 10.0).boxed();
    update.nodes = vec![(id.into(), node)];
    let (result, _, _) = update_after_five(plan, update).await;
    assert!(result.is_ok(), "{result:?}");
}

#[tokio::test]
async fn test_an_update_putting_a_kept_clock_inside_another_is_refused_and_the_old_plan_runs() {
    let (plan, half) = two_sinks();
    let (plan, _) = plan.with_clock("outer", None, 1.0);
    // `half` moves inside `outer`: kept by path, another parent
    let (moved, outer) = RunPlan::new(["slow", "wall"]).with_clock("outer", None, 1.0);
    let (moved, half_inside) = moved.with_clock("half", Some(outer), 0.5);
    let moved = moved.on_clock("slow", half_inside);
    let (result, slow, wall) = update_after_five(
        plan.on_clock("slow", half),
        rasl_runtime::PlanUpdate::new(moved),
    )
    .await;
    match result {
        Err(rasl_runtime::UpdateError::Refused(UpdateRefused::ClockReparented {
            clock,
            from,
            to,
        })) => {
            assert_eq!((&*clock, &*from, &*to), ("half", "", "outer"));
        }
        other => panic!("{other:?}"),
    }
    ran_on_untouched(&slow, &wall);
}

/// Run `n` on `old` for 5 ticks at 10 Hz, apply `new`, run 2 more.
async fn updated(old: RunPlan, new: RunPlan) -> SharedLog {
    let probe = Probe::sink("n", 10.0);
    let log = probe.log.clone();
    let clock = SimClock::new();
    let (mut rt, mut updater) = sim_runtime(old, vec![probe.boxed()], &clock, None);
    rt.start_nodes().await.unwrap();
    for k in 0..7 {
        let t = k as f64 * 0.1;
        clock.set(t);
        if k == 5 {
            updater
                .update_now(&mut rt, rasl_runtime::PlanUpdate::new(new.clone()))
                .await
                .unwrap();
        }
        rt.tick(&TickContext::new(k, t, 0.0, t), &["n"]).await;
    }
    rt.stop_nodes().await;
    log
}

#[tokio::test]
async fn test_a_node_on_a_clock_whose_id_changes_keeps_its_show_dt() {
    // `a` goes, so `b` (with `n` on it) changes slot: the same path, so not a move at all
    let (old, _) = RunPlan::new(["n"]).with_clock("a", None, 1.0);
    let (old, b_old) = old.with_clock("b", None, 0.5);
    let (new, b_new) = RunPlan::new(["n"]).with_clock("b", None, 0.5);
    assert_ne!(b_old, b_new);
    let log = updated(old.on_clock("n", b_old), new.on_clock("n", b_new)).await;
    let log = log.lock().unwrap();
    assert_eq!(log.starts, 1);
    for tick in &log.ticks[1..] {
        assert!(approx(tick.show.dt, 0.05), "{}", tick.show.dt);
    }
    assert!(approx(log.ticks[6].show.t, 0.3));
}

#[tokio::test]
async fn test_a_command_whose_rate_or_seconds_is_not_a_number_is_refused() {
    let (plan, _) = two_sinks();
    let mut refused = Vec::new();
    let (slow, _) = run(plan, 10, |n, rt| {
        if n == 5 {
            for command in [
                ClockCommand::SetRate {
                    rate: f64::NAN,
                    seconds: 0.0,
                },
                ClockCommand::SetRate {
                    rate: f64::INFINITY,
                    seconds: 0.0,
                },
                ClockCommand::SetRate {
                    rate: 1.0,
                    seconds: f64::NAN,
                },
                ClockCommand::Stop {
                    seconds: f64::INFINITY,
                },
                ClockCommand::Start { seconds: f64::NAN },
            ] {
                refused.push(rt.clock_command("half", command));
            }
        }
    })
    .await;
    assert!(
        refused
            .iter()
            .all(|r| *r == Err(ClockError::Command("half".into()))),
        "{refused:?}"
    );
    // The clock runs on at half speed
    assert!(shows(&slow).iter().all(|(_, _, rate)| *rate == 0.5));
}
