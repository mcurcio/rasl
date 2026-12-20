//! The preview service and its worker: one lowest-priority OS thread, one job running and
//! one waiting (Active Object with a one-place mailbox: `rasl_graph::handoff`).
//!
//! The worker's traffic takes no lock: jobs come in through a handoff slot (one atomic swap;
//! the worker waits in `take_blocking`, woken by a thread unpark), and each answer goes back
//! through a handoff slot on the service's relayed `Bell` (one atomic swap, a mark and a
//! ring, all by the slot's writer; the bell's relay thread, at normal priority, wakes the
//! waiting `PreviewJob`), so the idle worker never wakes the app's tokio scheduler. Its work
//! is not lock-free: loading, building and running share the process's allocator (glibc's
//! arena locks), the config parser's regex caches and logging with the control side, where a
//! control-side thread can wait for the idle worker to get a CPU.
//!
//! Who wakes a waiting `PreviewJob`, in every case (the answer slot's writer rings, so each
//! is a put or a drop of that writer): the worker's answer ([`PreviewError::Panicked`] when
//! the job panicked: the worker catches it and goes on to the next job); submit's
//! `Superseded` for the job it pushed out; the writer dropped unanswered (the worker thread
//! ended, which a job's panic no longer does, or the job was dropped from a job slot nobody
//! reads), which the job reports as [`PreviewError::WorkerStopped`]. The worker thread
//! closes the relay when it ends, normally or by panic (a guard made first on the thread, so
//! it runs after every answer writer the thread held is dropped).
//!
//! The worker drives each job's `Ticker` on a tokio current-thread runtime of its own,
//! built once on the worker thread (time driver on, its own clock; no I/O driver: nothing a
//! kept node does is I/O) and entered with `block_on` per job. It never shares the app's
//! tokio scheduler. Between jobs it runs no executor: it waits in `take_blocking`.

use std::any::Any;
use std::collections::HashMap;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};

use rasl_graph::handoff::{handoff, HandoffReader, HandoffWriter};
use rasl_graph::mailbox::Bell;
use rasl_graph::{cut_for_seek, Node};
use rasl_runtime::{RunPlan, Runtime, Ticker};

use crate::answer::{OutputAnswer, PreviewAnswer, PreviewError};
use crate::capture::{capture, Captured};
use crate::draft::DraftSource;
use crate::request::{PreviewRequest, MAX_FRAME_BYTES};

/// What a job answers.
type Answer = Result<PreviewAnswer, PreviewError>;

/// One request and where its answer goes.
struct Job {
    /// Its place among the service's submits, so `submit` knows its own job when it comes
    /// back.
    number: u64,
    request: PreviewRequest,
    reply: HandoffWriter<Answer>,
}

/// The editor's preview. Dropping it closes the job slot: the worker finishes the job it
/// holds, its thread ends and closes the relay, and the relay thread ends.
pub struct PreviewService {
    jobs: HandoffWriter<Job>,
    /// The relayed bell every answer slot is made on.
    bell: Bell,
    submitted: AtomicU64,
}

impl PreviewService {
    /// Start the worker thread (`rasl-preview`), at idle priority
    /// (`rasl_runtime::set_idle_priority`; where refused, logged once and run at normal
    /// priority), and the relay thread (`rasl-preview-bell`, normal priority) that wakes
    /// waiting answers. Each job: `drafts`, then [`rasl_config::build()`], then a cut, a
    /// headless run and capture.
    ///
    /// # Errors
    /// If the operating system cannot start either thread.
    pub fn start(drafts: Arc<dyn DraftSource>) -> std::io::Result<Self> {
        let (bell, relay) = Bell::relayed();
        std::thread::Builder::new()
            .name("rasl-preview-bell".into())
            .spawn(move || relay.run())?;
        let (jobs, reader) = handoff::<Job>(&Bell::immediate());
        let closer = bell.clone();
        let worker = std::thread::Builder::new()
            .name("rasl-preview".into())
            .spawn(move || {
                // First, so it runs last: after every answer writer this thread holds
                let _close = CloseRelay(closer);
                let mut reader = reader;
                work(&mut reader, drafts.as_ref());
            });
        if let Err(error) = worker {
            // The relay thread ends: no answer slot will ever be made on its bell
            bell.close();
            return Err(error);
        }
        Ok(Self {
            jobs,
            bell,
            submitted: AtomicU64::new(0),
        })
    }

