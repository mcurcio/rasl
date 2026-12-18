//! Applying without files or a timer: loads made in memory ([`Load::of_texts`]) handed to
//! the watch step, the reload task building them and sending each update to a real runtime
//! running inline on a simulated clock, and the change events a subscriber sees. knobly's
//! watch on files feeding the watch step is tested in `src/reload/watch/tests.rs`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rasl_config::reload::{
    applying, plan_update, ChangeEvent, ChangeStream, NextPlan, ReloadProblem, RunningGraph,
    Started,
};
use rasl_config::{build, Built, FilesVersion, Load};
use rasl_graph::GraphView;
use rasl_runtime::{find_rate_drivers, RunPlan, Runtime, RuntimeOptions, ShowMode, SimClock};

// The node types the configs name register through `inventory`, linked only when named
use rasl_nodes as _;

fn text(value: &str) -> String {
    format!(
        "graph {{\n    node literal a matrix [[{value}]];\n    \
         node ConsoleSink out {{ fps 20; connect a; }}\n}}\n"
    )
}

fn load(text: &str) -> Load {
    Load::of_texts(&[("c.conf", text)], "c.conf")
}

fn version(load: &Load) -> FilesVersion {
    match load {
        Load::Loaded { version, .. } => version.clone(),
        Load::Unreadable { error, .. } => panic!("{error}"),
    }
}

async fn next(stream: &mut ChangeStream) -> Option<ChangeEvent> {
    tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("an event within 10 s")
}

#[tokio::test(flavor = "multi_thread")]
async fn each_load_is_saved_then_reloaded_or_failed_in_order() {
    let first = load(&text("1.0"));
    let start = version(&first);
    let Load::Loaded { tree: Ok(tree), .. } = first else {
        panic!("the first config loads");
    };
    let Built { plan, ui, runtime } = build(&tree).unwrap();
    let view = GraphView::of(&plan);
    let (plan, nodes) = RunPlan::from_execution_plan(plan);
    let rates = find_rate_drivers(&plan, &nodes).unwrap();
    let started = Started {
        root: "c.conf".into(),
        version: start.clone(),
        plan: plan.clone(),
        graph: Arc::new(RunningGraph { graph: view, rates }),
        ui,
        runtime,
    };
    let options = RuntimeOptions {
        clock: Some(Arc::new(SimClock::new())),
        show: ShowMode::Inline,
        ..RuntimeOptions::default()
    };
    let mut show = Runtime::new(plan, nodes, options).unwrap();
    let handle = show.handle();
    let run = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(show.run())
            .expect("runs");
    });

    let applying = applying(started, handle.clone());
    let changes = applying.changes.clone();
    let mut stream = changes.subscribe();
    let reload = tokio::spawn(applying.reload);
    let watch = applying.watch;
    assert!(matches!(next(&mut stream).await, Some(ChangeEvent::Status(s)) if s.running == start));

    // A new value: SAVED, then RELOADED once the runtime took it
    let edited = load(&text("2.0"));
    let v2 = version(&edited);
    watch.hand_over(edited);
    assert_eq!(
        next(&mut stream).await,
        Some(ChangeEvent::Saved { files: v2.clone() })
    );
    let Some(ChangeEvent::Reloaded { running, update }) = next(&mut stream).await else {
        panic!("RELOADED");
    };
    assert_eq!(running, v2);
    assert_eq!(
        update
            .updated_in_place
            .iter()
            .map(|i| &**i)
            .collect::<Vec<_>>(),
        ["a"]
    );

    // Files that do not build: SAVED (they have a version), then RELOAD_FAILED; the show
    // runs v2
    let broken = load("graph {\n    node NoSuchType x;\n}\n");
    let v3 = version(&broken);
    watch.hand_over(broken);
    assert_eq!(
        next(&mut stream).await,
        Some(ChangeEvent::Saved { files: v3.clone() })
    );
    let Some(ChangeEvent::ReloadFailed {
        files,
        running,
        problem,
    }) = next(&mut stream).await
    else {
        panic!("RELOAD_FAILED");
    };
    assert_eq!((files, running), (Some(v3.clone()), v2.clone()));
    assert!(matches!(*problem, ReloadProblem::Config(_)), "{problem}");
    let status = changes.status();
    assert_eq!(
        (status.files.clone(), status.running.clone()),
        (Some(v3), v2.clone())
    );

    // An unreadable root: no SAVED; STATUS, sent with its files version gone, then
    // RELOAD_FAILED without one
    watch.hand_over(Load::of_texts(&[], "c.conf"));
    assert!(matches!(
        next(&mut stream).await,
        Some(ChangeEvent::Status(s)) if s.files.is_none() && s.running == v2
    ));
    let Some(ChangeEvent::ReloadFailed { files, problem, .. }) = next(&mut stream).await else {
        panic!("RELOAD_FAILED for the unreadable root");
    };
    assert_eq!(files, None);
    assert!(
        matches!(*problem, ReloadProblem::Unreadable(_)),
        "{problem}"
    );
    assert_eq!(changes.status().files, None);

    // The feed gone: the reload task ends, and so does every stream
    drop(watch);
    reload.await.unwrap();
    assert_eq!(next(&mut stream).await, None);
    handle.stop();
    tokio::task::spawn_blocking(move || run.join())
        .await
        .unwrap()
        .expect("the run ends");
}

