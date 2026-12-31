//! Every node object a runtime made, as the control side accounts for it: where it is
//! ([`NodeEvent`]: its state, its latest transition and its counts) and how many of its
//! background tasks are alive.
//!
//! Each [`NodeRuntime`](crate::NodeRuntime) holds one [`NodeCell`], made with it on the
//! control side ([`Ledger::enter`]). Whoever acts on the node writes the cell: the show
//! thread when a pull fails, a node recovers or is disabled, or a swap applies new settings;
//! the control side when the node starts, fails to start or stops. A write is a few atomic
//! operations on the cell (its state, kind, failure run and sequence number in one word,
//! so they are never read torn; monotone counters beside it) and one store into the
//! ledger's dirty mark: no allocation, lock or system call, so the show thread writes it
//! inside a tick.
//!
//! A cell keeps only the latest state (a latest-value cell): the control side drains the
//! dirty cells on a timer ([`Ledger::drain`], every [`crate::Runtime::EVENT_INTERVAL`]) and
//! sends one [`NodeEvent`] per changed node on a tokio broadcast channel, saying how many
//! transitions it folded together. Each event carries the node's state and counts, so what
//! coalescing hides (a disable that an update then cleared, a recovery between two
//! failures) still shows in the counts. A node failing every tick at 100 Hz costs
//! subscribers one message per drain, and the last word on a node always arrives: a write
//! that races a drain marks the cell again, for the next one.
//!
//! The cells also make the leak check possible ([`crate::testing::assert_released`]): a cell
//! outlives its node while anything still holds the node's context or one of its background
//! tasks runs, and every node object ever made is listed until it is freed.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;

use crate::clock::Clock;
use crate::measure::{FailureCause, Meters, NodeMeasures};

/// What happened to a node: the transition a [`NodeEvent`] reports last.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeEventKind {
    /// Its `start` succeeded: when the run began, in a plan update, or on a retry.
    Started,
    /// Its `start` failed; the runtime retries it (1, 2, 4 ... seconds apart).
    StartFailed,
    /// A pull failed (or filling its inputs did).
    Failed,
    /// A pull succeeded after failures.
    Recovered,
    /// It failed too many times in a row and is no longer pulled, until a plan update gives
    /// it new settings.
    Disabled,
    /// It took new settings in place (`Node::apply_update`).
    UpdateApplied,
    /// Applying new settings in place panicked; it runs on with what the panic left.
    UpdateFailed,
    /// It refused new settings (`Node::check_update`), so the whole plan update was
    /// refused and the old plan runs on.
    UpdateRefused,
    /// It was stopped.
    Stopped,
}

impl NodeEventKind {
    const ALL: [Self; 9] = [
        Self::Started,
        Self::StartFailed,
        Self::Failed,
        Self::Recovered,
        Self::Disabled,
        Self::UpdateApplied,
        Self::UpdateFailed,
        Self::UpdateRefused,
        Self::Stopped,
    ];

    /// The kind's name in `snake_case`, as an API would show it (`"start_failed"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::StartFailed => "start_failed",
            Self::Failed => "failed",
            Self::Recovered => "recovered",
            Self::Disabled => "disabled",
            Self::UpdateApplied => "update_applied",
            Self::UpdateFailed => "update_failed",
            Self::UpdateRefused => "update_refused",
            Self::Stopped => "stopped",
        }
    }

    fn code(self) -> u64 {
        Self::ALL.iter().position(|k| *k == self).expect("listed") as u64 + 1
    }

    fn from_code(code: u64) -> Option<Self> {
        code.checked_sub(1)
            .and_then(|i| Self::ALL.get(usize::try_from(i).ok()?).copied())
    }
}