    /// Queue `request`. It waits while another job runs; a later request takes its place,
    /// and it is answered [`PreviewError::Superseded`] here. If the worker is gone, the job
    /// comes straight back and its answer writer is dropped: the `PreviewJob` gives
    /// [`PreviewError::WorkerStopped`]. Makes the job's answer slot (on a relayed bell, that
    /// registers it: the bell's lock, shared with the relay thread only), then one atomic
    /// swap: never blocks.
    pub fn submit(&self, request: PreviewRequest) -> PreviewJob {
        let (reply, mut answer) = handoff::<Answer>(&self.bell);
        let number = self.submitted.fetch_add(1, Ordering::Relaxed);
        let job = Job {
            number,
            request,
            reply,
        };
        match self.jobs.put(job) {
            // This job, back: the worker is gone, and dropping its writer unanswered gives
            // WorkerStopped
            Some(back) if back.number == number => drop(back),
            // The job that waited, which never runs now
            Some(pushed) => drop(pushed.reply.put(Err(PreviewError::Superseded))),
            None => {}
        }
        PreviewJob {
            answer: Box::pin(async move { answer.take().await }),
        }
    }
}

/// A preview's answer to come. Dropping it cancels the job: the worker checks before each
/// tick and stops (logged as `preview_cancelled`), or never starts a job still waiting.
pub struct PreviewJob {
    answer: Pin<Box<dyn Future<Output = Option<Answer>> + Send>>,
}

impl Future for PreviewJob {
    type Output = Answer;

    /// The answer; [`PreviewError::WorkerStopped`] when the answer slot closes unanswered.
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.answer
            .as_mut()
            .poll(cx)
            .map(|answer| answer.unwrap_or(Err(PreviewError::WorkerStopped)))
    }
}

/// Closes the relay when the worker thread ends, by return or by panic.
struct CloseRelay(Bell);