/// What the config `text` starts as, and a headless runtime's handle that takes updates
/// and never applies them (the runtime is never run).
fn started(text: &str) -> (Started, FilesVersion, Runtime) {
    let first = load(text);
    let start = version(&first);
    let Load::Loaded { tree: Ok(tree), .. } = first else {
        panic!("the first config loads");
    };
    let Built { plan, ui, runtime } = build(&tree).unwrap();
    let view = GraphView::of(&plan);
    let (plan, nodes) = RunPlan::from_execution_plan(plan);
    let rates = find_rate_drivers(&plan, &nodes).unwrap();
    let started = Started {
        root: "c.conf".into(),
        version: start.clone(),
        plan: plan.clone(),
        graph: Arc::new(RunningGraph { graph: view, rates }),
        ui,
        runtime,
    };
    let show = Runtime::headless(plan, nodes).unwrap();
    (started, start, show)
}

#[tokio::test]
async fn a_load_pushed_out_before_the_reload_task_takes_it_is_superseded() {
    let (started, _, show) = started(&text("1.0"));
    let applying = applying(started, show.handle());
    let mut stream = applying.changes.subscribe();
    assert!(matches!(
        next(&mut stream).await,
        Some(ChangeEvent::Status(_))
    ));
    let (pushed, newer) = (load(&text("2.0")), load(&text("1.0")));
    let (v_pushed, v_newer) = (version(&pushed), version(&newer));
    // The reload task is not running yet: the second load pushes the first out
    applying.watch.hand_over(pushed);
    applying.watch.hand_over(newer);
    applying.watch.hand_over(Load::of_texts(&[], "c.conf"));
    applying.watch.hand_over(load(&text("1.0")));
    assert_eq!(
        next(&mut stream).await,
        Some(ChangeEvent::Saved {
            files: v_pushed.clone()
        })
    );
    // SUPERSEDED for the pushed-out version, before the newer load's own events
    assert_eq!(
        next(&mut stream).await,
        Some(ChangeEvent::Superseded { files: v_pushed })
    );
    assert_eq!(
        next(&mut stream).await,
        Some(ChangeEvent::Saved {
            files: v_newer.clone()
        })
    );
    // The unreadable load pushes that out too; pushed out in its turn, it had no version
    // and gets no SUPERSEDED
    assert_eq!(
        next(&mut stream).await,
        Some(ChangeEvent::Superseded {
            files: v_newer.clone()
        })
    );
    assert!(matches!(
        next(&mut stream).await,
        Some(ChangeEvent::Status(s)) if s.files.is_none()
    ));
    assert_eq!(
        next(&mut stream).await,
        Some(ChangeEvent::Saved {
            files: v_newer.clone()
        })
    );
    // The last load is the one the reload task takes (the plan the show runs: no update)
    let reload = tokio::spawn(applying.reload);
    assert!(matches!(
        next(&mut stream).await,
        Some(ChangeEvent::Reloaded { running, .. }) if running == v_newer
    ));
    drop(applying.watch);
    reload.await.unwrap();
    assert_eq!(next(&mut stream).await, None);
    drop(show);
}

