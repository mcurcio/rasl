//! What a node counts about its own work, for the metrics the web server serves
//! ([`NodeContext::report`](super::context::NodeContext::report)).
//!
//! The runtime measures every node's pulls, failures and background tasks by itself. A node
//! counts only what the runtime cannot see: the frames it hands to a device and trouble it
//! copes with instead of failing.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// What a [`Counter`] counts. The set is closed on purpose: each kind is one metric with one
/// meaning for every node type, so two types of sink can be compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NodeCount {
    /// Frames a sink's pull had to send, whatever became of them. One that was not sent was
    /// skipped, met a problem, or is on its way.
    FramesOffered,
    /// Frames a sink's I/O task handed whole to the network, for every device they were for.
    FramesSent,
    /// Frames a sink never tried to send because its I/O task was still busy with an earlier
    /// one when a newer one replaced them (or its queue was full): the sink is slower than
    /// the rate it is pulled at.
    FramesSkipped,
    /// Frames a source pushed to its outputs. The runtime counts these itself.
    FramesPushed,
    /// Times the node met trouble it carries on through, by its code: the name of the log
    /// event that reports it (`ddp_send_error`), where one does. Count it at every occurrence, not only at
    /// those the log's rate limit lets through. A pull that returns an error is counted by
    /// the runtime as a failure, not here.
    Problem(&'static str),
}

/// A count that only rises, shared between the node and the metrics that read it. Adding is
/// one atomic operation: no lock, allocation or system call, so `pull` may do it. Cheap to
/// clone, and usable from any thread.
#[derive(Debug, Clone, Default)]
pub struct Counter(Arc<AtomicU64>);

impl Counter {
    /// Count one more.
    pub fn inc(&self) {
        self.add(1);
    }

    /// Count `n` more.
    pub fn add(&self, n: u64) {
        self.0.fetch_add(n, Ordering::Relaxed);
    }

    /// The count so far.
    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// The trouble a node counts, one [`Counter`] per code, declared when the node is made so
/// that counting allocates nothing and every code is reported from the start, at 0. Cheap to
/// clone; clones count together.
#[derive(Debug, Clone, Default)]
pub struct Problems(Arc<[(&'static str, Counter)]>);

impl Problems {
    /// Counters for `codes`.
    pub fn new(codes: &[&'static str]) -> Self {
        Self(codes.iter().map(|c| (*c, Counter::default())).collect())
    }

    /// Count one more `code`, from any thread.
    ///
    /// # Panics
    /// In a debug build, if `code` was not declared (a release build does not count it).
    pub fn count(&self, code: &str) {
        let declared = self.0.iter().find(|(c, _)| *c == code);
        debug_assert!(declared.is_some(), "undeclared problem {code}");
        if let Some((_, counter)) = declared {
            counter.inc();
        }
    }

    /// How many times `code` was counted.
    pub fn get(&self, code: &str) -> u64 {
        self.0
            .iter()
            .find(|(c, _)| *c == code)
            .map_or(0, |(_, counter)| counter.get())
    }

    /// Report every code as `ctx`'s node's ([`NodeCount::Problem`]); call it in `start`.
    pub fn report(&self, ctx: &super::context::NodeContext) {
        for (code, counter) in self.0.iter() {
            ctx.report(NodeCount::Problem(code), counter);
        }
    }
}
