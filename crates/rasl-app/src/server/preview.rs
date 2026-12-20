// The editor's preview (`previewFrames`, which Python's server does not have): frames of
// chosen outputs over a span of show time, for the saved files or with an unsaved edit
// batch, from rasl-preview's service. An adapter only: it builds a `PreviewRequest`, waits
// for the service's answer and maps it; what can be previewed, and why not, is the service's
// and the plan's to say. Dropping the request (the client left) cancels the job.

use async_graphql::{Context, Enum, InputObject, Object, SimpleObject};
use rasl_config::ConfigError;
use rasl_graph::SeekRefusal;
use rasl_preview::{
    parse_output, DraftError, PreviewAnswer, PreviewError, PreviewRequest, ShowSpan,
};
use rasl_signal::{Frame, Payload};

use super::editor::{edits_of, not_done, problem, EditInput, EditOutcome, Refusal, NOT_WATCHED};
use super::schema::state;

/// What to preview.
#[derive(InputObject)]
pub(crate) struct PreviewInput {
    /// The files version the client last saw.
    base_version: String,
    /// An unsaved batch on the running graph, applied in memory; none: the saved files.
    #[graphql(default)]
    edits: Vec<EditInput>,
    /// `node.port`, each at most once (at most 16).
    outputs: Vec<String>,
    /// Root show seconds from a fresh start, `0 <= from <= to`.
    from: f64,
    to: f64,
    /// Sample times spread evenly over the span, both ends included (1 to 600).
    samples: i32,
}

/// Whether an output can be previewed: only a seekable one has frames.
#[derive(Enum, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Seekability {
    /// Its frames depend only on show time, settings and inputs: previewed.
    Seekable,
    /// Its frames depend on what came before (a `Smooth`, a cue stack).
    ForwardOnly,
    /// Its frames follow the outside world (sACN input, a device).
    Live,
    /// The graph has no such node, or the node no such output.
    UnknownOutput,
}

/// One output's frames.
#[derive(SimpleObject)]
pub(crate) struct PreviewOutput {
    /// `node.port`, as asked.
    output: String,
    seekability: Seekability,
    /// The payload type of its frames (`matrix`, `color:srgb`); null without a frame.
    payload_type: Option<String>,
    /// One entry per sample time, `[row][column]`; null for a sample where it made no frame
    /// (its node or one upstream failed). Null when it is not seekable.
    frames: Option<Vec<Option<Vec<Vec<f64>>>>>,
}

/// Why a preview stopped without frames, though the files and the batch were fine.
#[derive(Enum, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewStop {
    /// The frames passed the size limit: ask for fewer outputs or samples.
    TooLarge,
    /// A newer preview took its place.
    Cancelled,
    /// It failed inside rasl (a node failed to start, a bug).
    Failed,
}

/// A preview's answer.
#[derive(SimpleObject)]
pub(crate) struct PreviewOutcome {
    /// Ok when it ran; else the conflict, refused edit or build problem, as `previewEdits`
    /// answers them.
    outcome: EditOutcome,
    /// Why it stopped, when the files built but it gave no frames.
    stopped: Option<PreviewStop>,
    /// What went wrong, in words, with `stopped`.
    reason: Option<String>,
    /// The sample times, in root show seconds.
    times: Vec<f64>,
    /// One per output asked for, in the order asked.
    outputs: Vec<PreviewOutput>,
}

fn not_previewed(outcome: EditOutcome) -> PreviewOutcome {
    PreviewOutcome {
        outcome,
        stopped: None,
        reason: None,
        times: Vec::new(),
        outputs: Vec::new(),
    }
}

fn stopped(base: String, stop: PreviewStop, reason: String) -> PreviewOutcome {
    PreviewOutcome {
        stopped: Some(stop),
        reason: Some(reason),
        ..not_previewed(not_done(base, None, None))
    }
}

fn config_problem(base: String, error: &ConfigError) -> PreviewOutcome {
    not_previewed(EditOutcome {
        error: Some(problem(error)),
        ..not_done(base, None, None)
    })
}