impl Drop for CloseRelay {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// The worker thread's body: idle priority, its own executor, then each job until the job
/// slot closes.
fn work(jobs: &mut HandoffReader<Job>, drafts: &dyn DraftSource) {
    if let Err(error) = rasl_runtime::set_idle_priority() {
        tracing::warn!(%error, "preview_worker_not_idle_priority");
    }
    let executor = match tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    {
        Ok(executor) => executor,
        Err(error) => {
            // Every job waiting or to come is answered WorkerStopped
            tracing::error!(%error, "preview_worker_failed");
            return;
        }
    };
    while let Some(Job { request, reply, .. }) = jobs.take_blocking() {
        let cancelled = || reply.reader_gone();
        if cancelled() {
            tracing::info!(ticks = 0, "preview_cancelled");
            continue;
        }
        // A panic in one job (a draft source, a build, a node, a capture) answers that job
        // and leaves the worker for the next. Unwind safety: the job's state is dropped
        // whole; the executor's core is handed back by tokio as `block_on` unwinds
        let ran = std::panic::catch_unwind(AssertUnwindSafe(|| {
            run(&request, drafts, &executor, &cancelled)
        }));
        let answer = match ran {
            Ok(Ran::Answer(answer)) => answer,
            Ok(Ran::Cancelled { ticks }) => {
                tracing::info!(ticks, "preview_cancelled");
                continue;
            }
            Err(panic) => {
                let message = panic_message(panic.as_ref());
                tracing::error!(message, "preview_job_panicked");
                Err(PreviewError::Panicked { message })
            }
        };
        drop(reply.put(answer));
    }
}

/// A panic's message, when it carries one as text.
fn panic_message(panic: &(dyn Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|m| (*m).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic with no message".to_owned())
}

/// How a job ended.
enum Ran {
    Answer(Answer),
    /// Its caller left (the `PreviewJob` was dropped) before tick `ticks` + 1.
    Cancelled {
        ticks: usize,
    },
}

/// One job: the draft, built, cut, run headless at each sample time, its captures read.
/// Before each tick it stops if `cancelled`; after each, with [`PreviewError::TooLarge`]
/// once the frames kept pass [`MAX_FRAME_BYTES`] (so by at most one tick's frames). The
/// draft's load and build, the cut and the nodes' start are not interrupted.
fn run(
    request: &PreviewRequest,
    drafts: &dyn DraftSource,
    executor: &tokio::runtime::Runtime,
    cancelled: &dyn Fn() -> bool,
) -> Ran {
    match run_job(request, drafts, executor, cancelled) {
        Ok(Some(answer)) => Ran::Answer(Ok(answer)),
        Ok(None) => Ran::Cancelled { ticks: 0 },
        Err(Stopped::Cancelled { ticks }) => Ran::Cancelled { ticks },
        Err(Stopped::Error(error)) => Ran::Answer(Err(error)),
    }
}

/// Why `run_job` ended early.
enum Stopped {
    Cancelled { ticks: usize },
    Error(PreviewError),
}

impl<E: Into<PreviewError>> From<E> for Stopped {
    fn from(error: E) -> Self {
        Self::Error(error.into())
    }
}

/// `run`'s body; `Ok(None)` when cancelled before the run started.
fn run_job(
    request: &PreviewRequest,
    drafts: &dyn DraftSource,
    executor: &tokio::runtime::Runtime,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<PreviewAnswer>, Stopped> {
    let draft = if request.edits().is_empty() {
        drafts.saved(request.base())?
    } else {
        drafts.edited(request.base(), request.edits())?
    };
    if cancelled() {
        return Ok(None);
    }
    let built = rasl_config::build(&draft.tree)?;
    let samples = request.times().len();
    let mut records: HashMap<Arc<str>, Captured> = HashMap::new();
    let cut = cut_for_seek(
        built.plan,
        request.outputs(),
        &mut |id, _output, payload| {
            let (sink, record) = capture(Arc::clone(&id), payload, samples);
            records.insert(id, record);
            Box::new(sink) as Box<dyn Node>
        },
    )?;
    let (plan, nodes) = RunPlan::from_execution_plan(cut.plan);
    let mut runtime = Runtime::headless(plan, nodes)?;
    executor.block_on(async {
        let mut ticker = Ticker::start(&mut runtime)
            .await
            .map_err(PreviewError::from)?;
        let mut ended = Ok(());
        for (ticks, &at) in request.times().iter().enumerate() {
            if cancelled() {
                ended = Err(Stopped::Cancelled { ticks });
                break;
            }
            ticker
                .tick(at)
                .await
                .expect("a request's sample times are strictly increasing");
            if records.values().map(Captured::bytes).sum::<usize>() > MAX_FRAME_BYTES {
                ended = Err(Stopped::Error(PreviewError::TooLarge {
                    limit_bytes: MAX_FRAME_BYTES,
                }));
                break;
            }
        }
        // Stops every node, also when the job ends early
        ticker.finish().await;
        ended
    })?;
    let outputs = cut
        .outputs
        .into_iter()
        .map(|(output, captured)| OutputAnswer {
            output,
            frames: captured.map(|id| records.get(&id).map(Captured::frames).unwrap_or_default()),
        })
        .collect();
    Ok(Some(PreviewAnswer {
        version: draft.version,
        times: request.times().to_vec(),
        outputs,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    use crate::draft::SavedFiles;
    use crate::request::{parse_output, ShowSpan};

    // The node types the config names register through `inventory`, linked only when named
    use rasl_nodes as _;

    /// The check between ticks: a caller that leaves after the third tick stops the job
    /// there, with every node stopped, and the executor runs the next job.
    #[test]
    fn a_job_stops_at_the_first_tick_after_its_caller_left() {
        let dir = std::env::temp_dir().join(format!("rasl-preview-ticks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.join("c.conf");
        std::fs::write(
            &root,
            "graph {\n    node Waveform wave { output_channels 3; fps 10; frequency_hz 0.3; }\n}\n",
        )
        .unwrap();
        let version = match rasl_config::load_files(&root) {
            rasl_config::Load::Loaded { version, .. } => version,
            rasl_config::Load::Unreadable { error, .. } => panic!("{error}"),
        };
        let drafts = SavedFiles { root };
        let request = PreviewRequest::new(
            version.to_string(),
            vec![parse_output("wave.out").unwrap()],
            ShowSpan::new(0.0, 10.0).unwrap(),
            50,
        )
        .unwrap();
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        // Asked once after the draft, then once before each tick: gone from the fifth ask
        let asked = Cell::new(0);
        let cancelled = || {
            asked.set(asked.get() + 1);
            asked.get() > 4
        };
        assert!(matches!(
            run(&request, &drafts, &executor, &cancelled),
            Ran::Cancelled { ticks: 3 }
        ));
        let whole = run(&request, &drafts, &executor, &|| false);
        let Ran::Answer(Ok(answer)) = whole else {
            panic!("the next job is answered");
        };
        assert_eq!(answer.outputs[0].frames.as_ref().unwrap().len(), 50);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_workers_executor_runs_the_next_job_after_one_panicked_inside_it() {
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let panicked = std::panic::catch_unwind(AssertUnwindSafe(|| {
            executor.block_on(async {
                tokio::task::yield_now().await;
                panic!("a node that panics");
            })
        }));
        assert_eq!(
            panic_message(panicked.unwrap_err().as_ref()),
            "a node that panics"
        );
        let next = executor.block_on(async {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            7
        });
        assert_eq!(next, 7);
    }
}
