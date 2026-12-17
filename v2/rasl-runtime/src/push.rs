//! Pushed outputs: frames written from outside a pull (an I/O task, as data arrives) and
//! published at the start of the next tick.
//!
//! Each pushed output has a slot: a triple buffer whose input the pushers share (behind a
//! lock only they take) and whose output the show owns. A push overwrites the slot, so the
//! latest frame wins and a superseded one is dropped on the pushing thread. At the start of
//! a tick the show takes each slot's newest frame: its work is bounded by the number of
//! slots, whatever the push rate, and it waits for no pusher. It frees nothing either: the
//! frame a new one replaces in the executor goes back into the slot's buffer, and the
//! pushing thread drops it when it next writes there. A push that replaces a frame the show
//! never took is counted ([`PushHub::superseded`]).
//!
//! A batch ([`rasl_graph::Pusher::push_all`]) writes its slots inside a sequence lock:
//! the sequence is odd while a batch is being written. The show reads the sequence before
//! and after taking the slots, and if a batch was being written meanwhile it holds back
//! what it took until a tick where none was, so every frame of a batch becomes visible at
//! the same tick start.

use std::sync::atomic::{fence, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rasl_graph::{PushSink, Pusher};
use rasl_signal::Frame;
use triple_buffer::{triple_buffer, Input, Output};

use crate::plan::PortKey;

/// A slot's show end.
pub(crate) type SlotOutput = Output<Option<Frame>>;

/// A slot handed to the show: its index, the output it publishes to, and its show end.
pub(crate) type NewSlot = (usize, PortKey, SlotOutput);

type SlotInput = Arc<Mutex<Input<Option<Frame>>>>;

/// The runtime's [`PushSink`]: the pushers' ends of the slots, on the control side.
pub(crate) struct PushHub {
    inputs: Mutex<Vec<Option<SlotInput>>>,
    /// Show ends made since the last [`PushHub::take_new`], for the next swap.
    new: Mutex<Vec<NewSlot>>,
    /// Odd while a batch is being written.
    seq: AtomicU64,
    /// One batch is written at a time.
    batch: Mutex<()>,
    /// Pushes that replaced a frame the show had not taken.
    superseded: AtomicU64,
}

impl std::fmt::Debug for PushHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushHub").finish_non_exhaustive()
    }
}

impl PushHub {
    /// An empty hub.
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            inputs: Mutex::default(),
            new: Mutex::default(),
            seq: AtomicU64::new(0),
            batch: Mutex::default(),
            superseded: AtomicU64::new(0),
        })
    }

    /// A slot for `key`, reusing a freed one. Its show end waits in [`PushHub::take_new`].
    pub(crate) fn allocate(&self, key: PortKey) -> usize {
        let (input, output) = triple_buffer(&None);
        let input = Some(Arc::new(Mutex::new(input)));
        let mut inputs = self.inputs.lock().expect("push slots lock");
        let slot = match inputs.iter().position(Option::is_none) {
            Some(free) => {
                inputs[free] = input;
                free
            }
            None => {
                inputs.push(input);
                inputs.len() - 1
            }
        };
        self.new
            .lock()
            .expect("new slots lock")
            .push((slot, key, output));
        slot
    }

    /// Free `slot`: a push to it from now on goes nowhere.
    pub(crate) fn free(&self, slot: usize) {
        if let Some(entry) = self.inputs.lock().expect("push slots lock").get_mut(slot) {
            *entry = None;
        }
        // A slot freed before the show took it never reaches the show
        self.new
            .lock()
            .expect("new slots lock")
            .retain(|(s, _, _)| *s != slot);
    }

    /// The slots allocated and not freed, in order.
    pub(crate) fn allocated(&self) -> Vec<usize> {
        let inputs = self.inputs.lock().expect("push slots lock");
        (0..inputs.len()).filter(|&i| inputs[i].is_some()).collect()
    }

    /// The show ends made since the last call, for the show to take at a swap.
    pub(crate) fn take_new(&self) -> Vec<NewSlot> {
        std::mem::take(&mut *self.new.lock().expect("new slots lock"))
    }

    /// A pusher for `slot`.
    pub(crate) fn pusher(self: &Arc<Self>, slot: usize) -> Pusher {
        Pusher::new(Arc::clone(self) as Arc<dyn PushSink>, slot)
    }

    /// The batch sequence now: odd while a batch is being written.
    pub(crate) fn seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    /// Pushes that replaced a frame the show had not taken yet.
    pub(crate) fn superseded(&self) -> u64 {
        self.superseded.load(Ordering::Relaxed)
    }

    fn write(&self, slot: usize, frame: Frame) {
        let input = self
            .inputs
            .lock()
            .expect("push slots lock")
            .get(slot)
            .cloned()
            .flatten();
        if let Some(input) = input {
            let mut input = input.lock().expect("push slot lock");
            if !input.consumed() {
                self.superseded.fetch_add(1, Ordering::Relaxed);
            }
            // Whatever this buffer held (a superseded frame, or one the show gave back) is
            // dropped here, on the pushing thread
            input.write(Some(frame));
        }
    }
}

