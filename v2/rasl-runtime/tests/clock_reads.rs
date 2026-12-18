//! Reading the show's clocks from another task (`RuntimeHandle::clocks`): each clock's show
//! time, its own rate and its rate against the wall clock as the show published them, joined
//! with the plan's names and rates, the live inputs and which clocks a command holds; the
//! clock watch that says when to read again; and commands refused at once.

mod common;

use common::*;
use rasl_graph::{ClockInput, TickContext};
use rasl_runtime::{
    ClockCommand, ClockError, ClockRead, ClockReads, PlanUpdate, RunPlan, Runtime, SimClock,
    Updater,
};

/// The clock at path `name` in `reads`.
fn read<'a>(reads: &'a ClockReads, name: &str) -> &'a ClockRead {
    reads
        .clocks
        .iter()
        .find(|c| &*c.name == name)
        .unwrap_or_else(|| panic!("no clock '{name}' in {reads:?}"))
}

fn names(reads: &ClockReads) -> Vec<&str> {
    reads.clocks.iter().map(|c| &*c.name).collect()
}

/// A runtime on a simulated clock over `plan`, whose nodes are `feed` (writes its pull
/// count) and `sink` (10 Hz, reads `feed`), started.
async fn started(plan: RunPlan, clock: &SimClock) -> (Runtime, Updater) {
    let nodes = vec![
        Probe::new("feed").boxed(),
        Probe::sink("sink", 10.0).boxed(),
    ];
    let (mut rt, updater) = sim_runtime(plan, nodes, clock, None);
    rt.start_nodes().await.unwrap();
    (rt, updater)
}

/// `feed -> sink`.
fn feed_sink() -> RunPlan {
    plan(&["feed", "sink"], &[("feed", "sink")])
}

/// Tick by hand from tick `from` to `to` (exclusive), 0.1 s apart, as the show does at 10 Hz.
async fn ticks(rt: &mut Runtime, clock: &SimClock, from: u64, to: u64) {
    for n in from..to {
        let t = n as f64 * 0.1;
        clock.set(t);
        rt.tick(&TickContext::new(n, t, 0.0, t), &["sink"]).await;
    }
}

const STOP: ClockCommand = ClockCommand::Stop { seconds: 0.0 };

fn set_rate(rate: f64) -> ClockCommand {
    ClockCommand::SetRate { rate, seconds: 0.0 }
}

#[tokio::test]
async fn test_the_reads_name_every_clock_with_its_parent_plan_rate_and_tick_time() {
    let (plan, a) = feed_sink().with_clock("a", None, 0.5);
    let (plan, _) = plan.with_clock("a/b", Some(a), 2.0);
    let clock = SimClock::new();
    let (mut rt, _updater) = started(plan, &clock).await;
    ticks(&mut rt, &clock, 0, 11).await;
    let reads = rt.handle().clocks();
    assert_eq!(names(&reads), ["", "a", "a/b"]);
    // The last table went out at the tick at 1.0 s (every 0.1 s of ticks)
    assert!(approx(reads.at, 1.0), "{reads:?}");
    let (show, a, b) = (read(&reads, ""), read(&reads, "a"), read(&reads, "a/b"));
    assert_eq!(
        (show.parent.as_deref(), a.parent.as_deref()),
        (None, Some(""))
    );
    assert_eq!(b.parent.as_deref(), Some("a"));
    assert_eq!((a.plan_rate, b.plan_rate), (0.5, 2.0));
    assert_eq!((a.rate, b.rate), (0.5, 2.0));
    assert!(approx(b.wall_rate, 1.0) && approx(a.wall_rate, 0.5));
    assert!(
        approx(a.show_time, 0.5) && approx(b.show_time, 1.0),
        "{reads:?}"
    );
    assert!(!a.commanded && !a.live);
    rt.stop_nodes().await;
}