impl std::fmt::Display for NodeEventKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a node object is now, as an editor would draw it without knowing its history.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeState {
    /// Made, not yet started.
    Created,
    /// Started, and its last pull (if any) succeeded.
    Running,
    /// Started, and its last pull failed.
    Failing,
    /// Not pulled after too many failures in a row, until new settings arrive.
    Disabled,
    /// Its start failed and is being retried.
    StartFailed,
    /// Stopped.
    Stopped,
}

impl NodeState {
    /// Every state.
    pub const ALL: [Self; 6] = [
        Self::Created,
        Self::Running,
        Self::Failing,
        Self::Disabled,
        Self::StartFailed,
        Self::Stopped,
    ];

    /// The state's name in `snake_case` (`"start_failed"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Running => "running",
            Self::Failing => "failing",
            Self::Disabled => "disabled",
            Self::StartFailed => "start_failed",
            Self::Stopped => "stopped",
        }
    }

    fn code(self) -> u64 {
        Self::ALL.iter().position(|s| *s == self).expect("listed") as u64
    }

    fn from_code(code: u64) -> Self {
        usize::try_from(code)
            .ok()
            .and_then(|i| Self::ALL.get(i).copied())
            .unwrap_or(Self::Created)
    }

    /// The state after `kind` happens in this one.
    fn after(self, kind: NodeEventKind) -> Self {
        use NodeEventKind as K;
        match kind {
            K::Started | K::Recovered => Self::Running,
            K::StartFailed => Self::StartFailed,
            K::Failed => Self::Failing,
            K::Disabled => Self::Disabled,
            // A running node given new settings is enabled again and its run of failures
            // ends (`Show::swap`), whether applying them worked or panicked; an unstarted
            // one stays unstarted
            K::UpdateApplied | K::UpdateFailed => match self {
                Self::Failing | Self::Disabled => Self::Running,
                other => other,
            },
            K::UpdateRefused => self,
            K::Stopped => Self::Stopped,
        }
    }
}

impl std::fmt::Display for NodeState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How often each transition has happened to a node object, since it was made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NodeCounts {
    /// Failed pulls.
    pub failures: u64,
    /// Successful pulls that ended a run of failures.
    pub recoveries: u64,
    /// Times it was disabled.
    pub disabled: u64,
    /// New settings it took in place (applied or panicked).
    pub updates: u64,
    /// Failed starts.
    pub start_failures: u64,
}

/// One node object's state, as subscribers get it ([`crate::RuntimeHandle::events`]) and as
/// [`crate::RuntimeHandle::node_states`] reads it. Self-contained: a client that missed
/// earlier events can draw the node from the latest one alone.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeEvent {
    /// The node's id.
    pub node: Arc<str>,
    /// Which object of that id: a restart replaces a node with a new object under the same
    /// id and a higher instance (counted from 1 per runtime). Events of an older instance
    /// (the replaced node's `Stopped`) are about an object that has left the plan.
    pub instance: u64,
    /// Where the node is now.
    pub state: NodeState,
    /// The latest transition, the one that set `state`.
    pub kind: NodeEventKind,
    /// Failures in a row: for [`NodeEventKind::Recovered`], the run it ended; 0 when a
    /// transition ended or did not touch a run. At most 2^24 - 1.
    pub consecutive_failures: u32,
    /// Every transition so far, counted by kind. Read after `state`, so they may already
    /// include a transition that a later event reports.
    pub counts: NodeCounts,
    /// How many transitions happened since the previous event about this object (1, or
    /// more when several happened between two drains); 0 in a snapshot.
    pub coalesced: u64,
    /// This object's transition count when `state` was set: it orders events about one
    /// `(node, instance)`, across drains too. Not comparable between nodes. It wraps after
    /// 2^32 transitions (50 days of failing at 1 kHz): compare two as serial numbers
    /// (RFC 1982), `b.wrapping_sub(a) as i32 > 0` for "b is later".
    pub seq: u32,
    /// When the latest transition was recorded, in seconds on the runtime's clock (the
    /// clock frames are stamped on, [`rasl_graph::TickContext::wall_time`]); 0 for a ledger
    /// with no clock. Read after `state`, so it may belong to a transition after `kind`.
    pub at: f64,
}

