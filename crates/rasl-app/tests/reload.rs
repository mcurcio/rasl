//! Reload on change: a config edit becomes the plan update the runtime applies, with the
//! config's `runtime { transition }` (a kept sink whose input changes crossfades).

use std::sync::{Arc, Mutex};

use rasl_app::engine::Engine;
use rasl_config::reload::plan_update;
use rasl_config::settings::needs_restart;
use rasl_runtime::{Generation, ShowMode, SimClock};

type Seen = Arc<Mutex<Vec<f32>>>;

struct Recorder(Seen);

impl rasl_runtime::TickObserver for Recorder {
    fn published(&mut self, _: &str, _: &str, _: &rasl_signal::Frame) {}
    fn input(&mut self, node: &str, _: &str, frame: &rasl_signal::Frame) {
        if node == "out" || node == "show/out" {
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
    let update = plan_update(&old.plan, new.next_plan()).expect("a change");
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
    assert!(plan_update(&old.plan, same.next_plan()).is_none());
    // A removed node
    let mut fewer = load(
        "fewer",
        &config(
            "    node literal c matrix [[5.0]];\n    node ConsoleSink out { fps 10; connect a; }",
            "0s",
        ),
    );
    let update = plan_update(&old.plan, fewer.next_plan()).unwrap();
    assert_eq!(ids(&update.removed), ["d"]);
    drop(old);
}

/// A node of a graph type, its input fed by `source`, in a config of its own.
fn tinted(name: &str, source: &str, scale: &str) -> Engine {
    let body = format!(
        "    node Tint tint {{ connect {source} x; }}\n    \
         node ConsoleSink out {{ fps 10; connect tint; }}"
    );
    let tint = format!(
        "graph Tint {{\n    input x;\n    \
         node Math scaled {{ operation multiply; constant_b {scale}; connect x a; }}\n    \
         output out scaled;\n}}\n"
    );
    load(name, &format!("{tint}{}", config(&body, "0s")))
}

#[test]
fn a_reload_keeps_the_inputs_of_a_graph_types_node() {
    let old = tinted("tint-old", "a", "2");
    // Nothing changed: no update at all
    assert!(plan_update(&old.plan, tinted("tint-same", "a", "2").next_plan()).is_none());
    // A setting inside it changed: that node alone
    let update = plan_update(&old.plan, tinted("tint-set", "a", "3").next_plan()).unwrap();
    assert_eq!(update.changes, ["changed settings of node \"tint/scaled\""]);
    assert!(update.nodes.is_empty());
    // Another node feeds it: its input restarts, dropping the old feed's last frame
    let update = plan_update(&old.plan, tinted("tint-fed", "b", "2").next_plan()).unwrap();
    assert_eq!(update.changes, ["restarted node \"tint/x\""]);
    // A plain node in its place: its input goes with it
    let plain = |name: &str, node: &str| {
        let body = format!("    {node}\n    node ConsoleSink out {{ fps 10; connect a; }}");
        load(name, &config(&body, "0s"))
    };
    let mut gone = plain("tint-gone", "node literal tint matrix [[1.0]];");
    let update = plan_update(&old.plan, gone.next_plan()).unwrap();
    assert_eq!(ids(&update.removed), ["tint/x", "tint/scaled"]);
}

#[tokio::test]
async fn a_rewired_graph_input_drops_its_old_feeds_last_frame() {
    // The sink sits inside the graph type; a universe that hears nothing has no frame
    let show = |name: &str, source: &str| {
        let body = format!(
            "    node SacnUniverse silent {{ universe 999; channels 1; bind 127.0.0.1; port 15968; }}\n    \
             node Show show {{ connect {source} x; }}"
        );
        let graph =
            "graph Show {\n    input x;\n    node ConsoleSink out { fps 10; connect x; }\n}\n";
        load(name, &format!("{graph}{}", config(&body, "0s")))
    };
    let old = show("silent-old", "a");
    let running = old.plan.clone();
    let clock = SimClock::new();
    let (mut runtime, mut updater) = old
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
    runtime.tick(&tick(0), &["show/out"]).await;
    assert_eq!(*seen.lock().unwrap(), [1.0]);
    let update = plan_update(&running, show("silent-new", "silent").next_plan()).unwrap();
    updater.update_now(&mut runtime, update).await.unwrap();
    runtime.tick(&tick(1), &["show/out"]).await;
    runtime.stop_nodes().await;
    assert_eq!(
        *seen.lock().unwrap(),
        [1.0],
        "the old feed's frame came again"
    );
}

#[tokio::test]
async fn a_reload_with_a_transition_crossfades_the_kept_sink() {
    let old = load(
        "fade-old",
        &config("    node ConsoleSink out { fps 10; connect a; }", "1s"),
    );
    let running = old.plan.clone();
    let clock = SimClock::new();
    let (mut runtime, mut updater) = old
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
    let update = plan_update(&running, new.next_plan()).unwrap();
    updater.update_now(&mut runtime, update).await.unwrap();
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

/// The runtime's report: a continuous setting (a waveform's frequency) is taken in place
/// and reported so; the same node given another type is rebuilt, reported restarted and
/// never also in place. Each update the show takes gets the next generation.
#[tokio::test]
async fn the_report_says_in_place_for_a_continuous_setting_and_restarted_for_a_type_change() {
    let body =
        |w: &str| format!("    node {w};\n    node ConsoleSink out {{ fps 10; connect w; }}");
    let old = load(
        "report-old",
        &config(&body("Waveform w { frequency_hz 1.0; }"), "1s"),
    );
    let running = old.plan.clone();
    let (mut runtime, mut updater) = old
        .into_runtime(Some(Arc::new(SimClock::new())), ShowMode::Inline)
        .unwrap();
    runtime.start_nodes().await.unwrap();

    let mut faster = load(
        "report-faster",
        &config(&body("Waveform w { frequency_hz 2.0; }"), "1s"),
    );
    let update = plan_update(&running, faster.next_plan()).unwrap();
    let report = updater.update_now(&mut runtime, update).await.unwrap();
    assert_eq!(report.generation, Generation(1));
    assert_eq!(ids(&report.summary.updated_in_place), ["w"]);
    assert!(report.summary.restarted.is_empty());
    assert_eq!(report.summary.fade_seconds, 1.0);

    let mut other = load(
        "report-other",
        &config(&body("literal w matrix [[0.5]]"), "1s"),
    );
    let update = plan_update(&faster.plan, other.next_plan()).unwrap();
    let report = updater.update_now(&mut runtime, update).await.unwrap();
    assert_eq!(report.generation, Generation(2));
    assert_eq!(ids(&report.summary.restarted), ["w"]);
    assert!(report.summary.updated_in_place.is_empty());
    runtime.stop_nodes().await;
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
    let update = plan_update(&old.plan, new.next_plan()).unwrap();
    assert_eq!(ids(&update.added), ["out"]);
    assert_eq!(ids(&update.restarted), ["u"]);
    // and back: losing its last reader restarts it too
    let mut back = load("wiring-back", &config(&format!("    {universe}"), "0s"));
    let update = plan_update(&new.plan, back.next_plan()).unwrap();
    assert_eq!(ids(&update.removed), ["out"]);
    assert_eq!(ids(&update.restarted), ["u"]);
}

/// A show holding the nested graph `one` (a Drift: a Waveform and a Smooth) at `rate_one`,
/// with `extra` written after it, and a sink reading it.
fn clocked(rate_one: &str, extra: &str) -> String {
    format!(
        "runtime {{ transition 1s; }}\n\
         graph Drift {{\n    node Waveform w;\n    node Smooth s {{ connect w input; }}\n    \
         output out s;\n}}\n\
         graph {{\n    node Drift one {{ clock {{ rate {rate_one}; }} }}\n    {extra}\n    \
         node ConsoleSink out {{ fps 10; connect one; }}\n}}\n"
    )
}

/// A runtime on a simulated clock for `engine`, started, with its ticker: each call runs the
/// next tick (10 Hz).
async fn started(engine: Engine) -> (rasl_runtime::Runtime, rasl_runtime::Updater, SimClock) {
    let clock = SimClock::new();
    let (mut runtime, updater) = engine
        .into_runtime(Some(Arc::new(clock.clone())), ShowMode::Inline)
        .unwrap();
    runtime.start_nodes().await.unwrap();
    (runtime, updater, clock)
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

/// Decisions 2 and 9: a config rate edit eases the kept graph's clock over the transition
/// from the time it shows (no jump); a new graph's clock at rate 1 inherits its outer
/// graph's time from the moment it is added.
#[tokio::test]
async fn a_clock_rate_edit_eases_from_the_time_shown_and_a_new_clock_starts_at_its_parent() {
    let old = load("rate-old", &clocked("1", ""));
    let running = old.plan.clone();
    let (mut runtime, mut updater, clock) = started(old).await;
    for n in 0..10 {
        tick(&mut runtime, &clock, n).await;
    }
    let before = runtime.clock_set();
    // The show's clock is the first, `one`'s the next
    let one = rasl_graph::ClockId(2);
    let shown_before = before.at(one, 0.9).unwrap();
    assert_eq!(shown_before, rasl_signal::timewarp::ClockTime::root(0.9));
    let mut new = load(
        "rate-new",
        &clocked("2", "node Drift three { clock { rate 1; } }"),
    );
    let update = plan_update(&running, new.next_plan()).unwrap();
    assert!(
        update.changes.iter().any(|c| c == "clock one rate 1 to 2"),
        "{:?}",
        update.changes
    );
    updater.update_now(&mut runtime, update).await.unwrap();
    for n in 10..40 {
        tick(&mut runtime, &clock, n).await;
    }
    let after = runtime.clock_set();
    // Unchanged up to the edit, then eased (continuous rate) to 2 within the second
    assert!((after.at(one, 0.9).unwrap().s - shown_before.s).abs() < 1e-9);
    let rate_mid = after.at(one, 1.4).unwrap().rate;
    assert!(rate_mid > 1.0 && rate_mid < 2.0, "{rate_mid}");
    assert!((after.at(one, 3.0).unwrap().rate - 2.0).abs() < 1e-12);
    // The new graph's clock (the third) shows the show's time, at rate 1, bit for bit
    let three = rasl_graph::ClockId(3);
    let shown = after.at(three, 3.0).unwrap();
    assert_eq!(shown, rasl_signal::timewarp::ClockTime::root(3.0));
    runtime.stop_nodes().await;
}

/// Decision 9: a clock command holds over a reload that leaves that graph's config rate
/// alone, and a reload that changes it ends the hold.
#[tokio::test]
async fn a_clock_command_holds_until_a_reload_changes_that_clocks_rate() {
    let old = load("hold-old", &clocked("1", ""));
    let running = old.plan.clone();
    let (mut runtime, mut updater, clock) = started(old).await;
    tick(&mut runtime, &clock, 0).await;
    runtime
        .clock_command("one", rasl_runtime::ClockCommand::Stop { seconds: 0.0 })
        .unwrap();
    let one = rasl_graph::ClockId(2);
    // An unrelated edit: the sink's rate
    let mut edit = load("hold-edit", &clocked("1", "").replace("fps 10", "fps 20"));
    let update = plan_update(&running, edit.next_plan()).unwrap();
    let running = edit.plan.clone();
    updater.update_now(&mut runtime, update).await.unwrap();
    for n in 1..5 {
        tick(&mut runtime, &clock, n).await;
    }
    let stopped = runtime.clock_set().at(one, 0.4).unwrap();
    assert_eq!(stopped.rate, 0.0, "still stopped");
    let mut rate = load("hold-rate", &clocked("3", "").replace("fps 10", "fps 20"));
    let update = plan_update(&running, rate.next_plan()).unwrap();
    updater.update_now(&mut runtime, update).await.unwrap();
    for n in 5..30 {
        tick(&mut runtime, &clock, n).await;
    }
    assert!((runtime.clock_set().at(one, 2.9).unwrap().rate - 3.0).abs() < 1e-12);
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
    let (mut runtime, mut updater) = old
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
    let update = plan_update(&running, new.next_plan()).unwrap();
    assert_eq!(update.updated.len(), 1, "taken as new settings");
    updater.update_now(&mut runtime, update).await.unwrap();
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

/// An update that adds a graph before another renumbers the clocks after it: a clock is
/// matched by name and its parent by name, so a kept nested clock is not reported moved.
#[test]
fn a_clock_renumbered_by_an_added_graph_is_not_reported_moved() {
    let show = |extra: &str| {
        format!(
            "graph Inner {{ node Waveform w; output out w; }}\n\
             graph Outer {{ node Inner i; output out i; }}\n\
             graph {{\n    {extra}\n    node Outer one;\n    \
             node ConsoleSink out {{ fps 10; connect one; }}\n}}\n"
        )
    };
    let old = load("renumber-old", &show(""));
    let mut new = load("renumber-new", &show("node Outer zero;"));
    let update = plan_update(&old.plan, new.next_plan()).unwrap();
    let clocks: Vec<&str> = update
        .changes
        .iter()
        .filter(|c| c.starts_with("clock "))
        .map(String::as_str)
        .collect();
    assert_eq!(clocks, ["clock zero added", "clock zero/i added"]);
}

/// A command for a graph a reload removed is refused at once, applied directly or sent
/// through the handle.
#[tokio::test]
async fn a_command_for_a_graph_a_reload_removed_is_refused() {
    let old = load("gone-old", &clocked("1", "node Drift two;"));
    let running = old.plan.clone();
    let (mut runtime, mut updater, clock) = started(old).await;
    tick(&mut runtime, &clock, 0).await;
    let stop = rasl_runtime::ClockCommand::Stop { seconds: 0.0 };
    assert_eq!(runtime.clock_command("two", stop), Ok(()));
    let mut new = load("gone-new", &clocked("1", ""));
    let update = plan_update(&running, new.next_plan()).unwrap();
    updater.update_now(&mut runtime, update).await.unwrap();
    let refused = Err(rasl_runtime::ClockError::NoSuchClock("two".into()));
    assert_eq!(runtime.clock_command("two", stop), refused);
    assert_eq!(runtime.handle().clock("two", stop), refused);
    runtime.stop_nodes().await;
}

/// Applying end to end, fed by knobly's watch: a save in a temp folder reaches a subscriber
/// as SAVED with the new files version, then RELOADED once the running show took the update,
/// and STATUS then names the new version as both the files and the running one. The show
/// starts from the watch's first load, so a save made right after it is seen.
#[tokio::test(flavor = "multi_thread")]
async fn a_saved_file_is_seen_as_saved_then_reloaded_with_both_versions() {
    use rasl_config::reload::{applying, watch_files, ChangeEvent, ChangeStream};
    use std::time::Duration;

    async fn next(stream: &mut ChangeStream) -> ChangeEvent {
        tokio::time::timeout(Duration::from_secs(10), stream.next())
            .await
            .expect("an event within 10 s")
            .expect("the stream goes on")
    }

    let dir = std::env::temp_dir().join(format!("rasl-applying-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("c.conf");
    let text = |value: &str| {
        format!(
            "graph {{\n    node literal a matrix [[{value}]];\n    \
             node ConsoleSink out {{ fps 20; connect a; }}\n}}\n"
        )
    };
    std::fs::write(&path, text("1.0")).unwrap();
    let (first, watch) = watch_files(&path);
    let engine = Engine::of_load(&path, first).unwrap();
    let before = engine.version.clone();
    // A plain load of the same files has the watch's version
    assert_eq!(version(&path), before);
    // Saved right after the first load, before anything feeds the watch step (the file
    // check this replaced took its first look as its baseline and missed it)
    std::fs::write(&path, text("0.25")).unwrap();
    let after = version(&path);
    assert_ne!(after, before);
    let graph = Arc::new(engine.running().unwrap());
    let started = engine.started(graph);
    let (mut runtime, updater) = engine.into_runtime(None, ShowMode::default()).unwrap();
    let handle = runtime.handle();
    let applying = applying(started, updater);
    // The run's future is not Send: it gets a thread of its own, as `rasl` runs it on main
    let run = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(runtime.run())
            .expect("runs");
    });
    let mut stream = applying.changes.subscribe();
    let reload = tokio::spawn(applying.reload);
    let watching = watch.feed(applying.watch);

    let ChangeEvent::Status(status) = next(&mut stream).await else {
        panic!("STATUS first");
    };
    assert_eq!(
        (status.files.as_ref(), &status.running),
        (Some(&before), &before)
    );

    // Look now rather than at knobly's next look: the save is whole
    watching.look_now();
    assert_eq!(
        next(&mut stream).await,
        ChangeEvent::Saved {
            files: after.clone()
        }
    );
    let ChangeEvent::Reloaded {
        running,
        update,
        generation,
    } = next(&mut stream).await
    else {
        panic!("RELOADED after SAVED");
    };
    assert_eq!((running, generation), (after.clone(), Generation(1)));
    // A literal takes no setting in place: the runtime rebuilt it, and says so
    assert_eq!(ids(&update.restarted), ["a"]);
    assert!(update.updated_in_place.is_empty());
    let status = applying.changes.status();
    assert_eq!(
        (status.files.as_ref(), &status.running),
        (Some(&after), &after)
    );
    assert!(status
        .last_reload
        .as_ref()
        .is_some_and(|r| r.problem.is_none()));

    // Closing the watch ends its thread, which drops the watch step: the reload task ends
    drop(watching);
    tokio::time::timeout(Duration::from_secs(10), reload)
        .await
        .expect("the reload task ends with the watch")
        .unwrap();
    handle.stop();
    tokio::task::spawn_blocking(move || run.join())
        .await
        .unwrap()
        .expect("the run ends");
    std::fs::remove_dir_all(&dir).unwrap();

    fn version(path: &std::path::Path) -> rasl_config::FilesVersion {
        match rasl_config::load_files(path) {
            rasl_config::Load::Loaded { version, .. } => version,
            rasl_config::Load::Unreadable { error } => panic!("{error}"),
        }
    }
}
