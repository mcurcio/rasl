//! The 6a tracer: the editor's preview of saved files, through the real service, its worker
//! thread and the real engine, against configs in a temp folder.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rasl_config::edit::Edit;
use rasl_config::{FilesVersion, Load};
use rasl_graph::{PortKey, SeekRefusal};
use rasl_preview::{
    parse_output, Draft, DraftError, DraftSource, PreviewError, PreviewRequest, PreviewService,
    SavedFiles, ShowSpan, MAX_FRAME_BYTES, MAX_SAMPLES,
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
    counters().ddp_starts.load(Ordering::SeqCst)
}

/// How many jobs the preview worker has dropped because their caller left: counted from
/// its `preview_cancelled` log line, on every thread.
fn cancelled_jobs() -> usize {
    counters().cancelled.load(Ordering::SeqCst)
}

/// The counts of this test binary's one subscriber, installed on first use.
fn counters() -> &'static Counts {
    static COUNTS: Counts = Counts {
        ddp_starts: AtomicUsize::new(0),
        cancelled: AtomicUsize::new(0),
    };
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        tracing::subscriber::set_global_default(StartCounter(&COUNTS))
            .expect("the one subscriber of this test binary");
    });
    &COUNTS
}

struct Counts {
    ddp_starts: AtomicUsize,
    cancelled: AtomicUsize,
}