/// Only the show knows the time of a clock under a live one: the reads carry it.
#[tokio::test]
async fn test_a_clock_under_a_live_clock_reads_its_time() {
    let (plan, live) = feed_sink().with_clock("live", None, 1.0);
    let (mut plan, _) = plan.with_clock("live/inner", Some(live), 1.0);
    plan.clock_inputs.push(ClockInput {
        clock: live,
        node: "feed".into(),
        port: "out".into(),
    });
    let clock = SimClock::new();
    let (mut rt, _updater) = started(plan, &clock).await;
    let mut changes = rt.handle().clock_changes();
    ticks(&mut rt, &clock, 0, 21).await;
    let reads = rt.handle().clocks();
    let (live, inner) = (read(&reads, "live"), read(&reads, "live/inner"));
    assert!(live.live && !inner.live);
    // `feed` writes its pull count, read as the live clock's rate from the next tick on
    assert!(live.rate > 10.0, "{reads:?}");
    assert!(live.show_time > 10.0, "{reads:?}");
    assert!(approx(inner.show_time, live.show_time), "{reads:?}");
    assert!(approx(inner.wall_rate, live.wall_rate) && inner.rate == 1.0);
    // A live clock moves on its own: the watch bumps with every table, for as long as it
    // follows its input
    let bumped = bumps(&mut rt, &clock, &mut changes, 21, 41).await;
    assert!(bumped.len() >= 15, "{bumped:?}");
    assert!(bumped.iter().any(|&n| n >= 38), "{bumped:?}");
    rt.stop_nodes().await;
}

/// Tick by hand from tick `from` to `to` (exclusive), as [`ticks`], and return the ticks
/// after which the clock watch had bumped.
async fn bumps(
    rt: &mut Runtime,
    clock: &SimClock,
    changes: &mut tokio::sync::watch::Receiver<u64>,
    from: u64,
    to: u64,
) -> Vec<u64> {
    changes.borrow_and_update();
    let mut bumped = Vec::new();
    for n in from..to {
        ticks(rt, clock, n, n + 1).await;
        if changes.has_changed().unwrap() {
            changes.borrow_and_update();
            bumped.push(n);
        }
    }
    bumped
}

/// An eased command bumps the watch with each table the show publishes while it eases, and
/// with the first table after its end; then the watch stays still. Never more than one bump
/// per table: at most the ease's length over the statistics interval, plus the command's
/// and the end's.
#[tokio::test]
async fn test_an_ease_bumps_the_watch_with_each_table_until_the_first_after_its_end() {
    let (plan, _) = feed_sink().with_clock("a", None, 1.0);
    let clock = SimClock::new();
    let (mut rt, _updater) = started(plan, &clock).await;
    let mut changes = rt.handle().clock_changes();
    // The first table is news; after it nothing moves, so nothing bumps
    ticks(&mut rt, &clock, 0, 1).await;
    let idle = bumps(&mut rt, &clock, &mut changes, 1, 10).await;
    assert_eq!(idle, [] as [u64; 0], "nothing moves: no bump");
    // At 1.0 s (tick 10), over 1 s: the ease ends at tick 20
    clock.set(1.0);
    rt.clock_command(
        "a",
        ClockCommand::SetRate {
            rate: 3.0,
            seconds: 1.0,
        },
    )
    .unwrap();
    assert!(changes.has_changed().unwrap(), "the command bumps it");
    let bumped = bumps(&mut rt, &clock, &mut changes, 10, 40).await;
    // A table goes out every 0.1 s of ticks, give or take a rounding that skips one
    let during = bumped.iter().filter(|&&n| n < 20).count();
    assert!(
        during >= 6,
        "a bump with each table of the ease: {bumped:?}"
    );
    let last = *bumped.last().unwrap();
    assert!(
        (20..=21).contains(&last),
        "the first table after the end bumps, then nothing: {bumped:?}"
    );
    assert!(
        bumped.len() <= 12,
        "no more than one bump a table: {bumped:?}"
    );
    assert_eq!(read(&rt.handle().clocks(), "a").rate, 3.0);
    rt.stop_nodes().await;
}

/// The clock watch's sender is the runtime's: a subscriber's wait ends when it is dropped,
/// though a handle (which subscribers hold) lives on.
#[tokio::test]
async fn test_the_clock_watch_closes_when_the_runtime_is_dropped() {
    let clock = SimClock::new();
    let (mut rt, _updater) = started(feed_sink(), &clock).await;
    let handle = rt.handle();
    let mut changes = handle.clock_changes();
    rt.stop_nodes().await;
    drop(rt);
    assert!(changes.changed().await.is_err());
    drop(handle);
}

