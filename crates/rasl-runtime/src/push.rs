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
//!
//! A node with a jitter buffer ([`rasl_graph::Node::push_jitter`]) gets a group of slots
//! instead ([`crate::jitter`]): its pushes queue, and the show plays them out on the
//! sender's timeline.

use std::sync::atomic::{fence, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rasl_graph::{JitterSpec, PushSink, PushStamp, Pusher};
use rasl_signal::Frame;
use triple_buffer::{triple_buffer, Input, Output};

use crate::jitter::{group, Entry, GroupInput, JitterCounts, JitterGroup};
use crate::plan::PortKey;

/// A latest-wins slot's show end.
pub(crate) type SlotOutput = Output<Option<Frame>>;

/// A slot's show end, as handed to the show and given back when it stops reading it.
pub(crate) enum SlotEnd {
    /// A latest-wins slot.
    Plain(SlotOutput),
    /// The first slot of a jitter group, carrying the group.
    Group(Box<JitterGroup>),
    /// Another slot of the group made just before it.
    Member,
}

/// A slot handed to the show: its index, the output it publishes to, and its show end.
pub(crate) type NewSlot = (usize, PortKey, SlotEnd);

type SlotInput = Arc<Mutex<Input<Option<Frame>>>>;

/// A slot's pushers' end.
#[derive(Clone)]
enum SlotIn {
    Plain(SlotInput),
    /// Output `local` of a jitter group.
    Jitter {
        group: Arc<GroupInput>,
        local: usize,
    },
}

/// The runtime's [`PushSink`]: the pushers' ends of the slots, on the control side.
pub(crate) struct PushHub {
    inputs: Mutex<Vec<Option<SlotIn>>>,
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
        let slot = self.place(SlotIn::Plain(Arc::new(Mutex::new(input))));
        self.new
            .lock()
            .expect("new slots lock")
            .push((slot, key, SlotEnd::Plain(output)));
        slot
    }

    /// Slots for one node's pushed outputs `keys`, sharing one jitter buffer; in the order
    /// of `keys`. Their show ends wait in [`PushHub::take_new`], the group with the first.
    pub(crate) fn allocate_group(&self, keys: Vec<PortKey>, spec: JitterSpec) -> Vec<usize> {
        let (input, show) = group(spec, keys.clone());
        let input = Arc::new(input);
        let slots: Vec<usize> = (0..keys.len())
            .map(|local| {
                self.place(SlotIn::Jitter {
                    group: Arc::clone(&input),
                    local,
                })
            })
            .collect();
        let mut new = self.new.lock().expect("new slots lock");
        let mut show = Some(Box::new(show));
        for (slot, key) in slots.iter().zip(keys) {
            let end = match show.take() {
                Some(g) => SlotEnd::Group(g),
                None => SlotEnd::Member,
            };
            new.push((*slot, key, end));
        }
        slots
    }

    fn place(&self, input: SlotIn) -> usize {
        let mut inputs = self.inputs.lock().expect("push slots lock");
        match inputs.iter().position(Option::is_none) {
            Some(free) => {
                inputs[free] = Some(input);
                free
            }
            None => {
                inputs.push(Some(input));
                inputs.len() - 1
            }
        }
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

    fn write(&self, slot: usize, frame: Frame, stamp: Option<PushStamp>) {
        let input = self
            .inputs
            .lock()
            .expect("push slots lock")
            .get(slot)
            .cloned()
            .flatten();
        match input {
            Some(SlotIn::Plain(input)) => self.write_plain(&input, frame),
            Some(SlotIn::Jitter { group, local }) => group.push(Entry {
                local,
                stamp,
                frame,
            }),
            None => {}
        }
    }

    fn write_plain(&self, input: &SlotInput, frame: Frame) {
        {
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

impl PushHub {
    fn write_batch(&self, frames: Vec<(usize, Frame)>, stamp: Option<PushStamp>) {
        let _batch = self.batch.lock().expect("push batch lock");
        self.seq.fetch_add(1, Ordering::AcqRel);
        for (slot, frame) in frames {
            self.write(slot, frame, stamp);
        }
        self.seq.fetch_add(1, Ordering::Release);
    }
}

impl PushSink for PushHub {
    fn push(&self, slot: usize, frame: Frame) {
        self.write(slot, frame, None);
    }

    /// Never refuses: a batch is written into the slots at once, so it takes no room (a
    /// jitter group's full queue drops and counts what it has no room for).
    fn push_all(&self, frames: Vec<(usize, Frame)>) -> Result<(), Vec<(usize, Frame)>> {
        self.write_batch(frames, None);
        Ok(())
    }

    fn push_all_stamped(
        &self,
        frames: Vec<(usize, Frame)>,
        stamp: PushStamp,
    ) -> Result<(), Vec<(usize, Frame)>> {
        self.write_batch(frames, Some(stamp));
        Ok(())
    }
}

/// A slot's show end, as the intake keeps it.
enum SlotShow {
    Plain(SlotOutput),
    /// One of the outputs of group `n` (an index into the intake's groups).
    Jitter(usize),
}

/// The show's ends of the slots, and what it took but has not yet published.
pub(crate) struct PushIntake {
    hub: Arc<PushHub>,
    /// By slot: the output each publishes to, and its show end.
    slots: Vec<Option<(PortKey, SlotShow)>>,
    /// Jitter groups, with the slot that brought each.
    groups: Vec<Option<(usize, Box<JitterGroup>)>>,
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
            groups: Vec::new(),
            held: Vec::with_capacity(Self::CAPACITY),
            deferred: 0,
        }
    }

    /// Pushes that replaced a frame before the show took it.
    pub(crate) fn superseded(&self) -> u64 {
        self.hub.superseded()
    }

    /// The jitter buffers' counts, summed, and their blend fallbacks.
    pub(crate) fn jitter(&self) -> (JitterCounts, u64) {
        let mut total = JitterCounts::default();
        let mut fallbacks = 0;
        for (_, g) in self.groups.iter().flatten() {
            let c = g.counts();
            total.depth += c.depth;
            total.underruns += c.underruns;
            total.late += c.late;
            total.on_arrival += c.on_arrival;
            total.dropped += c.dropped;
            total.resets += c.resets;
            fallbacks += g.fallbacks;
        }
        (total, fallbacks)
    }

    /// Take the slots of new nodes (at a swap, or at the start).
    pub(crate) fn add(&mut self, new: Vec<NewSlot>) {
        let mut last_group = None;
        for (slot, key, end) in new {
            if self.slots.len() <= slot {
                self.slots.resize_with(slot + 1, || None);
            }
            let show = match end {
                SlotEnd::Plain(output) => SlotShow::Plain(output),
                SlotEnd::Group(g) => {
                    let entry = Some((slot, g));
                    let at = match self.groups.iter().position(Option::is_none) {
                        Some(free) => {
                            self.groups[free] = entry;
                            free
                        }
                        None => {
                            self.groups.push(entry);
                            self.groups.len() - 1
                        }
                    };
                    last_group = Some(at);
                    SlotShow::Jitter(at)
                }
                SlotEnd::Member => {
                    SlotShow::Jitter(last_group.expect("a group's members follow its first slot"))
                }
            };
            self.slots[slot] = Some((key, show));
        }
        let room = self.slots.len();
        if self.held.capacity() < room {
            self.held.reserve(room - self.held.len());
        }
    }

    /// Give up the slots of nodes that left, returning their show ends (to free on the
    /// control side). A group goes with its first slot.
    pub(crate) fn remove(&mut self, slots: &[usize]) -> Vec<SlotEnd> {
        self.held.retain(|s| !slots.contains(s));
        let mut ends = Vec::new();
        for &s in slots {
            match self.slots.get_mut(s).and_then(Option::take) {
                Some((_, SlotShow::Plain(output))) => ends.push(SlotEnd::Plain(output)),
                Some((_, SlotShow::Jitter(g)))
                    if self.groups[g]
                        .as_ref()
                        .is_some_and(|(first, _)| *first == s) =>
                {
                    let (_, group) = self.groups[g].take().expect("checked above");
                    ends.push(SlotEnd::Group(group));
                }
                Some((_, SlotShow::Jitter(_))) | None => {}
            }
        }
        ends
    }

    /// At a tick start (`now`, on the runtime's clock): call `publish` with each slot's
    /// newest frame since the last tick, unless a batch was being written meanwhile (then
    /// next tick, with anything newer). `publish` returns the frame the new one replaced,
    /// which goes back into the slot's buffer, for the pushing thread to drop. Jitter
    /// groups publish what has fallen due by `now`, and hand the frames they let go of to
    /// `discard`.
    pub(crate) fn take(
        &mut self,
        now: f64,
        mut publish: impl FnMut(&PortKey, Frame) -> Option<Frame>,
        mut discard: impl FnMut(Frame),
    ) {
        let before = self.hub.seq();
        let writing = before % 2 == 1;
        for (slot, entry) in self.slots.iter_mut().enumerate().filter(|_| !writing) {
            if let Some((_, SlotShow::Plain(output))) = entry {
                if output.update() && !self.held.contains(&slot) {
                    self.held.push(slot);
                }
            }
        }
        // A batch partly drained here is held in the group's buffer until it is whole
        for (_, g) in self.groups.iter_mut().flatten() {
            g.drain(now, &mut discard);
        }
        fence(Ordering::Acquire);
        let whole = !writing && self.hub.seq() == before;
        // A jitter group plays what was whole before this tick start either way
        for (_, g) in self.groups.iter_mut().flatten() {
            g.play_whole(now, whole, &mut publish, &mut discard);
        }
        if !whole {
            self.deferred += 1;
            return;
        }
        for slot in self.held.drain(..) {
            if let Some((key, SlotShow::Plain(output))) = &mut self.slots[slot] {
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
    use rasl_signal::{CountSource, Frame, Payload, RollingCounter};

    fn frame(v: i64) -> Frame {
        Frame::new(
            "t",
            0.0,
            Payload::Counter(RollingCounter::new(v, 1 << 20, CountSource::issue()).unwrap()),
        )
    }

    fn key(node: &str) -> PortKey {
        (node.into(), "out".into())
    }

    fn taken(intake: &mut PushIntake) -> Vec<(String, u64)> {
        let mut out = Vec::new();
        intake.take(
            0.0,
            |key, f| {
                out.push((key.0.to_string(), f.payload().as_counter().unwrap().value()));
                None
            },
            drop,
        );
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
    fn test_a_jitter_group_plays_stamped_batches_on_time() {
        use rasl_graph::{JitterMode, JitterSpec, PushStamp};
        let hub = PushHub::new();
        let plain = hub.allocate(key("p"));
        let slots = hub.allocate_group(
            vec![key("a"), key("b")],
            JitterSpec {
                delay: 0.1,
                mode: JitterMode::Hold,
            },
        );
        let mut intake = PushIntake::new(Arc::clone(&hub));
        intake.add(hub.take_new());
        let stamp = PushStamp {
            seq: 7,
            arrival: 1.0,
            source: 1,
        };
        Pusher::push_all_stamped(
            vec![
                (hub.pusher(slots[0]), frame(1)),
                (hub.pusher(slots[1]), frame(2)),
                (hub.pusher(plain), frame(3)),
            ],
            stamp,
        )
        .unwrap();
        let take = |intake: &mut PushIntake, now: f64| {
            let mut out = Vec::new();
            intake.take(
                now,
                |key, f| {
                    out.push((key.0.to_string(), f.payload().as_counter().unwrap().value()));
                    None
                },
                drop,
            );
            out.sort();
            out
        };
        // The plain slot publishes at once; the group one delay after the arrival
        assert_eq!(take(&mut intake, 1.0), vec![("p".into(), 3)]);
        assert_eq!(intake.jitter().0.depth, 2);
        assert_eq!(
            take(&mut intake, 1.1),
            vec![("a".into(), 1), ("b".into(), 2)]
        );
        // Removing the group's first slot gives the group back
        let ends = intake.remove(&slots);
        assert_eq!(ends.len(), 1);
        assert!(matches!(ends[0], SlotEnd::Group(_)));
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