impl PushSink for PushHub {
    fn push(&self, slot: usize, frame: Frame) {
        self.write(slot, frame);
    }

    /// Never refuses: a batch is written into the slots at once, so it takes no room.
    fn push_all(&self, frames: Vec<(usize, Frame)>) -> Result<(), Vec<(usize, Frame)>> {
        let _batch = self.batch.lock().expect("push batch lock");
        self.seq.fetch_add(1, Ordering::AcqRel);
        for (slot, frame) in frames {
            self.write(slot, frame);
        }
        self.seq.fetch_add(1, Ordering::Release);
        Ok(())
    }
}

/// The show's ends of the slots, and what it took but has not yet published.
pub(crate) struct PushIntake {
    hub: Arc<PushHub>,
    /// By slot: the output each publishes to, and its show end.
    slots: Vec<Option<(PortKey, SlotOutput)>>,
    /// Slots whose newest frame was taken and is not yet published (held back while a
    /// batch was being written).
    held: Vec<usize>,
    /// Ticks whose pushes were held back because a batch was being written.
    pub(crate) deferred: u64,
}

impl std::fmt::Debug for PushIntake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushIntake")
            .field("deferred", &self.deferred)
            .finish_non_exhaustive()
    }
}

impl PushIntake {
    /// Room for this many slots before a swap must grow the table.
    const CAPACITY: usize = 256;

    pub(crate) fn new(hub: Arc<PushHub>) -> Self {
        Self {
            hub,
            slots: Vec::with_capacity(Self::CAPACITY),
            held: Vec::with_capacity(Self::CAPACITY),
            deferred: 0,
        }
    }

    /// Pushes that replaced a frame before the show took it.
    pub(crate) fn superseded(&self) -> u64 {
        self.hub.superseded()
    }

    /// Take the slots of new nodes (at a swap, or at the start).
    pub(crate) fn add(&mut self, new: Vec<NewSlot>) {
        for (slot, key, output) in new {
            if self.slots.len() <= slot {
                self.slots.resize_with(slot + 1, || None);
            }
            self.slots[slot] = Some((key, output));
        }
        let room = self.slots.len();
        if self.held.capacity() < room {
            self.held.reserve(room - self.held.len());
        }
    }

    /// Give up the slots of nodes that left, returning their show ends (to free on the
    /// control side).
    pub(crate) fn remove(&mut self, slots: &[usize]) -> Vec<SlotOutput> {
        self.held.retain(|s| !slots.contains(s));
        slots
            .iter()
            .filter_map(|&s| self.slots.get_mut(s).and_then(Option::take))
            .map(|(_, output)| output)
            .collect()
    }