/// A clock under a paused parent reports its own rate, never its wall rate over its parent's.
#[tokio::test]
async fn test_a_clock_under_a_paused_parent_reports_its_own_rate() {
    let (plan, a) = feed_sink().with_clock("a", None, 1.0);
    let (plan, _) = plan.with_clock("a/b", Some(a), 0.5);
    let clock = SimClock::new();
    let (mut rt, _updater) = started(plan, &clock).await;
    ticks(&mut rt, &clock, 0, 5).await;
    rt.clock_command("a", STOP).unwrap();
    ticks(&mut rt, &clock, 5, 10).await;
    rt.clock_command("a/b", set_rate(2.0)).unwrap();
    ticks(&mut rt, &clock, 10, 15).await;
    let reads = rt.handle().clocks();
    let (a, b) = (read(&reads, "a"), read(&reads, "a/b"));
    assert_eq!((a.rate, a.wall_rate), (0.0, 0.0), "{reads:?}");
    assert_eq!(b.rate, 2.0, "{reads:?}");
    assert_eq!(b.wall_rate, 0.0);
    assert!(a.commanded && b.commanded);
    rt.stop_nodes().await;
}

/// An update that adds a clock and one that removes it: the reads follow at once, each
/// table joined with the names of its own clocks.
#[tokio::test]
async fn test_reads_across_updates_that_change_the_clock_count() {
    let (one, _) = feed_sink().with_clock("a", None, 0.5);
    let (two, a) = feed_sink().with_clock("a", None, 0.5);
    let (two, _) = two.with_clock("a/b", Some(a), 3.0);
    let clock = SimClock::new();
    let (mut rt, mut updater) = started(one.clone(), &clock).await;
    let mut changes = rt.handle().clock_changes();
    ticks(&mut rt, &clock, 0, 5).await;
    changes.borrow_and_update();
    updater
        .update_now(&mut rt, PlanUpdate::new(two))
        .await
        .unwrap();
    assert!(
        changes.has_changed().unwrap(),
        "an update's clocks bump the watch"
    );
    let reads = rt.handle().clocks();
    assert_eq!(names(&reads), ["", "a", "a/b"]);
    let b = read(&reads, "a/b");
    assert_eq!(
        (b.parent.as_deref(), b.plan_rate, b.rate),
        (Some("a"), 3.0, 3.0)
    );
    // Added at its parent's time then
    assert!(
        approx(b.show_time, read(&reads, "a").show_time),
        "{reads:?}"
    );
    ticks(&mut rt, &clock, 5, 10).await;
    updater
        .update_now(&mut rt, PlanUpdate::new(one))
        .await
        .unwrap();
    assert_eq!(names(&rt.handle().clocks()), ["", "a"]);
    ticks(&mut rt, &clock, 10, 12).await;
    assert_eq!(names(&rt.handle().clocks()), ["", "a"]);
    rt.stop_nodes().await;
}

/// A command through one handle bumps every watch, and every handle reads it.
#[tokio::test]
async fn test_a_command_is_seen_by_a_second_reader() {
    let (plan, _) = feed_sink().with_clock("a", None, 1.0);
    let clock = SimClock::new();
    let (mut rt, _updater) = started(plan, &clock).await;
    let (one, two) = (rt.handle(), rt.handle());
    let (mut first, mut second) = (one.clock_changes(), two.clock_changes());
    ticks(&mut rt, &clock, 0, 3).await;
    first.borrow_and_update();
    second.borrow_and_update();
    one.clock("a", set_rate(2.0)).unwrap();
    rt.apply_clock_commands();
    assert!(first.has_changed().unwrap() && second.has_changed().unwrap());
    assert!(read(&two.clocks(), "a").commanded);
    // The new rate shows in the next table; the ease's end bumps once more
    second.borrow_and_update();
    ticks(&mut rt, &clock, 3, 5).await;
    assert!(second.has_changed().unwrap());
    let reads = two.clocks();
    assert_eq!(read(&reads, "a").rate, 2.0);
    // Nothing moves any more: the watch stays still
    ticks(&mut rt, &clock, 5, 8).await;
    second.borrow_and_update();
    ticks(&mut rt, &clock, 8, 12).await;
    assert!(!second.has_changed().unwrap());
    rt.stop_nodes().await;
}