/// `error` as an answer: the files' and the batch's problems as `previewEdits` gives them,
/// the rest as a stop.
fn failed(base: String, error: PreviewError) -> PreviewOutcome {
    match error {
        PreviewError::Draft(DraftError::Conflict { .. }) => {
            not_previewed(not_done(base, None, Some(error.to_string())))
        }
        PreviewError::Draft(DraftError::Refused { index, message }) => {
            let refusal = Refusal {
                index: super::editor::int(index),
                message,
            };
            not_previewed(not_done(base, Some(refusal), None))
        }
        PreviewError::Draft(DraftError::Unreadable(read)) => {
            config_problem(base, &ConfigError::new(read.to_string(), 0, None))
        }
        PreviewError::Draft(DraftError::Config(error)) | PreviewError::Config(error) => {
            config_problem(base, &error)
        }
        PreviewError::TooLarge { .. } => stopped(base, PreviewStop::TooLarge, error.to_string()),
        PreviewError::Superseded => stopped(base, PreviewStop::Cancelled, error.to_string()),
        PreviewError::Graph(_)
        | PreviewError::Start(_)
        | PreviewError::Panicked { .. }
        | PreviewError::WorkerStopped => stopped(base, PreviewStop::Failed, error.to_string()),
    }
}

/// A frame's values, `[row][column]`.
fn values(frame: &Frame) -> Vec<Vec<f64>> {
    match frame.payload() {
        Payload::Matrix(m) => m
            .data()
            .rows()
            .into_iter()
            .map(|row| row.iter().map(|v| f64::from(*v)).collect())
            .collect(),
        #[allow(clippy::cast_precision_loss)]
        Payload::Counter(c) => vec![vec![c.value() as f64]],
    }
}

fn answered(answer: PreviewAnswer, asked: &[String]) -> PreviewOutcome {
    let outputs = answer
        .outputs
        .into_iter()
        .zip(asked)
        .map(|(out, name)| match out.frames {
            Ok(frames) => PreviewOutput {
                output: name.clone(),
                seekability: Seekability::Seekable,
                payload_type: frames
                    .iter()
                    .flatten()
                    .next()
                    .map(|f| rasl_config::view::type_name(f.payload().payload_type())),
                frames: Some(
                    frames
                        .iter()
                        .map(|frame| frame.as_ref().map(values))
                        .collect(),
                ),
            },
            Err(refusal) => PreviewOutput {
                output: name.clone(),
                seekability: match refusal {
                    SeekRefusal::NoSuchOutput => Seekability::UnknownOutput,
                    SeekRefusal::ForwardOnly => Seekability::ForwardOnly,
                    SeekRefusal::Live => Seekability::Live,
                },
                payload_type: None,
                frames: None,
            },
        })
        .collect();
    let version = answer.version.to_string();
    PreviewOutcome {
        outcome: EditOutcome {
            ok: true,
            ..not_done(version, None, None)
        },
        stopped: None,
        reason: None,
        times: answer.times,
        outputs,
    }
}

#[derive(Default)]
pub(crate) struct PreviewMutation;

#[Object]
impl PreviewMutation {
    /// Frames of `outputs` over a span of show time from a fresh start, for the saved files
    /// or with an unsaved batch; writes nothing. A newer preview from any client stops a
    /// waiting one (`CANCELLED`). Without a watched config, refused as edits are.
    async fn preview_frames(
        &self,
        ctx: &Context<'_>,
        input: PreviewInput,
    ) -> async_graphql::Result<PreviewOutcome> {
        let state = state(ctx);
        let base = input.base_version;
        let Some(service) = state.preview() else {
            let refusal = Refusal {
                index: 0,
                message: NOT_WATCHED.to_owned(),
            };
            return Ok(not_previewed(not_done(base, Some(refusal), None)));
        };
        let edits = match edits_of(input.edits) {
            Ok(edits) => edits,
            Err(refusal) => return Ok(not_previewed(not_done(base, Some(refusal), None))),
        };
        let outputs = input
            .outputs
            .iter()
            .map(|o| parse_output(o))
            .collect::<Result<Vec<_>, _>>()?;
        let samples = usize::try_from(input.samples).unwrap_or(0);
        let span = ShowSpan::new(input.from, input.to)?;
        let request = PreviewRequest::new(base.clone(), outputs, span, samples)?.with_edits(edits);
        Ok(match service.submit(request).await {
            Ok(answer) => answered(answer, &input.outputs),
            Err(error) => failed(base, error),
        })
    }
}