/// What every cell of one ledger shares.
#[derive(Default)]
struct Shared {
    /// Set by a write; cleared by the drain that reads it.
    dirty: AtomicBool,
    /// The runtime's clock, read by each write for its time stamp.
    clock: Option<Arc<dyn Clock>>,
}

const FAILURE_BITS: u32 = 24;
const FAILURE_MAX: u32 = (1 << FAILURE_BITS) - 1;

/// One node object's account: its state, its counts and its live background tasks.
pub(crate) struct NodeCell {
    node: Arc<str>,
    instance: u64,
    /// The latest transition, in one word so it is never read torn: its sequence number in
    /// bits 32..64, the state's code in 28..32, the kind's in 24..28, the failures in a row
    /// in 0..24.
    word: AtomicU64,
    failures: AtomicU64,
    recoveries: AtomicU64,
    disabled: AtomicU64,
    updates: AtomicU64,
    start_failures: AtomicU64,
    /// The latest transition's time, as f64 bits (see [`NodeEvent::at`]).
    at: AtomicU64,
    /// Writes since the last drain.
    writes: AtomicU64,
    /// The sequence number the drain last sent (the drain's own; see [`NodeCell::take`]).
    sent_seq: AtomicU64,
    /// Background tasks started through the node's context and not yet dropped.
    tasks: AtomicUsize,
    /// Whether the node is one the show runs: set when it joins the running plan, cleared
    /// when a swap takes it out.
    in_show: AtomicBool,
    /// What the runtime measures about it.
    pub(crate) meters: Meters,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for NodeCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeCell")
            .field("node", &self.node)
            .field("instance", &self.instance)
            .finish_non_exhaustive()
    }
}

impl NodeCell {
    /// Record that `kind` happened. Atomic loads and stores only: safe on the show thread,
    /// inside a tick.
    ///
    /// One writer at a time per cell: the control side before it hands the node to the show
    /// and after it comes back, the show in between (the handoff queues order them).
    pub(crate) fn record(&self, kind: NodeEventKind, consecutive_failures: u32) {
        self.count(kind);
        if let Some(clock) = &self.shared.clock {
            self.at.store(clock.now().to_bits(), Ordering::Relaxed);
        }
        self.write(kind, consecutive_failures);
    }

    /// Record a pull that failed for `cause`. As [`NodeCell::record`] otherwise, which says
    /// what state it left the node in.
    pub(crate) fn pull_failed(&self, cause: FailureCause) {
        let at = self.shared.clock.as_ref().map_or(0.0, |c| c.now());
        self.meters.failed(cause, at);
    }

    /// The node joined the plan the show runs, or left it.
    pub(crate) fn set_in_show(&self, in_show: bool) {
        self.in_show.store(in_show, Ordering::Release);
    }

    fn measures(&self) -> NodeMeasures {
        let word = self.word.load(Ordering::Acquire);
        NodeMeasures {
            disabled: self.disabled.load(Ordering::Relaxed),
            start_failures: self.start_failures.load(Ordering::Relaxed),
            ..self
                .meters
                .read(&self.node, NodeState::from_code((word >> 28) & 0xf))
        }
    }

    /// Say again that `kind` holds, without counting it as a new transition: a node still
    /// disabled from an earlier run, started again. As [`NodeCell::record`] otherwise.
    pub(crate) fn restate(&self, kind: NodeEventKind, consecutive_failures: u32) {
        self.write(kind, consecutive_failures);
    }

