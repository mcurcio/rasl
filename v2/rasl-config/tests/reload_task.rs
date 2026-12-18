//! Applying without files or a timer: loads made in memory ([`Load::of_texts`]) handed to
//! the watch step, the reload task building them and sending each update to a real runtime
//! running inline on a simulated clock, and the change events a subscriber sees.

use std::sync::Arc;
use std::time::Duration;

use rasl_config::reload::{
    applying, ChangeEvent, ChangeStream, ReloadProblem, RunningGraph, Started,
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

    // An unreadable root: no SAVED, STATUS has no files version, RELOAD_FAILED without one
    watch.hand_over(Load::of_texts(&[], "c.conf"));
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
