//! A preview request, checked when it is made.

use std::collections::HashSet;
use std::sync::Arc;

use rasl_config::edit::Edit;
use rasl_graph::PortKey;

/// The most outputs one request may ask for.
pub const MAX_OUTPUTS: usize = 16;
/// The most sample times one request may ask for.
pub const MAX_SAMPLES: usize = 600;
/// The most payload bytes a preview's frames may hold, over every output: a job past it
/// stops with [`crate::PreviewError::TooLarge`]. A placeholder (8 MiB), to measure.
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// A span of root show time, in seconds from a fresh start (every clock at 0 at the
/// files' rates). Finite, `0 <= from <= to`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShowSpan {
    from: f64,
    to: f64,
}

impl ShowSpan {
    /// The span from `from` to `to` seconds.
    ///
    /// # Errors
    /// [`RequestError::Span`] unless both are finite and `0 <= from <= to`.
    pub fn new(from: f64, to: f64) -> Result<Self, RequestError> {
        if from.is_finite() && to.is_finite() && 0.0 <= from && from <= to {
            Ok(Self { from, to })
        } else {
            Err(RequestError::Span { from, to })
        }
    }
}

/// What to preview. Holds only what its checks allow.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewRequest {
    base: String,
    outputs: Vec<PortKey>,
    /// Strictly increasing, worked out once by `new`: every tick a job makes is accepted
    /// (`rasl_runtime::Ticker::tick` refuses one that is not after the last).
    times: Vec<f64>,
    /// An unsaved edit batch on the running graph, applied in memory; empty: the files as
    /// saved.
    edits: Vec<Edit>,
}

impl PreviewRequest {
    /// Frames of `outputs` (no repeats) at `samples` times spread evenly over `span`, both
    /// ends included (one sample: at `span`'s start), from the saved files if their version
    /// is still `base` (the version the client last saw, as it sent it); with
    /// [`Self::with_edits`], from those files with an unsaved batch applied.
    ///
    /// # Errors
    /// [`RequestError`]: no outputs, more than [`MAX_OUTPUTS`], a repeated output, samples
    /// not in `1..=MAX_SAMPLES`, more than one sample over an empty span, or sample times
    /// that are not strictly increasing (a span too short for its samples to differ in
    /// `f64`: [`RequestError::TimesNotIncreasing`]).
    pub fn new(
        base: String,
        outputs: Vec<PortKey>,
        span: ShowSpan,
        samples: usize,
    ) -> Result<Self, RequestError> {
        if outputs.is_empty() {
            return Err(RequestError::NoOutputs);
        }
        if outputs.len() > MAX_OUTPUTS {
            return Err(RequestError::TooManyOutputs {
                asked: outputs.len(),
            });
        }
        let mut seen = HashSet::new();
        for (node, port) in &outputs {
            if !seen.insert((node, port)) {
                return Err(RequestError::Repeated(format!("{node}.{port}")));
            }
        }
        let ShowSpan { from, to } = span;
        if samples == 0 || samples > MAX_SAMPLES || (from == to && samples > 1) {
            return Err(RequestError::Samples { asked: samples });
        }
        let times: Vec<f64> = if samples == 1 {
            vec![from]
        } else {
            let last = (samples - 1) as f64;
            (0..samples)
                .map(|i| {
                    if i + 1 == samples {
                        to
                    } else {
                        from + (to - from) * (i as f64 / last)
                    }
                })
                .collect()
        };
        for pair in times.windows(2) {
            if pair[1] <= pair[0] {
                return Err(RequestError::TimesNotIncreasing {
                    at: pair[1],
                    previous: pair[0],
                });
            }
        }
        Ok(Self {
            base,
            outputs,
            times,
            edits: Vec::new(),
        })
    }

    /// The same request, previewing the files at its base with `edits` (an unsaved batch on
    /// the running graph) applied in memory. Nothing is written.
    #[must_use]
    pub fn with_edits(mut self, edits: Vec<Edit>) -> Self {
        self.edits = edits;
        self
    }

    /// The sample times in root show seconds, strictly increasing.
    pub fn times(&self) -> &[f64] {
        &self.times
    }

    /// The files version the client last saw, as it sent it.
    pub(crate) fn base(&self) -> &str {
        &self.base
    }

    /// The unsaved edit batch; empty for the files as saved.
    pub(crate) fn edits(&self) -> &[Edit] {
        &self.edits
    }

    /// The outputs asked for, in order, none twice.
    pub(crate) fn outputs(&self) -> &[PortKey] {
        &self.outputs
    }
}

/// `node.port` (the API's output name; a nested node's id has `/` in it, never `.`) as
/// the plan's key.
///
/// # Errors
/// [`RequestError::OutputName`] when there is no `.`, or either side is empty.
pub fn parse_output(text: &str) -> Result<PortKey, RequestError> {
    match text.rsplit_once('.') {
        Some((node, port)) if !node.is_empty() && !port.is_empty() => {
            Ok((Arc::from(node), Arc::from(port)))
        }
        _ => Err(RequestError::OutputName(text.to_owned())),
    }
}

