//! The 6a tracer: the editor's preview of saved files, through the real service, its worker
//! thread and the real engine, against configs in a temp folder.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rasl_config::{FilesVersion, Load};
use rasl_graph::{PortKey, SeekRefusal};
use rasl_preview::{
    parse_output, Draft, DraftError, DraftSource, PreviewError, PreviewRequest, PreviewService,
    SavedFiles, ShowSpan,
};
use rasl_runtime::{RunPlan, Runtime, TickObserver, Ticker};
use rasl_signal::Frame;

// The node types the configs name register through `inventory`, linked only when named
use rasl_devices as _;
use rasl_nodes as _;

/// A Waveform on a show clock at twice wall speed, smoothed into a console, and sent to a
/// DDP light.
const CONFIG: &str = "graph {\n    clock { rate 2; }\n    \
    node Waveform wave { output_channels 3; fps 10; frequency_hz 0.3; }\n    \
    node Smooth calm { connect wave input; }\n    \
    node ConsoleSink out { fps 10; connect calm; }\n    \
    node DdpSink lamp { target \"127.0.0.1\"; fps 10; connect wave; }\n}\n";

/// `text` saved as `c.conf` in a temp folder of its own.
fn saved(name: &str, text: &str) -> (PathBuf, FilesVersion) {
    let dir = std::env::temp_dir().join(format!("rasl-preview-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("c.conf");
    std::fs::write(&path, text).unwrap();
    let version = version_of(&path);
    (path, version)
}

fn version_of(path: &Path) -> FilesVersion {
    match rasl_config::load_files(path) {
        Load::Loaded { version, .. } => version,
        Load::Unreadable { error, .. } => panic!("{error}"),
    }
}

fn out(text: &str) -> PortKey {
    parse_output(text).unwrap()
}

fn request(base: &FilesVersion, outputs: &[&str], times: (f64, f64, usize)) -> PreviewRequest {
    PreviewRequest::new(
        base.to_string(),
        outputs.iter().map(|o| out(o)).collect(),
        ShowSpan::new(times.0, times.1).unwrap(),
        times.2,
    )
    .unwrap()
}

async fn answer(
    job: rasl_preview::PreviewJob,
) -> Result<rasl_preview::PreviewAnswer, PreviewError> {
    tokio::time::timeout(Duration::from_secs(30), job)
        .await
        .expect("an answer within 30 s")
}

fn values(frame: &Frame) -> Vec<f32> {
    frame
        .payload()
        .as_matrix()
        .unwrap()
        .data()
        .iter()
        .copied()
        .collect()
}

/// Records what one output published, per tick.
struct Published {
    output: PortKey,
    frames: Arc<Mutex<Vec<Frame>>>,
}

impl TickObserver for Published {
    fn published(&mut self, node: &str, port: &str, frame: &Frame) {
        if (node, port) == (&*self.output.0, &*self.output.1) {
            self.frames.lock().unwrap().push(frame.clone());
        }
    }
    fn input(&mut self, _: &str, _: &str, _: &Frame) {}
    fn failed(&mut self, node: &str, error: &rasl_graph::NodeError) {
        panic!("{node} failed: {error}");
    }
}

/// The whole config run inline by hand at `times` (every node started, the device sink
/// too): what `output` published at each.
async fn inline_run(path: &Path, output: PortKey, times: &[f64]) -> Vec<Frame> {
    let Load::Loaded { tree: Ok(tree), .. } = rasl_config::load_files(path) else {
        panic!("the config loads");
    };
    let built = rasl_config::build(&tree).unwrap();
    let (plan, nodes) = RunPlan::from_execution_plan(built.plan);
    let mut runtime = Runtime::headless(plan, nodes).unwrap();
    let frames = Arc::default();
    runtime.executor_mut().observer = Some(Box::new(Published {
        output,
        frames: Arc::clone(&frames),
    }));
    let mut ticker = Ticker::start(&mut runtime).await.unwrap();
    for &at in times {
        ticker.tick(at).await.unwrap();
    }
    ticker.finish().await;
    let frames = frames.lock().unwrap().clone();
    frames
}

/// How many DDP sinks have started in this process: counted from their own start log line
/// (`ddp_sink_started`), on every thread.
fn ddp_starts() -> usize {
    static STARTS: AtomicUsize = AtomicUsize::new(0);
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        tracing::subscriber::set_global_default(StartCounter(&STARTS))
            .expect("the one subscriber of this test binary");
    });
    STARTS.load(Ordering::SeqCst)
}

