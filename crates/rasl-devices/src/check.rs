//! Device capability checks: at start a device node asks each target what it is, off the
//! show thread, and compares that with what the node will send it (design "Rust rasl:
//! remaining features", section 3). Rust only.
//!
//! The check runs in a background task the node starts; it never delays the node's start
//! or the show. Each target gets [`CHECK_TIMEOUT`] to answer; one that does not is logged
//! once and kept. Under [`CheckMode::Refuse`] a target whose answer fails the check is
//! dropped from the node's sends ([`Gates`]); the node's other targets go on. A device the
//! table does not know is logged once and never refused.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;

use crate::common::SinkStats;

/// How long a target has to answer.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(2);

/// What a node does with a capability check (its `check` setting).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CheckMode {
    /// Check, and log a target that fails (the default).
    #[default]
    Warn,
    /// Check, log, and stop sending to a target that fails.
    Refuse,
    /// Do not check.
    Off,
}

/// What a check found out about one target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// It can show what the node sends.
    Fits(String),
    /// It answered, but is not in the table: logged once, never refused.
    Unknown(String),
    /// It cannot show what the node sends, and why.
    Fails(String),
    /// It did not answer in time.
    Silent,
}

/// Per target: whether it was refused. The sending task skips a refused target; the check
/// task sets the flag.
#[derive(Debug, Clone, Default)]
pub struct Gates(Arc<[AtomicBool]>);

impl Gates {
    /// `n` targets, none refused.
    pub fn new(n: usize) -> Self {
        Self((0..n).map(|_| AtomicBool::new(false)).collect())
    }

    /// Whether target `i` was refused.
    pub fn refused(&self, i: usize) -> bool {
        self.0.get(i).is_some_and(|g| g.load(Ordering::Relaxed))
    }

    /// Refuse target `i`.
    pub fn refuse(&self, i: usize) {
        if let Some(g) = self.0.get(i) {
            g.store(true, Ordering::Relaxed);
        }
    }
}

/// A check's problems, by their log events' names, for the sinks that count them.
pub(crate) const UNKNOWN: &str = "device_check_unknown";
/// The device did not answer.
pub(crate) const NO_ANSWER: &str = "device_check_no_answer";
/// The device does not fit the sink.
pub(crate) const FAILED: &str = "device_check_failed";
/// A frame that went nowhere because the check refused every target it was for.
pub(crate) const REFUSED: &str = "device_check_refused";

/// Count (on `stats`) and log `verdict` for target `what` of `node` and, under [`CheckMode::Refuse`], refuse a
/// failing target `i` in `gates`.
pub(crate) fn apply(
    mode: CheckMode,
    span: &tracing::Span,
    what: &str,
    i: usize,
    verdict: &Verdict,
    gates: &Gates,
    stats: &SinkStats,
) {
    match verdict {
        Verdict::Fits(device) => {
            tracing::info!(parent: span, event = "device_check_passed", target = %what, device = %device);
        }
        Verdict::Unknown(device) => {
            stats.met(UNKNOWN);
            tracing::warn!(parent: span, event = "device_check_unknown", target = %what, device = %device,
                note = "not in the table; not refused");
        }
        Verdict::Silent => {
            stats.met(NO_ANSWER);
            tracing::warn!(parent: span, event = "device_check_no_answer", target = %what,
                timeout_s = CHECK_TIMEOUT.as_secs_f64());
        }
        Verdict::Fails(why) => {
            stats.met(FAILED);
            let refused = mode == CheckMode::Refuse;
            tracing::warn!(parent: span, event = "device_check_failed", target = %what, reason = %why, refused);
            if refused {
                gates.refuse(i);
            }
        }
    }
}