/// Why a request was refused before any work. Each message says what to change.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum RequestError {
    /// No output asked for.
    #[error("ask for at least one output")]
    NoOutputs,
    /// Too many outputs.
    #[error("{asked} outputs asked for; at most {MAX_OUTPUTS}")]
    TooManyOutputs {
        /// How many.
        asked: usize,
    },
    /// An output asked for twice.
    #[error("output {0} asked for twice")]
    Repeated(String),
    /// Not `node.port`.
    #[error("'{0}' is not an output name: write node.port")]
    OutputName(String),
    /// Samples out of range, or several over an empty span.
    #[error("{asked} samples asked for; between 1 and {MAX_SAMPLES}, and 1 when from equals to")]
    Samples {
        /// How many.
        asked: usize,
    },
    /// Two sample times in a row are equal once worked out in `f64` (the span is too short
    /// for that many samples): the same refusal as `rasl_runtime::TickOrderError`, made
    /// before any work.
    #[error("sample at {at} s is not after the one before it at {previous} s: ask for fewer samples or a longer span")]
    TimesNotIncreasing {
        /// The later sample's time.
        at: f64,
        /// The earlier one's.
        previous: f64,
    },
    /// The span is not finite, starts before 0 or ends before it starts.
    #[error("show time from {from} to {to} s: both finite, 0 <= from <= to")]
    Span {
        /// Start asked.
        from: f64,
        /// End asked.
        to: f64,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(text: &str) -> PortKey {
        parse_output(text).unwrap()
    }

    fn request(
        outputs: &[&str],
        from: f64,
        to: f64,
        samples: usize,
    ) -> Result<PreviewRequest, RequestError> {
        PreviewRequest::new(
            "v".into(),
            outputs.iter().map(|o| out(o)).collect(),
            ShowSpan::new(from, to)?,
            samples,
        )
    }

    #[test]
    fn samples_spread_evenly_over_the_span_both_ends_included() {
        assert_eq!(
            request(&["a.out"], 1.0, 2.0, 5).unwrap().times(),
            [1.0, 1.25, 1.5, 1.75, 2.0]
        );
        assert_eq!(request(&["a.out"], 3.0, 3.0, 1).unwrap().times(), [3.0]);
        assert_eq!(request(&["a.out"], 3.0, 9.0, 1).unwrap().times(), [3.0]);
    }

    #[test]
    fn each_limit_is_refused_before_any_work() {
        assert_eq!(request(&[], 0.0, 1.0, 2), Err(RequestError::NoOutputs));
        let many: Vec<String> = (0..=MAX_OUTPUTS).map(|i| format!("n{i}.out")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert_eq!(
            request(&many, 0.0, 1.0, 2),
            Err(RequestError::TooManyOutputs {
                asked: MAX_OUTPUTS + 1
            })
        );
        assert_eq!(
            request(&["a.out", "a.out"], 0.0, 1.0, 2),
            Err(RequestError::Repeated("a.out".into()))
        );
        assert_eq!(
            request(&["a.out"], 0.0, 1.0, 0),
            Err(RequestError::Samples { asked: 0 })
        );
        assert_eq!(
            request(&["a.out"], 0.0, 1.0, MAX_SAMPLES + 1),
            Err(RequestError::Samples {
                asked: MAX_SAMPLES + 1
            })
        );
        assert_eq!(
            request(&["a.out"], 1.0, 1.0, 2),
            Err(RequestError::Samples { asked: 2 })
        );
        assert!(request(&["a.out"], 0.0, 1.0, MAX_SAMPLES).is_ok());
        assert_eq!(
            request(&["a.out"], 2.0, 1.0, 2),
            Err(RequestError::Span { from: 2.0, to: 1.0 })
        );
        assert!(matches!(
            request(&["a.out"], -1.0, 1.0, 2),
            Err(RequestError::Span { .. })
        ));
        assert!(matches!(
            request(&["a.out"], 0.0, f64::INFINITY, 2),
            Err(RequestError::Span { .. })
        ));
        assert!(matches!(
            request(&["a.out"], f64::NAN, 1.0, 2),
            Err(RequestError::Span { .. })
        ));
    }

    #[test]
    fn a_span_too_short_for_its_samples_is_refused() {
        let from = 1.0e9;
        let to = from + 1.0e-6;
        assert!(matches!(
            request(&["a.out"], from, to, 600),
            Err(RequestError::TimesNotIncreasing { .. })
        ));
    }

    #[test]
    fn an_output_is_named_node_dot_port() {
        assert_eq!(out("left/w.out"), (Arc::from("left/w"), Arc::from("out")));
        for bad in ["out", ".out", "a.", ""] {
            assert_eq!(parse_output(bad), Err(RequestError::OutputName(bad.into())));
        }
    }
}