    /// At a tick start: call `publish` with each slot's newest frame since the last tick,
    /// unless a batch was being written meanwhile (then next tick, with anything newer).
    /// `publish` returns the frame the new one replaced, which goes back into the slot's
    /// buffer, for the pushing thread to drop.
    pub(crate) fn take(&mut self, mut publish: impl FnMut(&PortKey, Frame) -> Option<Frame>) {
        let before = self.hub.seq();
        if before % 2 == 1 {
            self.deferred += 1;
            return;
        }
        for (slot, entry) in self.slots.iter_mut().enumerate() {
            if let Some((_, output)) = entry {
                if output.update() && !self.held.contains(&slot) {
                    self.held.push(slot);
                }
            }
        }
        fence(Ordering::Acquire);
        if self.hub.seq() != before {
            self.deferred += 1;
            return;
        }
        for slot in self.held.drain(..) {
            if let Some((key, output)) = &mut self.slots[slot] {
                // Moved out, so the buffer the pushers get back holds nothing to drop
                let buffer = output.output_buffer_mut();
                if let Some(frame) = buffer.take() {
                    *buffer = publish(key, frame);
                }
            }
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

    fn key(node: &str) -> PortKey {
        (node.into(), "out".into())
    }

    fn taken(intake: &mut PushIntake) -> Vec<(String, u64)> {
        let mut out = Vec::new();
        intake.take(|key, f| {
            out.push((key.0.to_string(), f.payload().as_counter().unwrap().value()));
            None
        });
        out.sort();
        out
    }

    #[test]
    fn test_the_latest_push_of_each_slot_is_taken_once() {
        let hub = PushHub::new();
        let (a, b) = (hub.allocate(key("a")), hub.allocate(key("b")));
        let mut intake = PushIntake::new(Arc::clone(&hub));
        intake.add(hub.take_new());
        hub.pusher(a).push(frame(1));
        Pusher::push_all(vec![(hub.pusher(a), frame(2)), (hub.pusher(b), frame(3))]).unwrap();
        hub.pusher(b).push(frame(4));
        assert_eq!(hub.superseded(), 2);
        assert_eq!(taken(&mut intake), vec![("a".into(), 2), ("b".into(), 4)]);
        assert!(taken(&mut intake).is_empty(), "nothing new");
    }

    #[test]
    fn test_a_batch_being_written_holds_back_the_whole_tick() {
        let hub = PushHub::new();
        let a = hub.allocate(key("a"));
        let mut intake = PushIntake::new(Arc::clone(&hub));
        intake.add(hub.take_new());
        hub.pusher(a).push(frame(1));
        hub.seq.fetch_add(1, Ordering::AcqRel); // a batch is being written
        assert!(taken(&mut intake).is_empty());
        assert_eq!(intake.deferred, 1);
        hub.seq.fetch_add(1, Ordering::Release);
        assert_eq!(taken(&mut intake), vec![("a".into(), 1)]);
    }

    #[test]
    fn test_pushes_from_many_threads_leave_the_latest_of_one() {
        let hub = PushHub::new();
        let slot = hub.allocate(key("a"));
        let mut intake = PushIntake::new(Arc::clone(&hub));
        intake.add(hub.take_new());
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
        for t in threads {
            t.join().unwrap();
        }
        let got = taken(&mut intake);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1 % 1000, 999, "some thread's last push: {got:?}");
    }

    #[test]
    fn test_a_freed_slot_is_reused_and_its_old_pushes_go_nowhere() {
        let hub = PushHub::new();
        let a = hub.allocate(key("a"));
        let mut intake = PushIntake::new(Arc::clone(&hub));
        intake.add(hub.take_new());
        let old = hub.pusher(a);
        assert_eq!(intake.remove(&[a]).len(), 1);
        hub.free(a);
        old.push(frame(1));
        let c = hub.allocate(key("c"));
        assert_eq!(c, a);
        intake.add(hub.take_new());
        assert!(taken(&mut intake).is_empty());
    }
}
