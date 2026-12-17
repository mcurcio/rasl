//! Every node object a runtime made, as the control side accounts for it: what last
//! happened to it ([`NodeEvent`]) and how many of its background tasks are alive.
//!
//! Each [`NodeRuntime`](crate::NodeRuntime) holds one [`NodeCell`], made with it on the
//! control side ([`Ledger::enter`]). Whoever acts on the node writes the cell: the show
//! thread when a pull fails, a node recovers or is disabled, or a swap applies new settings;
//! the control side when the node starts, fails to start or stops. A write is a few atomic
//! stores into the cell and one into the ledger's dirty mark: no allocation, lock or system
//! call, so the show thread writes it inside a tick.
//!
//! A cell keeps only the latest event (a latest-value cell): the control side drains the
//! dirty cells on a timer ([`Ledger::drain`], every [`crate::Runtime::EVENT_INTERVAL`]) and
//! sends one [`NodeEvent`] per changed node on a tokio broadcast channel, saying how many
//! writes it folded together. A node failing every tick at 100 Hz costs subscribers one
//! message per drain, and the last word on a node always arrives: a write that races a
//! drain marks the cell again, for the next one.
//!
//! The cells also make the leak check possible ([`crate::testing::assert_released`]): a cell
//! outlives its node while anything still holds the node's context or one of its background
//! tasks runs, and every node object ever made is listed until it is freed.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;

/// What happened to a node. A [`NodeEvent`] carries the latest one since the last drain.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeEventKind {
    /// Its `start` succeeded: when the run began, in a plan update, or on a retry.
    Started,
    /// Its `start` failed; the runtime retries it (1, 2, 4 ... seconds apart).
    StartFailed,
    /// A pull failed (or filling its inputs did). [`NodeEvent::consecutive_failures`] counts
    /// the failures in a row.
    Failed,
    /// A pull succeeded after failures. [`NodeEvent::consecutive_failures`] is the run of
    /// failures it ended.
    Recovered,
    /// It failed too many times in a row and is no longer pulled, until a plan update gives
    /// it new settings. [`NodeEvent::consecutive_failures`] counts the failures in a row.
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

/// The latest thing that happened to one node since the last drain, as subscribers get it
/// ([`crate::RuntimeHandle::events`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeEvent {
    /// The node's id.
    pub node: Arc<str>,
    /// Which object of that id: a restart replaces a node with a new object under the same
    /// id, and a higher instance (counted from 1 per runtime). Events of an older instance
    /// (the replaced node's `Stopped`) are about an object that has left the plan.
    pub instance: u64,
    /// What happened last.
    pub kind: NodeEventKind,
    /// For [`NodeEventKind::Failed`] and [`NodeEventKind::Disabled`], the failures in a
    /// row; for [`NodeEventKind::Recovered`], the run it ended; otherwise 0.
    pub consecutive_failures: u32,
    /// How many events this one stands for: 1, or more when several happened between two
    /// drains and only the latest is sent.
    pub coalesced: u64,
    /// The runtime-wide order of the latest event: events of one drain are sent in this
    /// order, and a later drain's are all later.
    pub seq: u64,
}

/// What every cell of one ledger shares.
#[derive(Default)]
struct Shared {
    /// The next event's sequence number.
    seq: AtomicU64,
    /// Set by a write; cleared by the drain that reads it.
    dirty: AtomicBool,
}