/// A subscriber that counts `ddp_sink_started` and `preview_cancelled` events and records
/// nothing else.
struct StartCounter(&'static Counts);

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
        #[derive(Default)]
        struct Named {
            ddp: bool,
            cancelled: bool,
        }
        impl tracing::field::Visit for Named {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if field.name() == "event" && value == "ddp_sink_started" {
                    self.ddp = true;
                }
            }
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" && format!("{value:?}") == "preview_cancelled" {
                    self.cancelled = true;
                }
            }
        }
        let mut named = Named::default();
        event.record(&mut named);
        if named.ddp {
            self.0.ddp_starts.fetch_add(1, Ordering::SeqCst);
        }
        if named.cancelled {
            self.0.cancelled.fetch_add(1, Ordering::SeqCst);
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
    fn edited(&self, base: &str, edits: &[Edit]) -> Result<Draft, DraftError> {
        let _ = self.entered.lock().unwrap().send(());
        let _ = self.release.lock().unwrap().recv();
        self.files.edited(base, edits)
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

/// A job whose caller left is dropped: the worker checks before each tick, and never runs
/// it (logged `preview_cancelled`); the next job is previewed as usual.
#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_caller_stops_its_job() {
    let (path, version) = saved("cancelled", CONFIG);
    let (entered_tx, entered) = channel();
    let (release, release_rx) = channel();
    let gated = Gated {
        files: SavedFiles { root: path.clone() },
        entered: Mutex::new(entered_tx),
        release: Mutex::new(release_rx),
    };
    let service = PreviewService::start(Arc::new(gated)).unwrap();
    let before = cancelled_jobs();
    let job = service.submit(request(&version, &["wave.out"], (0.0, 10.0, MAX_SAMPLES)));
    let entered = Arc::new(Mutex::new(entered));
    let wait = {
        let entered = Arc::clone(&entered);
        move || entered.lock().unwrap().recv().unwrap()
    };
    tokio::task::spawn_blocking(wait.clone()).await.unwrap();
    drop(job);
    release.send(()).unwrap();
    // The next job runs once the worker has dropped the first
    let next = service.submit(request(&version, &["wave.out"], (0.0, 1.0, 2)));
    tokio::task::spawn_blocking(wait).await.unwrap();
    release.send(()).unwrap();
    assert!(answer(next).await.is_ok());
    assert_eq!(cancelled_jobs(), before + 1);
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

/// A preview whose frames pass the byte limit stops with TooLarge.
#[tokio::test(flavor = "multi_thread")]
async fn a_preview_past_the_byte_limit_is_too_large() {
    // One frame of 3,600 floats: 600 of them pass 8 MiB
    let wide = (0..3600)
        .map(|i| format!("{i}.0"))
        .collect::<Vec<_>>()
        .join(", ");
    let text = format!(
        "graph {{\n    node literal big matrix [[{wide}]];\n    \
         node ConsoleSink out {{ fps 10; connect big; }}\n}}\n"
    );
    let (path, version) = saved("too-large", &text);
    let service = PreviewService::start(Arc::new(SavedFiles { root: path.clone() })).unwrap();
    let fits = service.submit(request(&version, &["big.out"], (0.0, 10.0, 100)));
    assert!(answer(fits).await.is_ok());
    let job = service.submit(request(&version, &["big.out"], (0.0, 10.0, MAX_SAMPLES)));
    match answer(job).await {
        Err(PreviewError::TooLarge { limit_bytes }) => assert_eq!(limit_bytes, MAX_FRAME_BYTES),
        other => panic!("{:?}", other.map(|a| a.version)),
    }
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

fn set_frequency(hz: &str) -> Edit {
    Edit::SetSetting {
        node: "wave".into(),
        key: "frequency_hz".into(),
        values: hz.into(),
        index: 0,
        scope: "line".into(),
    }
}

/// An unsaved batch: changing the Waveform's frequency changes its frames to those of the
/// files saved with that frequency, the files are untouched, the answer names the base, and
/// a stale base is a conflict.
#[tokio::test(flavor = "multi_thread")]
async fn an_unsaved_batch_is_previewed_without_touching_the_files() {
    let (path, version) = saved("edited", CONFIG);
    let (faster, _) = saved("edited-faster", &CONFIG.replace("0.3", "0.6"));
    let service = PreviewService::start(Arc::new(SavedFiles { root: path.clone() })).unwrap();
    let span = (0.0, 4.0, 9);
    let frames = |answer: rasl_preview::PreviewAnswer| -> Vec<Vec<f32>> {
        answer.outputs[0]
            .frames
            .as_ref()
            .unwrap()
            .iter()
            .map(|f| values(f.as_ref().unwrap()))
            .collect()
    };
    let saved_answer = answer(service.submit(request(&version, &["wave.out"], span)))
        .await
        .unwrap();
    let edited = answer(
        service
            .submit(request(&version, &["wave.out"], span).with_edits(vec![set_frequency("0.6")])),
    )
    .await
    .unwrap();
    assert_eq!(edited.version, version);
    let faster_version = version_of(&faster);
    let expected = answer(
        PreviewService::start(Arc::new(SavedFiles {
            root: faster.clone(),
        }))
        .unwrap()
        .submit(request(&faster_version, &["wave.out"], span)),
    )
    .await
    .unwrap();
    let (saved_frames, edited_frames) = (frames(saved_answer), frames(edited));
    assert_ne!(edited_frames, saved_frames);
    assert_eq!(edited_frames, frames(expected));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), CONFIG);
    assert_eq!(version_of(&path), version);

    // An edit that cannot be made is refused, named by its place in the batch
    let unknown = Edit::RemoveNode { id: "nope".into() };
    match answer(service.submit(
        request(&version, &["wave.out"], span).with_edits(vec![set_frequency("0.5"), unknown]),
    ))
    .await
    {
        Err(PreviewError::Draft(DraftError::Refused { index, .. })) => assert_eq!(index, 1),
        other => panic!("{:?}", other.map(|a| a.version)),
    }

    // The files changed since: a conflict naming their version now
    std::fs::write(&path, CONFIG.replace("0.3", "0.4")).unwrap();
    let now = version_of(&path);
    match answer(
        service
            .submit(request(&version, &["wave.out"], span).with_edits(vec![set_frequency("0.6")])),
    )
    .await
    {
        Err(PreviewError::Draft(DraftError::Conflict { now: seen })) => assert_eq!(seen, now),
        other => panic!("{:?}", other.map(|a| a.version)),
    }
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    std::fs::remove_dir_all(faster.parent().unwrap()).unwrap();
}

/// The draft source's conformance: an empty batch gives the same config, and version, as
/// the files as saved, `ui` and `runtime` blocks included; files that load with a problem
/// give it as `saved` does, whatever the batch; files no longer at the base are a conflict
/// naming their version now.
#[test]
fn an_empty_batch_drafts_the_files_as_saved() {
    let text = format!("ui {{ port 9000; }}\nruntime {{ transition 2; }}\n{CONFIG}");
    let (path, version) = saved("empty-batch", &text);
    let files = SavedFiles { root: path.clone() };
    let saved = files.saved(version.as_str()).unwrap();
    let edited = files.edited(version.as_str(), &[]).unwrap();
    assert_eq!(edited.version, saved.version);
    // A rendered tree has no equality of its own: compared whole, through Debug
    assert_eq!(format!("{:?}", edited.tree), format!("{:?}", saved.tree));

    std::fs::write(&path, "graph {\n    node Waveform wave {\n").unwrap();
    let broken = version_of(&path);
    let problem = files.saved(broken.as_str()).unwrap_err();
    assert!(matches!(problem, DraftError::Config(_)), "{problem}");
    for batch in [vec![], vec![set_frequency("0.6")]] {
        assert_eq!(files.edited(broken.as_str(), &batch).unwrap_err(), problem);
    }
    assert_eq!(
        files
            .edited(version.as_str(), &[set_frequency("0.6")])
            .unwrap_err(),
        DraftError::Conflict { now: broken }
    );
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}
