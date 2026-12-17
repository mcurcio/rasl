//! Reload on change: a config edit becomes the plan update the runtime applies, with the
//! config's `runtime { transition }` (a kept sink whose input changes crossfades).

use std::sync::{Arc, Mutex};

use rasl_app::engine::Engine;
use rasl_app::reload::{needs_restart, plan_update};
use rasl_runtime::{ShowMode, SimClock};

type Seen = Arc<Mutex<Vec<f32>>>;

struct Recorder(Seen);

impl rasl_runtime::TickObserver for Recorder {
    fn published(&mut self, _: &str, _: &str, _: &rasl_signal::Frame) {}
    fn input(&mut self, node: &str, _: &str, frame: &rasl_signal::Frame) {
        if node == "out" {
            let m = frame.payload().as_matrix().unwrap();
            self.0.lock().unwrap().push(m.data()[[0, 0]]);
        }
    }
    fn failed(&mut self, node: &str, error: &rasl_graph::NodeError) {
        panic!("{node} failed: {error}");
    }
}

fn config(body: &str, transition: &str) -> String {
    format!(
        "runtime {{ transition {transition}; }}\ngraph {{\n    node literal a matrix [[1.0], [2.0]];\n    \
         node literal b matrix [[3.0], [4.0]];\n{body}\n}}\n"
    )
}