/// One node object's account: its latest event and its live background tasks.
pub(crate) struct NodeCell {
    node: Arc<str>,
    instance: u64,
    /// The latest event: its kind's code in bits 32..40, its failure count in bits 0..32.
    word: AtomicU64,
    /// The latest event's sequence number.
    seq: AtomicU64,
    /// Writes since the last drain.
    writes: AtomicU64,
    /// Background tasks started through the node's context and not yet dropped.
    tasks: AtomicUsize,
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
    /// Record that `kind` happened, replacing the cell's latest event. Atomic stores only:
    /// safe on the show thread, inside a tick.
    pub(crate) fn record(&self, kind: NodeEventKind, consecutive_failures: u32) {
        let seq = self.shared.seq.fetch_add(1, Ordering::Relaxed);
        self.word.store(
            (kind.code() << 32) | u64::from(consecutive_failures),
            Ordering::Relaxed,
        );
        self.seq.store(seq, Ordering::Relaxed);
        // Publishes the two stores above to the drain that reads `writes`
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

    /// The latest event, if any was written since the last call.
    fn take(&self) -> Option<NodeEvent> {
        let coalesced = self.writes.swap(0, Ordering::AcqRel);
        if coalesced == 0 {
            return None;
        }
        let word = self.word.load(Ordering::Relaxed);
        let kind = NodeEventKind::from_code(word >> 32)?;
        Some(NodeEvent {
            node: Arc::clone(&self.node),
            instance: self.instance,
            kind,
            consecutive_failures: word as u32,
            coalesced,
            seq: self.seq.load(Ordering::Relaxed),
        })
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
    /// Every cell still held by anything but this list, or holding an undrained event.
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
    /// how many, by `RecvError::Lagged`). A drain sends at most one per node.
    pub(crate) const CAPACITY: usize = 1024;

    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            shared: Arc::default(),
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
            seq: AtomicU64::new(0),
            writes: AtomicU64::new(0),
            tasks: AtomicUsize::new(0),
            shared: Arc::clone(&self.shared),
        });
        self.cells().push(Arc::clone(&cell));
        cell
    }

    /// The sending end of the event channel, for handles to subscribe through.
    pub(crate) fn sender(&self) -> broadcast::Sender<NodeEvent> {
        self.events.clone()
    }

    /// Send the latest event of every cell written since the last drain, in the order they
    /// happened, and forget the cells of node objects that are gone. Returns how many
    /// events were sent (whether or not anyone listens). Control side only.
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
        events.sort_by_key(|e| e.seq);
        let sent = events.len();
        for event in events {
            // No subscriber is not an error: the event is simply not wanted
            let _ = self.events.send(event);
        }
        sent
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

    fn received(rx: &mut broadcast::Receiver<NodeEvent>) -> Vec<NodeEvent> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    #[test]
    fn test_every_kind_round_trips_through_its_code() {
        for kind in NodeEventKind::ALL {
            assert_eq!(NodeEventKind::from_code(kind.code()), Some(kind));
        }
        assert_eq!(NodeEventKind::from_code(0), None);
        assert_eq!(NodeEventKind::from_code(99), None);
    }

    #[test]
    fn test_writes_between_drains_coalesce_into_the_latest() {
        let ledger = Ledger::new();
        let mut rx = ledger.sender().subscribe();
        let cell = ledger.enter(&"a".into());
        for n in 1..=100 {
            cell.record(NodeEventKind::Failed, n);
        }
        assert_eq!(ledger.drain(), 1);
        let events = received(&mut rx);
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.node.as_ref(), "a");
        assert_eq!(event.kind, NodeEventKind::Failed);
        assert_eq!(event.consecutive_failures, 100);
        assert_eq!(event.coalesced, 100);
        assert_eq!(ledger.drain(), 0, "nothing new");
        assert!(received(&mut rx).is_empty());
    }

    #[test]
    fn test_a_drain_sends_nodes_in_the_order_their_latest_events_happened() {
        let ledger = Ledger::new();
        let mut rx = ledger.sender().subscribe();
        let (a, b) = (ledger.enter(&"a".into()), ledger.enter(&"b".into()));
        a.record(NodeEventKind::Started, 0);
        b.record(NodeEventKind::Started, 0);
        a.record(NodeEventKind::Stopped, 0);
        ledger.drain();
        let events = received(&mut rx);
        let order: Vec<_> = events.iter().map(|e| (&*e.node, e.kind)).collect();
        assert_eq!(
            order,
            [("b", NodeEventKind::Started), ("a", NodeEventKind::Stopped)]
        );
        assert!(events[0].seq < events[1].seq);
        assert_ne!(a.instance(), b.instance());
    }

    #[test]
    fn test_a_freed_node_is_forgotten_after_its_last_event_is_sent() {
        let ledger = Ledger::new();
        let mut rx = ledger.sender().subscribe();
        let cell = ledger.enter(&"a".into());
        assert_eq!(ledger.alive().len(), 1);
        cell.record(NodeEventKind::Stopped, 0);
        drop(cell);
        assert!(ledger.alive().is_empty(), "only the ledger holds it");
        assert_eq!(ledger.drain(), 1);
        assert_eq!(received(&mut rx)[0].kind, NodeEventKind::Stopped);
        assert!(ledger.cells().is_empty());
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
        cell.record(NodeEventKind::Failed, 1);
        let calls = rasl_graph::testing::alloc::allocations(|| {
            for n in 0..1000 {
                cell.record(NodeEventKind::Failed, n);
                cell.record(NodeEventKind::Recovered, n);
            }
        });
        assert_eq!(calls, 0);
    }
}
