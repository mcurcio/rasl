//! Reload on change: a config edit becomes the plan update the runtime applies, with the
//! config's `runtime { transition }` (a kept sink whose input changes crossfades).

use std::sync::{Arc, Mutex};

use rasl_app::engine::Engine;
use rasl_app::reload::{needs_restart, plan_update, ReloadRefused};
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
    let update = plan_update(&old.plan, &mut new).unwrap().expect("a change");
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
    assert!(plan_update(&old.plan, &mut same).unwrap().is_none());
    // A removed node
    let mut fewer = load(
        "fewer",
        &config(
            "    node literal c matrix [[5.0]];\n    node ConsoleSink out { fps 10; connect a; }",
            "0s",
        ),
    );
    let update = plan_update(&old.plan, &mut fewer).unwrap().unwrap();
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
    let update = plan_update(&running, &mut new).unwrap().unwrap();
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
    let update = plan_update(&old.plan, &mut new).unwrap().unwrap();
    assert_eq!(ids(&update.added), ["out"]);
    assert_eq!(ids(&update.restarted), ["u"]);
    // and back: losing its last reader restarts it too
    let mut back = load("wiring-back", &config(&format!("    {universe}"), "0s"));
    let update = plan_update(&new.plan, &mut back).unwrap().unwrap();
    assert_eq!(ids(&update.removed), ["out"]);
    assert_eq!(ids(&update.restarted), ["u"]);
}

fn clocked(rate_a: &str, wave_clock: &str) -> String {
    format!(
        "graph {{\n    clock one {{ rate {rate_a}; {a} }}\n    clock two {{ rate 0.5; {b} }}\n    \
         node ConsoleSink out {{ fps 10; connect w; }}\n}}\n",
        a = if wave_clock == "one" {
            "node Waveform w;"
        } else {
            ""
        },
        b = if wave_clock == "two" {
            "node Waveform w;"
        } else {
            ""
        },
    )
}

/// A node moved from one kept clock to another restarts there, and the runtime takes it.
#[tokio::test]
async fn a_node_moved_to_another_clock_restarts_and_the_runtime_takes_the_update() {
    let old = load("move-old", &clocked("1", "one"));
    let running = old.plan.clone();
    let clock = SimClock::new();
    let mut runtime = old
        .into_runtime(Some(Arc::new(clock.clone())), ShowMode::Inline)
        .unwrap();
    runtime.start_nodes().await.unwrap();
    let mut new = load("move-new", &clocked("1", "two"));
    let update = plan_update(&running, &mut new).unwrap().unwrap();
    assert_eq!(ids(&update.restarted), ["w"]);
    runtime.apply_update(update).await.unwrap();
    runtime.stop_nodes().await;
}

/// A reload that changes only a clock is refused, not taken as "no change" (which would
/// leave every later reload refused by the runtime).
#[test]
fn a_reload_that_changes_a_clock_is_refused() {
    let old = load("rate-old", &clocked("1", "one"));
    let mut new = load("rate-new", &clocked("2", "one"));
    let Err(ReloadRefused(why)) = plan_update(&old.plan, &mut new) else {
        panic!("a clock change was not refused");
    };
    assert!(why.contains("show clocks"), "{why}");
    assert!(why.contains("clock one: rate 1 to 2"), "{why}");
    assert!(
        why.contains("none of this save's edits were applied"),
        "{why}"
    );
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
    let update = plan_update(&running, &mut new).unwrap().unwrap();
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