    fn count(&self, kind: NodeEventKind) {
        let counter = match kind {
            NodeEventKind::Failed => Some(&self.failures),
            NodeEventKind::Recovered => Some(&self.recoveries),
            NodeEventKind::Disabled => {
                // The failure that disabled it is a failure too
                self.failures.fetch_add(1, Ordering::Relaxed);
                Some(&self.disabled)
            }
            NodeEventKind::UpdateApplied | NodeEventKind::UpdateFailed => Some(&self.updates),
            NodeEventKind::StartFailed => Some(&self.start_failures),
            _ => None,
        };
        if let Some(counter) = counter {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn write(&self, kind: NodeEventKind, consecutive_failures: u32) {
        let old = self.word.load(Ordering::Relaxed);
        let seq = (old >> 32).wrapping_add(1) & u64::from(u32::MAX);
        let state = NodeState::from_code((old >> 28) & 0xf).after(kind);
        let failures = u64::from(consecutive_failures.min(FAILURE_MAX));
        self.word.store(
            (seq << 32) | (state.code() << 28) | (kind.code() << 24) | failures,
            Ordering::Release,
        );
        // Publishes the stores above to the drain that reads `writes`
        self.writes.fetch_add(1, Ordering::Release);
        self.shared.dirty.store(true, Ordering::Release);
    }

    /// The node's instance number (see [`NodeEvent::instance`]).
    pub(crate) fn instance(&self) -> u64 {
        self.instance
    }

    /// The node's id.
    pub(crate) fn node(&self) -> &Arc<str> {
        &self.node
    }

    /// Background tasks of this node still alive.
    pub(crate) fn tasks(&self) -> usize {
        self.tasks.load(Ordering::Acquire)
    }

    /// Count a background task until the returned guard drops (when the task finishes, or
    /// its future is dropped after an abort). Moved into the task's future.
    pub(crate) fn task_started(self: &Arc<Self>) -> TaskGuard {
        self.tasks.fetch_add(1, Ordering::AcqRel);
        TaskGuard(Arc::clone(self))
    }

    /// The cell, with its latest `word`, as an event that folds `coalesced` transitions;
    /// `None` before the first.
    fn read(&self, word: u64, coalesced: u64) -> Option<NodeEvent> {
        let kind = NodeEventKind::from_code((word >> 24) & 0xf)?;
        Some(NodeEvent {
            node: Arc::clone(&self.node),
            instance: self.instance,
            state: NodeState::from_code((word >> 28) & 0xf),
            kind,
            consecutive_failures: (word as u32) & FAILURE_MAX,
            counts: NodeCounts {
                failures: self.failures.load(Ordering::Relaxed),
                recoveries: self.recoveries.load(Ordering::Relaxed),
                disabled: self.disabled.load(Ordering::Relaxed),
                updates: self.updates.load(Ordering::Relaxed),
                start_failures: self.start_failures.load(Ordering::Relaxed),
            },
            coalesced,
            seq: (word >> 32) as u32,
            at: f64::from_bits(self.at.load(Ordering::Relaxed)),
        })
    }

    /// The latest event, if any was written since the last call. The drain's only.
    ///
    /// `writes` is only the dirty mark: a write lands in two steps (its word, then its
    /// count), so a drain can read a word whose count the next drain takes. Whether there is
    /// anything new, and how much, comes from the word's sequence number against the one
    /// last sent: each object's events have rising sequence numbers, and their `coalesced`
    /// sum to its writes.
    fn take(&self) -> Option<NodeEvent> {
        if self.writes.swap(0, Ordering::AcqRel) == 0 {
            return None;
        }
        let word = self.word.load(Ordering::Acquire);
        let seq = word >> 32;
        let sent = self.sent_seq.load(Ordering::Relaxed);
        if seq == sent {
            return None;
        }
        self.sent_seq.store(seq, Ordering::Relaxed);
        // Serial-number arithmetic: right across a wrap
        let coalesced = seq.wrapping_sub(sent) & u64::from(u32::MAX);
        self.read(word, coalesced)
    }
}

/// Counts one background task of a node while it lives.
pub(crate) struct TaskGuard(Arc<NodeCell>);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.0.tasks.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The cells of every node object a runtime made, and the channel their events go out on.
/// The control side's: the show thread only writes cells it reaches through its nodes.
pub(crate) struct Ledger {
    shared: Arc<Shared>,
    /// Every cell still held by anything but this list, or holding an undrained event, in
    /// the order the node objects were made.
    cells: Mutex<Vec<Arc<NodeCell>>>,
    next_instance: AtomicU64,
    events: broadcast::Sender<NodeEvent>,
}

impl std::fmt::Debug for Ledger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ledger").finish_non_exhaustive()
    }
}

