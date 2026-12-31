//! What the runtime measures about each node object, for the metrics the web server serves:
//! how long its pulls take, how they fail, what its background tasks cost, and what the node
//! counts itself ([`rasl_graph::NodeCount`]).
//!
//! The numbers live in the node object's ledger cell (`crate::ledger`) and nowhere else.
//! Whoever does the work writes them where it happens (the show thread its pulls, tokio
//! workers the background tasks) with relaxed atomic operations: no lock, allocation or
//! system call. A reader loads them whenever it asks ([`crate::RuntimeHandle::node_measures`])
//! and the show never notices. Numbers read while a pull is being recorded may disagree by
//! that one pull (its bucket counted, its time not yet added); each only ever rises.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rasl_graph::{Counter, NodeCount};

use crate::ledger::NodeState;

/// The upper bounds of the pull-time buckets, in nanoseconds: 5 µs to 50 ms, in steps of 1,
/// 2.5 and 5. A node takes microseconds, and one that takes 50 ms has used a whole tick at
/// 20 Hz.
const PULL_BOUNDS_NS: [u64; 13] = [
    5_000, 10_000, 25_000, 50_000, 100_000, 250_000, 500_000, 1_000_000, 2_500_000, 5_000_000,
    10_000_000, 25_000_000, 50_000_000,
];

/// Why a pull failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FailureCause {
    /// An input could not take the frame its source wrote: the node never ran.
    Input,
    /// The node's `pull` returned an error.
    Pull,
    /// The node panicked, or filling its inputs did.
    Panic,
}

impl FailureCause {
    /// Every cause.
    pub const ALL: [Self; 3] = [Self::Input, Self::Pull, Self::Panic];

    /// The cause's name in `snake_case`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Pull => "pull",
            Self::Panic => "panic",
        }
    }
}

/// How many durations were at most how long, and their sum.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Durations {
    /// Each bucket's upper bound in seconds and how many durations were at most that long
    /// (cumulative), shortest first. Longer ones are only in `count`.
    pub buckets: Vec<(f64, u64)>,
    /// How many durations there were.
    pub count: u64,
    /// Their sum, seconds.
    pub sum_seconds: f64,
}

/// Counts durations in fixed buckets, with one writer at a time (the show thread) and any
/// number of readers.
#[derive(Debug, Default)]
struct DurationMeter {
    /// One per bound of [`PULL_BOUNDS_NS`], then one for everything longer; not cumulative.
    buckets: [AtomicU64; PULL_BOUNDS_NS.len() + 1],
    sum_ns: AtomicU64,
}

/// Add to a value only this thread writes: a load and a store, cheaper than an atomic add.
fn add_as_only_writer(value: &AtomicU64, n: u64) {
    value.store(
        value.load(Ordering::Relaxed).wrapping_add(n),
        Ordering::Relaxed,
    );
}

fn nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

fn seconds(ns: &AtomicU64) -> f64 {
    ns.load(Ordering::Relaxed) as f64 / 1e9
}

impl DurationMeter {
    fn record(&self, duration: Duration) {
        let ns = nanos(duration);
        let bucket = PULL_BOUNDS_NS.partition_point(|bound| *bound < ns);
        add_as_only_writer(&self.buckets[bucket], 1);
        add_as_only_writer(&self.sum_ns, ns);
    }

    fn read(&self) -> Durations {
        let mut count = 0;
        let mut buckets = Vec::with_capacity(PULL_BOUNDS_NS.len());
        for (i, bucket) in self.buckets.iter().enumerate() {
            count += bucket.load(Ordering::Relaxed);
            if let Some(bound) = PULL_BOUNDS_NS.get(i) {
                buckets.push((*bound as f64 / 1e9, count));
            }
        }
        Durations {
            buckets,
            count,
            sum_seconds: seconds(&self.sum_ns),
        }
    }
}

/// One node object's measurements, in its ledger cell.
#[derive(Debug, Default)]
pub(crate) struct Meters {
    pulls: DurationMeter,
    inputs_ns: AtomicU64,
    /// By [`FailureCause`], in the order of [`FailureCause::ALL`].
    failures: [AtomicU64; FailureCause::ALL.len()],
    /// The runtime's clock at the last failed pull, as f64 bits; 0 before the first.
    failed_at: AtomicU64,
    abandoned: AtomicU64,
    background_ns: AtomicU64,
    task_panics: AtomicU64,
    /// Frames pushed to the node's outputs, reported if it has a pushed output.
    pub(crate) pushed: Counter,
    /// The counters the node reported, by kind. Locked by a node's start and by readers,
    /// never by a pull.
    counters: Mutex<Vec<(NodeCount, Counter)>>,
}

impl Meters {
    /// A pull took `whole`, `inputs` of it filling the input ports, whether or not it failed.
    pub(crate) fn pulled(&self, whole: Duration, inputs: Duration) {
        self.pulls.record(whole);
        add_as_only_writer(&self.inputs_ns, nanos(inputs));
    }

    /// A pull failed at `at` on the runtime's clock.
    pub(crate) fn failed(&self, cause: FailureCause, at: f64) {
        add_as_only_writer(&self.failures[cause as usize], 1);
        self.failed_at.store(at.to_bits(), Ordering::Relaxed);
    }