#[tokio::test]
async fn test_a_start_back_to_the_plan_rate_ends_the_command() {
    let (plan, _) = feed_sink().with_clock("a", None, 0.5);
    let clock = SimClock::new();
    let (mut rt, _updater) = started(plan, &clock).await;
    let handle = rt.handle();
    ticks(&mut rt, &clock, 0, 2).await;
    rt.clock_command("a", STOP).unwrap();
    assert!(read(&handle.clocks(), "a").commanded);
    rt.clock_command("a", ClockCommand::Start { seconds: 0.0 })
        .unwrap();
    assert!(!read(&handle.clocks(), "a").commanded);
    // A rate the plan says is no command either
    rt.clock_command("a", set_rate(0.5)).unwrap();
    assert!(!read(&handle.clocks(), "a").commanded);
    rt.stop_nodes().await;
}

/// A plan update that edits a clock's config rate ends the command on it; one that keeps
/// the rate keeps the command.
#[tokio::test]
async fn test_a_rate_edit_ends_the_command() {
    let (half, _) = feed_sink().with_clock("a", None, 0.5);
    let (half_b, _) = half.clone().with_clock("b", None, 1.0);
    let (quarter, _) = feed_sink().with_clock("a", None, 0.25);
    let (quarter, _) = quarter.with_clock("b", None, 1.0);
    let clock = SimClock::new();
    let (mut rt, mut updater) = started(half, &clock).await;
    ticks(&mut rt, &clock, 0, 2).await;
    rt.clock_command("a", set_rate(2.0)).unwrap();
    updater
        .update_now(&mut rt, PlanUpdate::new(half_b))
        .await
        .unwrap();
    assert!(
        read(&rt.handle().clocks(), "a").commanded,
        "the rate is unchanged"
    );
    rt.clock_command("b", STOP).unwrap();
    updater
        .update_now(&mut rt, PlanUpdate::new(quarter))
        .await
        .unwrap();
    ticks(&mut rt, &clock, 2, 4).await;
    let reads = rt.handle().clocks();
    let (a, b) = (read(&reads, "a"), read(&reads, "b"));
    assert!(!a.commanded, "{reads:?}");
    assert_eq!((a.plan_rate, a.rate), (0.25, 0.25));
    assert!(b.commanded, "b's rate was not edited");
    rt.stop_nodes().await;
}

/// A clock an update removes takes its command with it: added again, it runs at its plan.
#[tokio::test]
async fn test_a_clocks_removal_ends_the_command() {
    let (with_a, _) = feed_sink().with_clock("a", None, 1.0);
    let clock = SimClock::new();
    let (mut rt, mut updater) = started(with_a.clone(), &clock).await;
    ticks(&mut rt, &clock, 0, 2).await;
    rt.clock_command("a", STOP).unwrap();
    updater
        .update_now(&mut rt, PlanUpdate::new(feed_sink()))
        .await
        .unwrap();
    assert_eq!(names(&rt.handle().clocks()), [""]);
    updater
        .update_now(&mut rt, PlanUpdate::new(with_a))
        .await
        .unwrap();
    ticks(&mut rt, &clock, 2, 4).await;
    let reads = rt.handle().clocks();
    let a = read(&reads, "a");
    assert!(!a.commanded && a.rate == 1.0, "{reads:?}");
    rt.stop_nodes().await;
}

#[tokio::test]
async fn test_a_command_for_an_unknown_clock_or_not_a_number_is_refused_at_once() {
    let (mut plan, a) = feed_sink().with_clock("a", None, 1.0);
    plan.clock_inputs.push(ClockInput {
        clock: a,
        node: "feed".into(),
        port: "out".into(),
    });
    let clock = SimClock::new();
    let (mut rt, _updater) = started(plan, &clock).await;
    let handle = rt.handle();
    let mut changes = handle.clock_changes();
    changes.borrow_and_update();
    assert_eq!(
        handle.clock("nope", STOP),
        Err(ClockError::NoSuchClock("nope".into()))
    );
    assert_eq!(
        handle.clock("a", set_rate(f64::NAN)),
        Err(ClockError::Command("a".into()))
    );
    rt.apply_clock_commands();
    assert!(!changes.has_changed().unwrap(), "nothing was sent");
    // A live clock takes commands as any other (they wait for its input to go absent)
    assert_eq!(handle.clock("a", STOP), Ok(()));
    assert_eq!(handle.clock("", STOP), Ok(()));
    rt.apply_clock_commands();
    assert!(changes.has_changed().unwrap());
    rt.stop_nodes().await;
}