impl Ledger {
    /// How many events a subscriber may fall behind before it misses some (it is then told
    /// how many, by `RecvError::Lagged`, and can read [`Ledger::snapshot`] again). A drain
    /// sends at most one per node object.
    pub(crate) const CAPACITY: usize = 1024;

    /// A ledger whose events carry no time (unit tests).
    #[cfg(test)]
    pub(crate) fn new() -> Arc<Self> {
        Self::build(None)
    }

    /// A ledger whose events are stamped on `clock` ([`NodeEvent::at`]).
    pub(crate) fn with_clock(clock: Arc<dyn Clock>) -> Arc<Self> {
        Self::build(Some(clock))
    }

    fn build(clock: Option<Arc<dyn Clock>>) -> Arc<Self> {
        Arc::new(Self {
            shared: Arc::new(Shared {
                dirty: AtomicBool::new(false),
                clock,
            }),
            cells: Mutex::default(),
            next_instance: AtomicU64::new(1),
            events: broadcast::channel(Self::CAPACITY).0,
        })
    }

    fn cells(&self) -> std::sync::MutexGuard<'_, Vec<Arc<NodeCell>>> {
        self.cells.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A cell for a new node object with id `node`. Control side only (it allocates and
    /// locks).
    pub(crate) fn enter(&self, node: &Arc<str>) -> Arc<NodeCell> {
        let cell = Arc::new(NodeCell {
            node: Arc::clone(node),
            instance: self.next_instance.fetch_add(1, Ordering::Relaxed),
            word: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            recoveries: AtomicU64::new(0),
            disabled: AtomicU64::new(0),
            updates: AtomicU64::new(0),
            start_failures: AtomicU64::new(0),
            at: AtomicU64::new(0),
            writes: AtomicU64::new(0),
            sent_seq: AtomicU64::new(0),
            tasks: AtomicUsize::new(0),
            in_show: AtomicBool::new(false),
            meters: Meters::default(),
            shared: Arc::clone(&self.shared),
        });
        self.cells().push(Arc::clone(&cell));
        cell
    }

    /// Subscribe to the events.
    pub(crate) fn subscribe(&self) -> broadcast::Receiver<NodeEvent> {
        self.events.subscribe()
    }

    /// Send the latest event of every cell written since the last drain, in the order the
    /// node objects were made, and forget the cells of node objects that are gone. Returns
    /// how many events were sent (whether or not anyone listens). Control side only.
    pub(crate) fn drain(&self) -> usize {
        let dirty = self.shared.dirty.swap(false, Ordering::AcqRel);
        let mut cells = self.cells();
        let mut events = Vec::new();
        if dirty {
            events.extend(cells.iter().filter_map(|cell| cell.take()));
        }
        // A cell only this list holds belongs to a freed node with nothing left to say
        cells.retain(|cell| Arc::strong_count(cell) > 1 || cell.writes.load(Ordering::Acquire) > 0);
        drop(cells);
        let sent = events.len();
        for event in events {
            // No subscriber is not an error: the event is simply not wanted
            let _ = self.events.send(event);
        }
        sent
    }

    /// The state of every node object not yet freed that has had a transition, in the
    /// order they were made, without consuming anything a drain would send.
    pub(crate) fn snapshot(&self) -> Vec<NodeEvent> {
        self.cells()
            .iter()
            .filter(|cell| Arc::strong_count(cell) > 1)
            .filter_map(|cell| cell.read(cell.word.load(Ordering::Acquire), 0))
            .collect()
    }

    /// What each node of the running plan has measured, by id: the object the show runs, or,
    /// for a node a plan update could not start, the one being retried. An object made for
    /// an update not yet swapped in, or taken out by one, is left out.
    pub(crate) fn measures(&self) -> BTreeMap<Arc<str>, NodeMeasures> {
        let mut chosen: BTreeMap<Arc<str>, (bool, &Arc<NodeCell>)> = BTreeMap::new();
        let cells = self.cells();
        for cell in cells.iter().filter(|cell| Arc::strong_count(cell) > 1) {
            let in_show = cell.in_show.load(Ordering::Acquire);
            let state = NodeState::from_code((cell.word.load(Ordering::Acquire) >> 28) & 0xf);
            if !in_show && state != NodeState::StartFailed {
                continue;
            }
            // The cells are in the order they were made, so a later one of equal rank wins
            match chosen.get(&cell.node) {
                Some((true, _)) if !in_show => {}
                _ => {
                    chosen.insert(Arc::clone(&cell.node), (in_show, cell));
                }
            }
        }
        chosen
            .into_iter()
            .map(|(id, (_, cell))| (id, cell.measures()))
            .collect()
    }

    /// The cells still held by something other than this ledger: node objects not yet
    /// freed, or their contexts or background tasks.
    pub(crate) fn alive(&self) -> Vec<Arc<NodeCell>> {
        self.cells()
            .iter()
            .filter(|cell| Arc::strong_count(cell) > 1)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use NodeEventKind as K;

    fn received(rx: &mut broadcast::Receiver<NodeEvent>) -> Vec<NodeEvent> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    #[test]
    fn test_an_event_carries_the_runtime_clocks_time_of_its_transition() {
        let clock = crate::clock::SimClock::new();
        clock.advance(2.5);
        let ledger = Ledger::with_clock(Arc::new(clock.clone()));
        let mut rx = ledger.subscribe();
        let cell = ledger.enter(&"a".into());
        cell.record(K::Started, 0);
        let start = clock.now();
        clock.advance(1.0);
        ledger.drain();
        let events = received(&mut rx);
        assert_eq!(events[0].at, start);
        cell.record(K::Failed, 1);
        ledger.drain();
        assert_eq!(received(&mut rx)[0].at, start + 1.0);
    }

    #[test]
    fn test_every_kind_and_state_round_trips_through_its_code() {
        assert!(
            NodeEventKind::ALL.len() < 16 && NodeState::ALL.len() <= 16,
            "4 bits each"
        );
        for kind in NodeEventKind::ALL {
            assert_eq!(NodeEventKind::from_code(kind.code()), Some(kind));
        }
        assert_eq!(NodeEventKind::from_code(0), None);
        for state in NodeState::ALL {
            assert_eq!(NodeState::from_code(state.code()), state);
        }
    }

    #[test]
    fn test_writes_between_drains_coalesce_into_the_latest_state() {
        let ledger = Ledger::new();
        let mut rx = ledger.subscribe();
        let cell = ledger.enter(&"a".into());
        cell.record(K::Started, 0);
        for n in 1..=100 {
            cell.record(K::Failed, n);
        }
        assert_eq!(ledger.drain(), 1);
        let events = received(&mut rx);
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.node.as_ref(), "a");
        assert_eq!((event.state, event.kind), (NodeState::Failing, K::Failed));
        assert_eq!(event.consecutive_failures, 100);
        assert_eq!((event.coalesced, event.seq), (101, 101));
        assert_eq!(event.counts.failures, 100);
        assert_eq!(ledger.drain(), 0, "nothing new");
        assert!(received(&mut rx).is_empty());
    }

    #[test]
    fn test_what_coalescing_folds_still_shows_in_the_state_and_counts() {
        let ledger = Ledger::new();
        let mut rx = ledger.subscribe();
        let cell = ledger.enter(&"a".into());
        // Disabled, then enabled again by new settings, within one interval
        cell.record(K::Started, 0);
        cell.record(K::Disabled, 3);
        cell.record(K::UpdateApplied, 0);
        ledger.drain();
        let e = &received(&mut rx)[0];
        assert_eq!((e.state, e.kind), (NodeState::Running, K::UpdateApplied));
        assert_eq!(
            (e.counts.disabled, e.counts.failures, e.counts.updates),
            (1, 1, 1)
        );
        // Failed, recovered, failed again: not a first failure
        cell.record(K::Failed, 1);
        cell.record(K::Recovered, 1);
        cell.record(K::Failed, 1);
        ledger.drain();
        let e = &received(&mut rx)[0];
        assert_eq!((e.state, e.consecutive_failures), (NodeState::Failing, 1));
        assert_eq!((e.counts.failures, e.counts.recoveries), (3, 1));
        // A refusal leaves a disabled node disabled
        cell.record(K::Disabled, 3);
        cell.record(K::UpdateRefused, 0);
        ledger.drain();
        let e = &received(&mut rx)[0];
        assert_eq!((e.state, e.kind), (NodeState::Disabled, K::UpdateRefused));
    }

    #[test]
    fn test_seq_orders_one_objects_events_across_drains() {
        let ledger = Ledger::new();
        let mut rx = ledger.subscribe();
        let (a, b) = (ledger.enter(&"a".into()), ledger.enter(&"b".into()));
        a.record(K::Started, 0);
        b.record(K::Started, 0);
        ledger.drain();
        a.record(K::Stopped, 0);
        ledger.drain();
        let events = received(&mut rx);
        let a_seqs: Vec<_> = events
            .iter()
            .filter(|e| &*e.node == "a")
            .map(|e| e.seq)
            .collect();
        assert_eq!(a_seqs, [1, 2]);
        assert_ne!(a.instance(), b.instance());
    }

    #[test]
    fn test_a_snapshot_reads_every_live_node_without_consuming_its_event() {
        let ledger = Ledger::new();
        let mut rx = ledger.subscribe();
        let a = ledger.enter(&"a".into());
        let _quiet = ledger.enter(&"quiet".into());
        a.record(K::Started, 0);
        let snapshot = ledger.snapshot();
        assert_eq!(
            snapshot.len(),
            1,
            "a node with no transition yet is left out"
        );
        assert_eq!(
            (snapshot[0].state, snapshot[0].coalesced),
            (NodeState::Running, 0)
        );
        assert_eq!(ledger.drain(), 1);
        assert_eq!(received(&mut rx)[0].kind, K::Started);
    }

    #[test]
    fn test_measures_are_of_the_object_the_show_runs_or_the_one_being_retried() {
        let ledger = Ledger::new();
        let instances = |ledger: &Ledger| -> Vec<(String, u64)> {
            // The abandoned count stands in for the instance
            ledger
                .measures()
                .into_iter()
                .map(|(id, m)| (id.to_string(), m.abandoned))
                .collect()
        };
        let enter = |id: &str, mark: u64| {
            let cell = ledger.enter(&id.into());
            (0..mark).for_each(|_| cell.meters.abandoned());
            cell
        };
        let old = enter("a", 1);
        old.set_in_show(true);
        old.record(K::Started, 0);
        // Made for an update, started, not swapped in yet
        let new = enter("a", 2);
        new.record(K::Started, 0);
        assert_eq!(instances(&ledger), [("a".to_owned(), 1)]);
        // Swapped; the old one is still being stopped
        old.set_in_show(false);
        new.set_in_show(true);
        assert_eq!(instances(&ledger), [("a".to_owned(), 2)]);
        // One that did not start is listed too, but never over one that runs
        let failed = enter("b", 3);
        failed.record(K::StartFailed, 0);
        let refused = enter("a", 4);
        refused.record(K::StartFailed, 0);
        assert_eq!(
            instances(&ledger),
            [("a".to_owned(), 2), ("b".to_owned(), 3)]
        );
    }

    #[test]
    fn test_a_freed_node_is_forgotten_after_its_last_event_is_sent() {
        let ledger = Ledger::new();
        let mut rx = ledger.subscribe();
        let cell = ledger.enter(&"a".into());
        assert_eq!(ledger.alive().len(), 1);
        cell.record(K::Stopped, 0);
        drop(cell);
        assert!(ledger.alive().is_empty(), "only the ledger holds it");
        assert!(ledger.snapshot().is_empty());
        assert_eq!(ledger.drain(), 1);
        assert_eq!(received(&mut rx)[0].state, NodeState::Stopped);
        assert!(ledger.cells().is_empty());
    }

    #[test]
    fn test_an_event_is_never_read_torn_while_its_writer_races_the_drain() {
        // Each write's failure count is its own sequence number, so a torn read would pair
        // one write's count with another's seq
        let ledger = Ledger::new();
        let mut rx = ledger.subscribe();
        let cell = ledger.enter(&"a".into());
        const WRITES: u32 = 200_000;
        let writer = {
            let cell = Arc::clone(&cell);
            std::thread::spawn(move || {
                for n in 1..=WRITES {
                    cell.record(K::Failed, n);
                }
            })
        };
        let mut events = Vec::new();
        while !writer.is_finished() {
            ledger.drain();
            events.extend(received(&mut rx));
        }
        writer.join().unwrap();
        ledger.drain();
        events.extend(received(&mut rx));
        assert!(
            events.iter().all(|e| e.consecutive_failures == e.seq),
            "torn read"
        );
        assert!(events.windows(2).all(|w| w[0].seq < w[1].seq), "seq order");
        assert_eq!(
            events.iter().map(|e| e.coalesced).sum::<u64>(),
            u64::from(WRITES)
        );
        assert_eq!(events.last().unwrap().seq, WRITES, "the last write arrives");
    }

    #[test]
    fn test_every_write_is_counted_when_writes_stop_in_the_middle_of_a_drain() {
        // Bursts that end while the drain runs: the last write's count may land after its
        // word was sent, and must still be in the sum
        let ledger = Ledger::new();
        let mut rx = ledger.subscribe();
        let cell = ledger.enter(&"a".into());
        let mut written = 0u64;
        let mut events = Vec::new();
        for _ in 0..2000 {
            let writer = {
                let cell = Arc::clone(&cell);
                std::thread::spawn(move || {
                    for n in 1..=20 {
                        cell.record(K::Failed, n);
                    }
                })
            };
            while !writer.is_finished() {
                ledger.drain();
                events.extend(received(&mut rx));
            }
            writer.join().unwrap();
            written += 20;
            ledger.drain();
            events.extend(received(&mut rx));
        }
        assert_eq!(events.iter().map(|e| e.coalesced).sum::<u64>(), written);
        assert_eq!(u64::from(events.last().unwrap().seq), written);
    }

    #[test]
    fn test_a_task_guard_counts_while_it_lives() {
        let ledger = Ledger::new();
        let cell = ledger.enter(&"a".into());
        let guard = cell.task_started();
        assert_eq!(cell.tasks(), 1);
        drop(guard);
        assert_eq!(cell.tasks(), 0);
    }

    #[test]
    fn test_recording_allocates_nothing() {
        let ledger = Ledger::new();
        let cell = ledger.enter(&"a".into());
        cell.record(K::Failed, 1);
        let calls = rasl_graph::testing::alloc::allocations(|| {
            for n in 0..1000 {
                cell.record(K::Failed, n);
                cell.record(K::Recovered, n);
                cell.record(K::Disabled, n);
                cell.record(K::UpdateApplied, 0);
            }
        });
        assert_eq!(calls, 0);
    }
}