    /// A pull did not happen because a node upstream failed.
    pub(crate) fn abandoned(&self) {
        add_as_only_writer(&self.abandoned, 1);
    }

    /// A background task ran for `busy` without yielding. From any thread.
    pub(crate) fn polled(&self, busy: Duration) {
        self.background_ns.fetch_add(nanos(busy), Ordering::Relaxed);
    }

    /// A background task panicked. From any thread.
    pub(crate) fn task_panicked(&self) {
        self.task_panics.fetch_add(1, Ordering::Relaxed);
    }

    /// Read `counter` as the node's `count`, in place of any it reported before.
    pub(crate) fn report(&self, count: NodeCount, counter: Counter) {
        let mut counters = self.counters();
        match counters.iter_mut().find(|(kind, _)| *kind == count) {
            Some((_, reported)) => *reported = counter,
            None => counters.push((count, counter)),
        }
    }

    fn counters(&self) -> std::sync::MutexGuard<'_, Vec<(NodeCount, Counter)>> {
        self.counters.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The numbers now, as `node`'s in `state`.
    pub(crate) fn read(&self, node: &Arc<str>, state: NodeState) -> NodeMeasures {
        let mut counters: Vec<(NodeCount, u64)> =
            self.counters().iter().map(|(k, c)| (*k, c.get())).collect();
        counters.sort_unstable_by_key(|(kind, _)| *kind);
        let failed_at = f64::from_bits(self.failed_at.load(Ordering::Relaxed));
        let failures = FailureCause::ALL
            .map(|cause| (cause, self.failures[cause as usize].load(Ordering::Relaxed)));
        NodeMeasures {
            node: Arc::clone(node),
            state,
            pulls: self.pulls.read(),
            input_seconds: seconds(&self.inputs_ns),
            background_seconds: seconds(&self.background_ns),
            last_failure_at: failures.iter().any(|(_, n)| *n > 0).then_some(failed_at),
            failures,
            abandoned: self.abandoned.load(Ordering::Relaxed),
            task_panics: self.task_panics.load(Ordering::Relaxed),
            disabled: 0,
            start_failures: 0,
            counters,
        }
    }
}

/// What one node of the running plan has cost and how it has failed, since its node object
/// was made: a restart (a plan update that rebuilds the node) starts again from 0.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeMeasures {
    /// The node's id.
    pub node: Arc<str>,
    /// Where it is now.
    pub state: NodeState,
    /// How long each of its pulls took on the show thread, failed ones included, in wall
    /// time: filling its input ports and running its `pull`, not the nodes that feed it.
    pub pulls: Durations,
    /// The part of `pulls` spent filling its input ports (routing, slicing, merging and
    /// converting its sources' frames), seconds.
    pub input_seconds: f64,
    /// How long its background tasks have run off the show thread, in wall time, not
    /// counting their waits, seconds. Work it hands to a resource it shares with other
    /// nodes, or to a thread of its own, is not in it.
    pub background_seconds: f64,
    /// Its failed pulls, by cause.
    pub failures: [(FailureCause, u64); FailureCause::ALL.len()],
    /// When a pull last failed, on the runtime's clock ([`crate::RuntimeHandle::now`]);
    /// `None` if none has.
    pub last_failure_at: Option<f64>,
    /// Pulls that did not happen because a node upstream had just failed.
    pub abandoned: u64,
    /// Background tasks that panicked.
    pub task_panics: u64,
    /// Times it was disabled for failing too often in a row.
    pub disabled: u64,
    /// Failed starts.
    pub start_failures: u64,
    /// What the node counts itself, by kind, for each kind it reports.
    pub counters: Vec<(NodeCount, u64)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_a_duration_is_counted_in_every_bucket_at_least_as_long() {
        let meter = DurationMeter::default();
        for us in [5, 6, 60_000] {
            meter.record(Duration::from_micros(us));
        }
        let read = meter.read();
        assert_eq!(read.buckets[0], (5e-6, 1), "a bound holds its own value");
        assert_eq!(read.buckets[1], (1e-5, 2));
        assert_eq!(read.buckets[12], (0.05, 2), "60 ms is past the last bound");
        assert_eq!(read.count, 3);
        assert!((read.sum_seconds - 0.060_011).abs() < 1e-12);
    }

    #[test]
    fn test_a_kind_reported_again_replaces_its_counter() {
        let meters = Meters::default();
        let (first, second) = (Counter::default(), Counter::default());
        first.add(5);
        meters.report(NodeCount::Problem("late"), first);
        meters.report(NodeCount::FramesSent, Counter::default());
        meters.report(NodeCount::Problem("late"), second.clone());
        second.add(3);
        let read = meters.read(&"a".into(), NodeState::Running);
        assert_eq!(
            read.counters,
            [(NodeCount::FramesSent, 0), (NodeCount::Problem("late"), 3)]
        );
    }

    #[test]
    fn test_a_node_that_never_failed_has_no_failure_time() {
        let meters = Meters::default();
        let read = || meters.read(&"a".into(), NodeState::Running);
        assert_eq!(read().last_failure_at, None);
        meters.failed(FailureCause::Panic, 0.0);
        assert_eq!(read().last_failure_at, Some(0.0));
        assert_eq!(read().failures[2], (FailureCause::Panic, 1));
    }
}