/// `text` loaded from a file of its own.
fn load(name: &str, text: &str) -> Engine {
    let dir = std::env::temp_dir().join(format!("rasl-reload-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("c.conf");
    std::fs::write(&path, text).unwrap();
    let engine = Engine::load(&path);
    std::fs::remove_dir_all(&dir).unwrap();
    engine.unwrap()
}

fn ids(list: &[Arc<str>]) -> Vec<&str> {
    list.iter().map(|s| &**s).collect()
}

#[test]
fn an_edit_is_sorted_into_added_removed_restarted_updated_and_rerouted() {
    let old = load(
        "old",
        &config(
            "    node literal c matrix [[5.0]];\n    node literal d matrix [[6.0]];\n    \
             node ConsoleSink out { fps 10; connect a; }",
            "0s",
        ),
    );
    // c changes its value, d its type, a new node e, the sink reads b
    let mut new = load(
        "new",
        &config(
            "    node literal c matrix [[7.0]];\n    node Waveform d;\n    \
             node literal e matrix [[8.0]];\n    node ConsoleSink out { fps 10; connect b; }",
            "2s",
        ),
    );
    let update = plan_update(&old.plan, &mut new).expect("a change");
    assert_eq!(ids(&update.added), ["e"]);
    assert!(update.removed.is_empty());
    assert_eq!(ids(&update.restarted), ["d"]);
    assert_eq!(
        update.updated.iter().map(|u| &*u.id).collect::<Vec<_>>(),
        ["c"]
    );
    assert_eq!(ids(&update.rerouted), ["out"]);
    assert_eq!(update.transition, 2.0);
    let mut objects: Vec<&str> = update.nodes.iter().map(|(id, _)| &**id).collect();
    objects.sort_unstable();
    assert_eq!(objects, ["d", "e"]);

    // The same config again changes nothing
    let mut same = load(
        "same",
        &config(
            "    node literal c matrix [[5.0]];\n    node literal d matrix [[6.0]];\n    \
             node ConsoleSink out { fps 10; connect a; }",
            "0s",
        ),
    );
    assert!(plan_update(&old.plan, &mut same).is_none());
    // A removed node
    let mut fewer = load(
        "fewer",
        &config(
            "    node literal c matrix [[5.0]];\n    node ConsoleSink out { fps 10; connect a; }",
            "0s",
        ),
    );
    let update = plan_update(&old.plan, &mut fewer).unwrap();
    assert_eq!(ids(&update.removed), ["d"]);
    drop(old);
}

#[tokio::test]
async fn a_reload_with_a_transition_crossfades_the_kept_sink() {
    let old = load(
        "fade-old",
        &config("    node ConsoleSink out { fps 10; connect a; }", "1s"),
    );
    let running = old.plan.clone();
    let clock = SimClock::new();
    let mut runtime = old
        .into_runtime(Some(Arc::new(clock.clone())), ShowMode::Inline)
        .unwrap();
    let seen: Seen = Arc::default();
    runtime.executor_mut().observer = Some(Box::new(Recorder(seen.clone())));
    runtime.start_nodes().await.unwrap();
    let tick = |n: u32| {
        let t = f64::from(n) * 0.1;
        clock.set(t);
        rasl_graph::TickContext::new(u64::from(n), t, 0.1, t)
    };
    for n in 0..5 {
        let t = tick(n);
        runtime.tick(&t, &["out"]).await;
    }
    let mut new = load(
        "fade-new",
        &config("    node ConsoleSink out { fps 10; connect b; }", "1s"),
    );
    let update = plan_update(&running, &mut new).unwrap();
    runtime.apply_update(update).await.unwrap();
    for n in 5..25 {
        let t = tick(n);
        runtime.tick(&t, &["out"]).await;
    }
    runtime.stop_nodes().await;
    let seen = seen.lock().unwrap();
    assert_eq!(seen.first(), Some(&1.0));
    assert_eq!(seen.last(), Some(&3.0));
    // Between the two looks for the second of the transition, not a cut
    let between = seen.iter().filter(|v| **v > 1.0 && **v < 3.0).count();
    assert!(between >= 5, "{seen:?}");
}

/// An sACN universe opens its receiver only when something reads it, so a reload that gives
/// it its first reader restarts it, though its own connect lines did not change (Python).
#[test]
fn a_node_that_restarts_on_wiring_change_restarts_when_another_node_connects_to_it() {
    let universe = "node SacnUniverse u { universe 1; channels 3; bind 127.0.0.1; port 5568; \
                    connect a dmx; }";
    let old = load("wiring-old", &config(&format!("    {universe}"), "0s"));
    let mut new = load(
        "wiring-new",
        &config(
            &format!("    {universe}\n    node ConsoleSink out {{ fps 1; connect u; }}"),
            "0s",
        ),
    );
    let update = plan_update(&old.plan, &mut new).unwrap();
    assert_eq!(ids(&update.added), ["out"]);
    assert_eq!(ids(&update.restarted), ["u"]);
    // and back: losing its last reader restarts it too
    let mut back = load("wiring-back", &config(&format!("    {universe}"), "0s"));
    let update = plan_update(&new.plan, &mut back).unwrap();
    assert_eq!(ids(&update.removed), ["out"]);
    assert_eq!(ids(&update.restarted), ["u"]);
}

fn clocked(rate_one: &str, wave_clock: &str) -> String {
    let wave = "node Waveform w; node Smooth s { connect w input; }";
    let (a, b, root) = match wave_clock {
        "one" => (wave, "", ""),
        "two" => ("", wave, ""),
        _ => ("", "", wave),
    };
    format!(
        "runtime {{ transition 1s; }}\ngraph {{\n    clock one {{ rate {rate_one}; {a} }}\n    \
         clock two {{ rate 0.5; {b} }}\n    {root}\n    node ConsoleSink out {{ fps 10; connect s; }}\n}}\n"
    )
}

/// A runtime on a simulated clock for `engine`, started, with its ticker: each call runs the
/// next tick (10 Hz).
async fn started(engine: Engine) -> (rasl_runtime::Runtime, SimClock) {
    let clock = SimClock::new();
    let mut runtime = engine
        .into_runtime(Some(Arc::new(clock.clone())), ShowMode::Inline)
        .unwrap();
    runtime.start_nodes().await.unwrap();
    (runtime, clock)
}

async fn tick(runtime: &mut rasl_runtime::Runtime, clock: &SimClock, n: u32) {
    let t = f64::from(n) * 0.1;
    clock.set(t);
    runtime
        .tick(
            &rasl_graph::TickContext::new(u64::from(n), t, 0.1, t),
            &["out"],
        )
        .await;
}

/// How many times node `id` has been pulled by the object now running it.
fn pulls(runtime: &rasl_runtime::Runtime, id: &str) -> u64 {
    runtime
        .monitor()
        .get_stats(id)
        .map_or(0, |s| s.success_count)
}

/// Decision 2 as Matt narrowed it (option C, and 2a for wall-clock state): wherever a moved
/// node's clock shows another time, a Waveform keeps running rebased on its new clock (its
/// phase carries on), and a Smooth, whose state follows only the wall clock, keeps running
/// as it is. The restart of other Stateful nodes is tested in rasl-runtime.
#[tokio::test]
async fn a_moved_waveform_and_smooth_keep_running_on_their_new_clock() {
    for (from, to) in [
        ("one", "two"),
        ("root", "one"),
        ("one", "root"),
        ("two", "root"),
    ] {
        let old = load(&format!("move-{from}-{to}-old"), &clocked("1", from));
        let running = old.plan.clone();
        let (mut runtime, clock) = started(old).await;
        for n in 0..5 {
            tick(&mut runtime, &clock, n).await;
        }
        let mut new = load(&format!("move-{from}-{to}-new"), &clocked("1", to));
        let update = plan_update(&running, &mut new).unwrap();
        // The reload leaves it to the runtime, which knows the clocks' times
        assert!(update.restarted.is_empty(), "{from} to {to}");
        runtime.apply_update(update).await.unwrap();
        tick(&mut runtime, &clock, 5).await;
        assert_eq!(
            pulls(&runtime, "w"),
            6,
            "{from} to {to}: the Waveform keeps running"
        );
        assert_eq!(
            pulls(&runtime, "s"),
            6,
            "{from} to {to}: the Smooth keeps running"
        );
        runtime.stop_nodes().await;
    }
}

/// Decisions 2 and 9: a config rate edit eases the kept clock over the transition from the
/// time it shows (no jump); a new clock starts at its parent's time.
#[tokio::test]
async fn a_clock_rate_edit_eases_from_the_time_shown_and_a_new_clock_starts_at_its_parent() {
    let old = load("rate-old", &clocked("1", "one"));
    let running = old.plan.clone();
    let (mut runtime, clock) = started(old).await;
    for n in 0..10 {
        tick(&mut runtime, &clock, n).await;
    }
    let before = runtime.clock_set();
    let one = rasl_graph::ClockId(1);
    let (s_before, rate_before) = before.at(one, 0.9);
    assert_eq!(rate_before, 1.0);
    let mut new = load(
        "rate-new",
        &clocked("2", "one").replace("clock two", "clock three { rate 1; }\n    clock two"),
    );
    let update = plan_update(&running, &mut new).unwrap();
    assert!(
        update.changes.iter().any(|c| c == "clock one rate 1 to 2"),
        "{:?}",
        update.changes
    );
    runtime.apply_update(update).await.unwrap();
    for n in 10..40 {
        tick(&mut runtime, &clock, n).await;
    }
    let after = runtime.clock_set();
    // Unchanged up to the edit, then eased (continuous rate) to 2 within the second
    let (s_at, _) = after.at(one, 0.9);
    assert!((s_at - s_before).abs() < 1e-9);
    let (_, rate_mid) = after.at(one, 1.4);
    assert!(rate_mid > 1.0 && rate_mid < 2.0, "{rate_mid}");
    assert!((after.at(one, 3.0).1 - 2.0).abs() < 1e-12);
    // The new clock (declared second) started at the root's time, at rate 1
    let three = rasl_graph::ClockId(2);
    let (s3, r3) = after.at(three, 3.0);
    assert!((s3 - 3.0).abs() < 1e-9 && r3 == 1.0, "{s3} {r3}");
    runtime.stop_nodes().await;
}

/// Decision 9: a clock command holds over a reload that leaves that clock's config rate
/// alone, and a reload that changes it ends the hold.
#[tokio::test]
async fn a_clock_command_holds_until_a_reload_changes_that_clocks_rate() {
    let old = load("hold-old", &clocked("1", "one"));
    let running = old.plan.clone();
    let (mut runtime, clock) = started(old).await;
    tick(&mut runtime, &clock, 0).await;
    runtime
        .clock_command("one", rasl_runtime::ClockCommand::Stop { seconds: 0.0 })
        .unwrap();
    let one = rasl_graph::ClockId(1);
    // An unrelated edit: the sink's rate
    let mut edit = load(
        "hold-edit",
        &clocked("1", "one").replace("fps 10", "fps 20"),
    );
    let update = plan_update(&running, &mut edit).unwrap();
    let running = edit.plan.clone();
    runtime.apply_update(update).await.unwrap();
    for n in 1..5 {
        tick(&mut runtime, &clock, n).await;
    }
    assert_eq!(runtime.clock_set().at(one, 0.4).1, 0.0, "still stopped");
    let mut rate = load(
        "hold-rate",
        &clocked("3", "one").replace("fps 10", "fps 20"),
    );
    let update = plan_update(&running, &mut rate).unwrap();
    runtime.apply_update(update).await.unwrap();
    for n in 5..30 {
        tick(&mut runtime, &clock, n).await;
    }
    assert!((runtime.clock_set().at(one, 2.9).1 - 3.0).abs() < 1e-12);
    runtime.stop_nodes().await;
}

/// Settings that apply only at the next start are reported, `transition` is not.
#[test]
fn ui_and_runtime_settings_but_transition_need_a_restart() {
    let old = load("settings-old", &config("", "0s"));
    let new = load(
        "settings-new",
        &format!("ui {{ port 9000; }}\n{}", config("", "2s")),
    );
    let ignored = needs_restart((&old.ui, &old.runtime), (&new.ui, &new.runtime));
    assert!(ignored.contains(&"changed ui".to_owned()), "{ignored:?}");
    assert!(
        ignored.contains(&"changed ui port".to_owned()),
        "{ignored:?}"
    );
    assert!(
        !ignored.iter().any(|c| c.contains("transition")),
        "{ignored:?}"
    );
    assert!(needs_restart((&old.ui, &old.runtime), (&old.ui, &old.runtime)).is_empty());
}

/// A setting a node takes in place but cannot ease (Math's `operation`) steps its output,
/// so with a transition the sink below crossfades instead of cutting.
#[tokio::test]
async fn a_stepped_setting_taken_in_place_crossfades_the_sink_below() {
    let body = |op: &str| {
        format!(
            "    node Math x {{ operation {op}; constant_b 1; clamp false; connect a a; }}\n    \
             node ConsoleSink out {{ fps 10; connect x; }}"
        )
    };
    let old = load("step-old", &config(&body("add"), "1s"));
    let running = old.plan.clone();
    let clock = SimClock::new();
    let mut runtime = old
        .into_runtime(Some(Arc::new(clock.clone())), ShowMode::Inline)
        .unwrap();
    let seen: Seen = Arc::default();
    runtime.executor_mut().observer = Some(Box::new(Recorder(seen.clone())));
    runtime.start_nodes().await.unwrap();
    let tick = |n: u32| {
        let t = f64::from(n) * 0.1;
        clock.set(t);
        rasl_graph::TickContext::new(u64::from(n), t, 0.1, t)
    };
    for n in 0..5 {
        runtime.tick(&tick(n), &["out"]).await;
    }
    let mut new = load("step-new", &config(&body("multiply"), "1s"));
    let update = plan_update(&running, &mut new).unwrap();
    assert_eq!(update.updated.len(), 1, "taken as new settings");
    runtime.apply_update(update).await.unwrap();
    for n in 5..25 {
        runtime.tick(&tick(n), &["out"]).await;
    }
    runtime.stop_nodes().await;
    let seen = seen.lock().unwrap();
    assert_eq!(seen.first(), Some(&2.0));
    assert_eq!(seen.last(), Some(&1.0));
    let between = seen.iter().filter(|v| **v > 1.0 && **v < 2.0).count();
    assert!(between >= 5, "{seen:?}");
}

/// Records the first value Waveform `w` publishes, per pull.
struct WaveValues(Arc<Mutex<Vec<f32>>>);

impl rasl_runtime::TickObserver for WaveValues {
    fn published(&mut self, node: &str, port: &str, frame: &rasl_signal::Frame) {
        if node == "w" && port == "out" {
            let m = frame.payload().as_matrix().unwrap();
            self.0.lock().unwrap().push(m.data()[[0, 0]]);
        }
    }
    fn input(&mut self, _: &str, _: &str, _: &rasl_signal::Frame) {}
    fn failed(&mut self, _: &str, _: &rasl_graph::NodeError) {}
}

/// Option C through a reload: a Waveform moved from a clock at rate 1 to one at 0.5 carries
/// its phase on (no jump back to the new clock's `f · s`), then runs at the new clock's rate.
#[tokio::test]
async fn a_waveform_moved_to_a_slower_clock_carries_its_phase_on() {
    let conf = |on: &str| {
        let wave = "node Waveform w { shape sawtooth; frequency_hz 0.1; }";
        let (one, two) = if on == "one" { (wave, "") } else { ("", wave) };
        format!(
            "graph {{\n    clock one {{ rate 1; {one} }}\n    clock two {{ rate 0.5; {two} }}\n    \
             node ConsoleSink out {{ fps 10; connect w; }}\n}}\n"
        )
    };
    let old = load("wave-carry-old", &conf("one"));
    let running = old.plan.clone();
    let (mut runtime, clock) = started(old).await;
    let values = Arc::new(Mutex::new(Vec::new()));
    runtime.executor_mut().observer = Some(Box::new(WaveValues(Arc::clone(&values))));
    for n in 0..5 {
        tick(&mut runtime, &clock, n).await;
    }
    let mut new = load("wave-carry-new", &conf("two"));
    let update = plan_update(&running, &mut new).unwrap();
    runtime.apply_update(update).await.unwrap();
    for n in 5..8 {
        tick(&mut runtime, &clock, n).await;
    }
    runtime.stop_nodes().await;
    let values = values.lock().unwrap();
    // 0.1 Hz on clock one: 0.1 · t. Swapped after the tick at 0.4 s, where one showed 0.4
    // and two 0.2: from there it adds 0.1 · (two's time − 0.2), half as fast
    let expected = [0.0, 0.01, 0.02, 0.03, 0.04, 0.045, 0.05, 0.055];
    assert_eq!(values.len(), expected.len(), "{values:?}");
    for (got, want) in values.iter().zip(expected) {
        assert!((f64::from(*got) - want).abs() < 1e-6, "{values:?}");
    }
}
