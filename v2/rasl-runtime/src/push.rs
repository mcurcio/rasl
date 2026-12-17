//! Pushed outputs: frames written from outside a pull (an I/O task, as data arrives) and
//! published at the start of the next tick.
//!
//! Every push, alone or in a batch ([`rasl_graph::Pusher::push_all`]), is one message on a
//! channel ([`PushHub`]). The tick thread drains the channel at the start of a tick and
//! applies the messages in order, so a later push wins and every frame of a batch becomes
//! visible in the same tick. A push never waits for the tick thread, and the tick thread
//! never waits for a pusher (`std::sync::mpsc` is lock-free on both ends).

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, RwLock};

use rasl_graph::{PushSink, Pusher};
use rasl_signal::Frame;

use crate::plan::PortKey;

/// One push or one batch of pushes: the frames by slot, in push order.
pub(crate) type PushEntry = Vec<(usize, Frame)>;

/// The runtime's [`PushSink`]: the sending end of the push channel, and the slot table.
pub(crate) struct PushHub {
    tx: Sender<PushEntry>,
    /// Which output each slot is; `None` for a freed slot. The control side writes it, the
    /// tick thread copies it into its own table when it takes a plan.
    slots: RwLock<Vec<Option<PortKey>>>,
}

impl std::fmt::Debug for PushHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushHub").finish_non_exhaustive()
    }
}

/// The receiving end of the push channel, held by the tick thread.
#[derive(Debug)]
pub(crate) struct PushReceiver(Receiver<PushEntry>);

impl PushReceiver {
    /// The next push made since the last call, oldest first, or `None` once none is left.
    pub(crate) fn next_entry(&self) -> Option<PushEntry> {
        self.0.try_recv().ok()
    }
}

impl PushHub {
    /// A hub, and the receiver the tick thread drains.
    pub(crate) fn new() -> (Arc<Self>, PushReceiver) {
        let (tx, rx) = channel();
        let hub = Self {
            tx,
            slots: RwLock::default(),
        };
        (Arc::new(hub), PushReceiver(rx))
    }

    /// A slot for `key`, reusing a freed one.
    pub(crate) fn allocate(&self, key: PortKey) -> usize {
        let mut slots = self.slots.write().expect("push slots lock");
        if let Some(free) = slots.iter().position(Option::is_none) {
            slots[free] = Some(key);
            return free;
        }
        slots.push(Some(key));
        slots.len() - 1
    }

    /// Free `slot`. A push still in the channel for it is dropped when taken.
    pub(crate) fn free(&self, slot: usize) {
        if let Some(entry) = self.slots.write().expect("push slots lock").get_mut(slot) {
            *entry = None;
        }
    }

    /// The slot table now: which output each slot publishes to.
    pub(crate) fn table(&self) -> Vec<Option<PortKey>> {
        self.slots.read().expect("push slots lock").clone()
    }

    /// A pusher for `slot`.
    pub(crate) fn pusher(self: &Arc<Self>, slot: usize) -> Pusher {
        Pusher::new(Arc::clone(self) as Arc<dyn PushSink>, slot)
    }
}

impl PushSink for PushHub {
    fn push(&self, slot: usize, frame: Frame) {
        // Fails only once the runtime is gone: nothing reads the frame then
        let _ = self.tx.send(vec![(slot, frame)]);
    }

    fn push_all(&self, frames: Vec<(usize, Frame)>) {
        if !frames.is_empty() {
            let _ = self.tx.send(frames);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rasl_signal::{Frame, Payload, RollingCounter};

    fn frame(v: i64) -> Frame {
        Frame::new(
            "t",
            0.0,
            Payload::Counter(RollingCounter::new(v, 1 << 20).unwrap()),
        )
    }

    fn values(rx: &PushReceiver) -> Vec<Vec<(usize, u64)>> {
        let mut out = Vec::new();
        while let Some(entry) = rx.next_entry() {
            out.push(
                entry
                    .iter()
                    .map(|(s, f)| (*s, f.payload().as_counter().unwrap().value()))
                    .collect(),
            );
        }
        out
    }

    #[test]
    fn test_pushes_are_taken_oldest_first_with_batches_whole() {
        let (hub, rx) = PushHub::new();
        let (a, b) = (
            hub.allocate(("a".into(), "out".into())),
            hub.allocate(("b".into(), "out".into())),
        );
        hub.pusher(a).push(frame(1));
        Pusher::push_all(vec![(hub.pusher(a), frame(2)), (hub.pusher(b), frame(3))]).unwrap();
        hub.pusher(b).push(frame(4));
        assert_eq!(
            values(&rx),
            vec![vec![(a, 1)], vec![(a, 2), (b, 3)], vec![(b, 4)]]
        );
        assert!(values(&rx).is_empty(), "a take empties the stack");
    }

    #[test]
    fn test_pushes_from_many_threads_all_arrive() {
        let (hub, rx) = PushHub::new();
        let slot = hub.allocate(("a".into(), "out".into()));
        let threads: Vec<_> = (0..4)
            .map(|t| {
                let pusher = hub.pusher(slot);
                std::thread::spawn(move || {
                    for i in 0..1000 {
                        pusher.push(frame(t * 1000 + i));
                    }
                })
            })
            .collect();
        let mut seen = 0;
        while threads.iter().any(|t| !t.is_finished()) {
            seen += values(&rx).len();
        }
        for t in threads {
            t.join().unwrap();
        }
        seen += values(&rx).len();
        assert_eq!(seen, 4000);
    }

    #[test]
    fn test_a_freed_slot_is_reused() {
        let (hub, _rx) = PushHub::new();
        let a = hub.allocate(("a".into(), "out".into()));
        let b = hub.allocate(("b".into(), "out".into()));
        hub.free(a);
        assert_eq!(hub.allocate(("c".into(), "out".into())), a);
        assert_eq!(hub.table()[b], Some(("b".into(), "out".into())));
    }
}