/// A subscriber that counts `ddp_sink_started` events and records nothing else.
struct StartCounter(&'static AtomicUsize);

impl tracing::Subscriber for StartCounter {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Named(bool);
        impl tracing::field::Visit for Named {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if field.name() == "event" && value == "ddp_sink_started" {
                    self.0 = true;
                }
            }
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
        }
        let mut named = Named(false);
        event.record(&mut named);
        if named.0 {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preview_equals_the_shows_own_run_refuses_forward_only_and_starts_no_device() {
    let started = ddp_starts();
    let (path, version) = saved("tracer", CONFIG);
    let service = PreviewService::start(Arc::new(SavedFiles { root: path.clone() })).unwrap();
    let job = service.submit(request(
        &version,
        &["wave.out", "calm.output"],
        (0.0, 4.0, 9),
    ));
    let preview = answer(job).await.expect("a preview");

    // The device sink was cut, never started (the answer comes after the worker's run)
    assert_eq!(ddp_starts(), started);
    assert_eq!(preview.version, version);
    assert_eq!(preview.times, [0.0, 0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 3.5, 4.0]);
    assert_eq!(preview.outputs[1].output, out("calm.output"));
    assert_eq!(
        preview.outputs[1].frames.as_ref().err(),
        Some(&SeekRefusal::ForwardOnly)
    );
    let previewed = preview.outputs[0]
        .frames
        .as_ref()
        .expect("Waveform is seekable");

    // The show's own run of the same config at the same times: frame for frame the same
    let shown = inline_run(&path, out("wave.out"), &preview.times).await;
    assert_eq!(
        ddp_starts(),
        started + 1,
        "the inline run starts the device sink"
    );
    assert_eq!(previewed.len(), shown.len());
    for (n, (seen, shown)) in previewed.iter().zip(&shown).enumerate() {
        let seen = seen.as_ref().expect("a frame each sample");
        assert_eq!(values(seen), values(shown), "sample {n}");
    }
    // The show clock runs at twice wall speed: the frames move
    assert_ne!(
        values(shown.first().unwrap()),
        values(shown.last().unwrap())
    );
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

/// Saved files, with a gate: the first draft waits until the test releases it, after saying
/// it has begun; a base of `panic` panics the worker.
struct Gated {
    files: SavedFiles,
    entered: Mutex<Sender<()>>,
    release: Mutex<Receiver<()>>,
}

impl DraftSource for Gated {
    fn saved(&self, base: &str) -> Result<Draft, DraftError> {
        if base == "panic" {
            panic!("a draft source that panics");
        }
        let _ = self.entered.lock().unwrap().send(());
        let _ = self.release.lock().unwrap().recv();
        self.files.saved(base)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newer_request_supersedes_the_waiting_one_and_a_panic_spares_the_worker() {
    let (path, version) = saved("superseded", CONFIG);
    let (entered_tx, entered) = channel();
    let (release, release_rx) = channel();
    let gated = Gated {
        files: SavedFiles { root: path.clone() },
        entered: Mutex::new(entered_tx),
        release: Mutex::new(release_rx),
    };
    let service = PreviewService::start(Arc::new(gated)).unwrap();
    let wave = (0.0, 1.0, 2);
    let running = service.submit(request(&version, &["wave.out"], wave));
    // The worker holds the first job: the next waits, and the one after takes its place
    tokio::task::spawn_blocking(move || entered.recv().unwrap())
        .await
        .unwrap();
    let waiting = service.submit(request(&version, &["wave.out"], wave));
    let newer = service.submit(request(&version, &["wave.out"], wave));
    assert!(matches!(
        answer(waiting).await,
        Err(PreviewError::Superseded)
    ));
    release.send(()).unwrap();
    release.send(()).unwrap();
    assert!(answer(running).await.is_ok());
    assert!(answer(newer).await.is_ok());

    // A job that panics is answered Panicked, and the worker previews the next as usual
    let base = |text: &str| {
        PreviewRequest::new(
            text.to_owned(),
            vec![out("wave.out")],
            ShowSpan::new(0.0, 1.0).unwrap(),
            2,
        )
        .unwrap()
    };
    let doomed = service.submit(base("panic"));
    match answer(doomed).await {
        Err(PreviewError::Panicked { message }) => {
            assert_eq!(message, "a draft source that panics");
        }
        other => panic!("{:?}", other.map(|a| a.version)),
    }
    let later = service.submit(base(version.as_str()));
    // The gate waits for one release per draft
    release.send(()).unwrap();
    assert!(answer(later).await.is_ok());
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preview_of_files_that_changed_is_a_conflict() {
    let (path, version) = saved("conflict", CONFIG);
    let service = PreviewService::start(Arc::new(SavedFiles { root: path.clone() })).unwrap();
    std::fs::write(&path, CONFIG.replace("0.3", "0.4")).unwrap();
    let now = version_of(&path);
    let job = service.submit(request(&version, &["wave.out"], (0.0, 1.0, 2)));
    match answer(job).await {
        Err(PreviewError::Draft(DraftError::Conflict { now: seen })) => assert_eq!(seen, now),
        other => panic!("{:?}", other.map(|a| a.version)),
    }
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}