/// A failed reload leaves the start-time settings it is compared with as they were: the
/// next load that runs still reports their change. One thread, so the reload task logs on
/// this thread's subscriber, and has logged before this sees its RELOADED.
#[tokio::test]
async fn a_failed_reload_does_not_swallow_the_next_loads_restart_changes() {
    let start = text("1.0");
    let (started, _, show) = started(&start);
    let handle = show.handle();
    // An update waits that the never-run runtime never takes: every update sent is Busy
    let waiting = plan_update(&started.plan, next_plan(&text("5.0"))).expect("a node changes");
    let _taken = handle.request_update(waiting).unwrap();
    let applying = applying(started, handle);
    let mut stream = applying.changes.subscribe();
    let warned = Warned::default();
    let _logs = tracing::subscriber::set_default(warned.clone());
    let reload = tokio::spawn(applying.reload);
    assert!(matches!(
        next(&mut stream).await,
        Some(ChangeEvent::Status(_))
    ));

    // A ui change with a node change: the update is Busy, the reload failed
    let failed = load(&format!("ui {{ port 9000; }}\n{}", text("2.0")));
    applying.watch.hand_over(failed);
    assert!(matches!(
        next(&mut stream).await,
        Some(ChangeEvent::Saved { .. })
    ));
    assert!(matches!(
        next(&mut stream).await,
        Some(ChangeEvent::ReloadFailed { problem, .. }) if *problem == ReloadProblem::Busy
    ));
    assert_eq!(
        warned.take(),
        Vec::<String>::new(),
        "a failed load reports none"
    );

    // The same ui change with the running graph: no update to send, so it runs
    let runs = load(&format!("ui {{ port 9000; }}\n{start}"));
    applying.watch.hand_over(runs);
    assert!(matches!(
        next(&mut stream).await,
        Some(ChangeEvent::Saved { .. })
    ));
    assert!(matches!(
        next(&mut stream).await,
        Some(ChangeEvent::Reloaded { .. })
    ));
    let changes = warned.take();
    assert!(
        changes.contains(&"changed ui port".to_owned()),
        "{changes:?}"
    );

    drop(applying.watch);
    reload.await.unwrap();
    drop(show);
}

/// `text`'s plan as the next plan.
fn next_plan(text: &str) -> NextPlan {
    let Load::Loaded { tree: Ok(tree), .. } = load(text) else {
        panic!("the config loads");
    };
    let Built { plan, runtime, .. } = build(&tree).unwrap();
    let (plan, nodes) = RunPlan::from_execution_plan(plan);
    NextPlan {
        plan,
        nodes,
        transition: runtime.transition.seconds(),
    }
}

/// The `change` of every `config_change_needs_restart` warning logged, until taken.
#[derive(Clone, Default)]
struct Warned(Arc<Mutex<Vec<String>>>);

impl Warned {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

impl tracing::Subscriber for Warned {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        #[derive(Default)]
        struct Fields {
            message: String,
            change: Option<String>,
        }
        impl tracing::field::Visit for Fields {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if field.name() == "change" {
                    self.change = Some(value.to_owned());
                }
            }
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                match field.name() {
                    "message" => self.message = format!("{value:?}"),
                    "change" => self.change = Some(format!("{value:?}")),
                    _ => {}
                }
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        if fields.message == "config_change_needs_restart" {
            self.0.lock().unwrap().extend(fields.change);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}
