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
async fn test_an_update_that_moves_a_kept_node_to_another_clock_is_refused() {
    // Moving `wall` onto the half-speed clock would send its show time from 0.9 back to
    // 0.5: refused until the reload rules for clocks land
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
    let refused = rt
        .apply_update(rasl_runtime::PlanUpdate::new(moved.clone()))
        .await;
    assert!(
        format!("{refused:?}").contains("cannot move the kept node wall"),
        "{refused:?}"
    );
    // Restarting it there is allowed
    let mut update = rasl_runtime::PlanUpdate::new(moved);
    update.restarted = vec!["wall".into()];
    let (id, node) = Probe::sink("wall", 10.0).boxed();
    update.nodes = vec![(id.into(), node)];
    rt.apply_update(update).await.unwrap();
    rt.stop_nodes().await;
}
