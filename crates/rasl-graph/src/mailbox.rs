//! Handing data between the show thread and I/O tasks without the show thread blocking,
//! locking, allocating or making a system call.
//!
//! Sources and sinks do their I/O on other threads (owner, 2026-12-17: "all the I/O that
//! sources and sinks do should happen in other threads"): a sink's `pull` copies what it
//! sends into a [`Mailbox`] or a [`Queue`], and an async task owned by the node takes it
//! from there and talks to the network at its own pace. A source's I/O task does the same
//! the other way, and its `pull` takes the newest value with [`MailboxReader::latest`].
//!
//! The data paths are wait-free: a [`Mailbox`] is a triple buffer, a [`Queue`] a
//! preallocated ring. Waking the reader is what would cost the show thread: waking an async
//! task takes the executor's locks and usually a system call. So a writer on the show
//! thread does not wake anyone. It marks its mailbox and the runtime's [`Bell`]; once per
//! tick, after the pulls, the runtime calls [`Bell::ring`], which wakes one relay thread
//! (an atomic swap, and a futex wake if the relay sleeps: one system call per tick, taking
//! no lock any other thread holds), and the relay, at normal priority, wakes every marked
//! reader. A writer that is not on the show thread (a source's I/O task) uses
//! [`Bell::immediate`], which wakes its reader at once. While the show is not running and
//! its nodes stop, no tick rings: the runtime holds [`Bell::wake_at_once`], under which
//! every mark wakes its reader at once, as on an immediate bell (an event, no ringing
//! thread).
//!
//! Make mailboxes and queues where the node starts (`Node::start`, with
//! `NodeContext::bell`), never in `pull`: making one registers it with the bell, which
//! allocates and locks.
//!
//! Executor-agnostic: readers wait through an [`atomic_waker::AtomicWaker`], so any async
//! runtime can drive them.

use std::future::poll_fn;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::task::Poll;
use std::thread::Thread;

use atomic_waker::AtomicWaker;

/// One reader's wake-up: marked by its writer, woken by the bell.
#[derive(Default)]
pub(crate) struct Signal {
    marked: AtomicBool,
    pub(crate) waker: AtomicWaker,
}

impl Signal {
    fn wake(&self) {
        self.marked.store(false, Ordering::Release);
        self.waker.wake();
    }
}

#[derive(Default)]
struct BellInner {
    relayed: bool,
    rung: AtomicBool,
    closed: AtomicBool,
    /// While set ([`Bell::wake_at_once`]), a mark wakes its reader at once.
    at_once: AtomicBool,
    relay: OnceLock<Thread>,
    signals: Mutex<Vec<Weak<Signal>>>,
    /// The signals one wake round holds while it wakes them, reused so a round allocates
    /// nothing once it has grown.
    woken: Mutex<Vec<Arc<Signal>>>,
}

/// How a writer wakes its reader: at once ([`Bell::immediate`]), or through the runtime's
/// relay once per tick ([`Bell::relayed`]). Cheap to clone; every clone is the same bell.
#[derive(Clone)]
pub struct Bell {
    inner: Arc<BellInner>,
}

/// The relay side of a [`Bell::relayed`] bell: run it on a thread of its own
/// ([`BellRelay::run`]), at normal priority.
pub struct BellRelay {
    inner: Arc<BellInner>,
}

impl Bell {
    /// A bell whose writers wake their readers at once: for writers that are not on the show
    /// thread, and for tests.
    pub fn immediate() -> Self {
        Self {
            inner: Arc::default(),
        }
    }

    /// A bell whose writers only mark their readers, and its relay, which wakes them when
    /// the bell is rung. The runtime makes one for the show thread.
    pub fn relayed() -> (Self, BellRelay) {
        let inner = Arc::new(BellInner {
            relayed: true,
            ..BellInner::default()
        });
        (
            Self {
                inner: Arc::clone(&inner),
            },
            BellRelay { inner },
        )
    }

    /// Wake the relay if any writer marked a reader since the last ring. The show thread
    /// calls it once per tick, after the pulls. Never blocks; a futex wake at most.
    pub fn ring(&self) {
        if self.inner.rung.swap(false, Ordering::AcqRel) {
            if let Some(relay) = self.inner.relay.get() {
                relay.unpark();
            }
        }
    }

    /// Stop the relay: [`BellRelay::run`] returns after waking every marked reader.
    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::Release);
        if let Some(relay) = self.inner.relay.get() {
            relay.unpark();
        }
    }

    /// How many mailboxes and queues made on this bell still have a writer or a reader
    /// alive. Counts only a relayed bell's: an immediate bell keeps no list. For leak checks
    /// (a stopped node should have dropped its own).
    pub fn live_mailboxes(&self) -> usize {
        let signals = self.inner.signals.lock().unwrap_or_else(|e| e.into_inner());
        signals.iter().filter(|s| s.strong_count() > 0).count()
    }

    pub(crate) fn register(&self) -> Arc<Signal> {
        let signal = Arc::new(Signal::default());
        if self.inner.relayed {
            let mut signals = self.inner.signals.lock().unwrap_or_else(|e| e.into_inner());
            signals.retain(|s| s.strong_count() > 0);
            signals.push(Arc::downgrade(&signal));
        }
        signal
    }

    /// Until the guard is dropped, every mark on this bell wakes its reader at once, as on
    /// an immediate bell, and the readers marked before it are woken now: for the control
    /// side while the show does not run (the runtime stopping its nodes, when no tick rings
    /// and every writer is on the control side). Never hold it while the show thread runs:
    /// its writes would then wake tasks. Nothing to do on an immediate bell.
    pub fn wake_at_once(&self) -> WakeAtOnce {
        if self.inner.relayed {
            // Pairs with `mark`: a mark this store misses is one whose marker sees it set
            self.inner.at_once.store(true, Ordering::SeqCst);
            self.inner.wake_marked();
        }
        WakeAtOnce(self.clone())
    }

    pub(crate) fn mark(&self, signal: &Signal) {
        if self.inner.relayed {
            // SeqCst, pairing with `wake_at_once`: the mark is seen by its wake round, or
            // this sees the flag and wakes the reader itself (both wakes do no harm)
            signal.marked.store(true, Ordering::SeqCst);
            self.inner.rung.store(true, Ordering::Release);
            if self.inner.at_once.load(Ordering::SeqCst) {
                signal.wake();
            }
        } else {
            signal.waker.wake();
        }
    }
}

/// While alive, the bell's marks wake their readers at once ([`Bell::wake_at_once`]).
#[must_use = "the bell wakes at once only while the guard lives"]
pub struct WakeAtOnce(Bell);

impl Drop for WakeAtOnce {
    fn drop(&mut self) {
        self.0.inner.at_once.store(false, Ordering::SeqCst);
    }
}

impl std::fmt::Debug for WakeAtOnce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("WakeAtOnce").finish()
    }
}

impl BellInner {
    /// Wake every marked reader, once.
    fn wake_marked(&self) {
        let mut woken = self.woken.lock().unwrap_or_else(|e| e.into_inner());
        {
            let signals = self.signals.lock().unwrap_or_else(|e| e.into_inner());
            woken.extend(signals.iter().filter_map(Weak::upgrade));
        }
        for signal in woken.drain(..) {
            if signal.marked.load(Ordering::SeqCst) {
                signal.wake();
            }
        }
    }
}

impl std::fmt::Debug for Bell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bell")
            .field("relayed", &self.inner.relayed)
            .finish_non_exhaustive()
    }
}

impl BellRelay {
    /// Wake every marked reader, once. [`BellRelay::run`] calls it on every ring; a runtime
    /// that drives the show inline (a test, a simulated clock) may call it itself.
    pub fn wake_marked(&self) {
        self.inner.wake_marked();
    }

    /// Wait for rings and wake the marked readers, until [`Bell::close`]. Blocks: run it on
    /// its own thread.
    pub fn run(self) {
        self.run_with(|| {});
    }

    /// [`BellRelay::run`], calling `after_round` after each wake round and before the
    /// relay looks for the close: where a test puts a mark and a close.
    fn run_with(self, mut after_round: impl FnMut()) {
        let _ = self.inner.relay.set(std::thread::current());
        loop {
            self.wake_marked();
            after_round();
            if self.inner.closed.load(Ordering::Acquire) {
                // A reader marked after the round above and before the close is woken too
                self.wake_marked();
                return;
            }
            std::thread::park();
        }
    }
}

impl std::fmt::Debug for BellRelay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BellRelay").finish_non_exhaustive()
    }
}

/// A latest-wins slot from one producer to one consumer: the consumer always gets the newest
/// value and skips any it was too slow to see (a frame to send, the last packet received).
/// Make one with [`mailbox`].
pub struct Mailbox<T: Send> {
    input: triple_buffer::Input<T>,
    signal: Arc<Signal>,
    bell: Bell,
}

/// The consuming end of a [`Mailbox`].
pub struct MailboxReader<T: Send> {
    output: triple_buffer::Output<T>,
    signal: Arc<Signal>,
}

/// A [`Mailbox`] whose writer wakes its reader through `bell`, and its reader, every slot
/// starting as `initial` (sized as the data will be, so filling a slot never allocates).
pub fn mailbox<T: Clone + Send>(initial: T, bell: &Bell) -> (Mailbox<T>, MailboxReader<T>) {
    let (input, output) = triple_buffer::triple_buffer(&initial);
    let signal = bell.register();
    (
        Mailbox {
            input,
            signal: Arc::clone(&signal),
            bell: bell.clone(),
        },
        MailboxReader { output, signal },
    )
}

impl<T: Send> Mailbox<T> {
    /// Fill a free slot in place with `fill` (it holds an older value: overwrite all of it)
    /// and publish it, marking the reader for the bell. Returns whether it replaced a value
    /// the reader never took (it is behind). Wait-free.
    pub fn put(&mut self, fill: impl FnOnce(&mut T)) -> bool {
        fill(self.input.input_buffer_mut());
        let replaced = self.input.publish();
        self.bell.mark(&self.signal);
        replaced
    }
}

impl<T: Send> MailboxReader<T> {
    /// The newest value, waiting until one is published that this reader has not seen.
    pub async fn next(&mut self) -> &T {
        poll_fn(|cx| {
            if self.output.updated() {
                return Poll::Ready(());
            }
            self.signal.waker.register(cx.waker());
            if self.output.updated() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        self.output.read()
    }

    /// The newest value without waiting, and whether it is new since the last read.
    /// Wait-free: a show-side reader uses this.
    pub fn latest(&mut self) -> (&T, bool) {
        let updated = self.output.update();
        (self.output.output_buffer(), updated)
    }
}

/// A bounded first-in first-out queue from one producer to one consumer, for data that must
/// all arrive (every packet of a sequence). The producer never waits: a full queue refuses
/// the value, and the caller counts the drop. Make one with [`queue`].
pub struct Queue<T> {
    producer: rtrb::Producer<T>,
    signal: Arc<Signal>,
    bell: Bell,
}

/// The consuming end of a [`Queue`].
pub struct QueueReader<T> {
    consumer: rtrb::Consumer<T>,
    signal: Arc<Signal>,
}

/// A [`Queue`] of `capacity` values whose writer wakes its reader through `bell`, and its
/// reader. For a show side that never allocates, `T` holds its data inline (an array), not
/// in a `Vec`.
pub fn queue<T>(capacity: usize, bell: &Bell) -> (Queue<T>, QueueReader<T>) {
    let (producer, consumer) = rtrb::RingBuffer::new(capacity);
    let signal = bell.register();
    (
        Queue {
            producer,
            signal: Arc::clone(&signal),
            bell: bell.clone(),
        },
        QueueReader { consumer, signal },
    )
}

impl<T> Queue<T> {
    /// Whether [`Queue::put`] would refuse a value now. Room seen here stays: only this end
    /// adds values. Wait-free.
    pub fn is_full(&self) -> bool {
        self.producer.is_full()
    }

    /// Add `value`, marking the reader for the bell. Wait-free.
    ///
    /// # Errors
    /// The value back, if the queue is full.
    pub fn put(&mut self, value: T) -> Result<(), T> {
        match self.producer.push(value) {
            Ok(()) => {
                self.bell.mark(&self.signal);
                Ok(())
            }
            Err(rtrb::PushError::Full(value)) => Err(value),
        }
    }
}

impl<T> Drop for Queue<T> {
    /// Wake the reader, so it sees the queue abandoned once it is empty.
    fn drop(&mut self) {
        self.bell.mark(&self.signal);
    }
}

impl<T> QueueReader<T> {
    /// The oldest value, waiting until there is one. `None` once the producer is gone and
    /// the queue is empty.
    pub async fn next(&mut self) -> Option<T> {
        poll_fn(|cx| {
            if let Ok(value) = self.consumer.pop() {
                return Poll::Ready(Some(value));
            }
            if self.consumer.is_abandoned() {
                return Poll::Ready(None);
            }
            self.signal.waker.register(cx.waker());
            match self.consumer.pop() {
                Ok(value) => Poll::Ready(Some(value)),
                Err(_) if self.consumer.is_abandoned() => Poll::Ready(None),
                Err(_) => Poll::Pending,
            }
        })
        .await
    }

    /// The oldest value without waiting. Wait-free: a show-side reader uses this.
    pub fn try_next(&mut self) -> Option<T> {
        self.consumer.pop().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use std::sync::atomic::AtomicUsize;
    use std::task::{Context, Wake, Waker};

    use crate::handoff::handoff;

    /// A waker that counts its wakes.
    #[derive(Default)]
    struct Count(AtomicUsize);

    impl Wake for Count {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn put_says_whether_it_replaced_a_value_the_reader_never_took() {
        let (mut mailbox, mut reader) = mailbox(0_u32, &Bell::immediate());
        assert!(!mailbox.put(|n| *n = 1));
        assert!(mailbox.put(|n| *n = 2), "1 was never read");
        assert_eq!(reader.latest(), (&2, true));
        assert!(!mailbox.put(|n| *n = 3));
    }

    #[test]
    fn under_wake_at_once_a_mark_wakes_its_reader_with_no_ring_and_no_relay() {
        let (bell, _relay) = Bell::relayed();
        let (mut before, mut early) = mailbox(0_u32, &bell);
        let (mut during, mut late) = mailbox(0_u32, &bell);
        let woken = Arc::new(Count::default());
        let waker = Waker::from(Arc::clone(&woken));
        let mut cx = Context::from_waker(&waker);
        let mut early_next = Box::pin(early.next());
        let mut late_next = Box::pin(late.next());
        assert!(early_next.as_mut().poll(&mut cx).is_pending());
        assert!(late_next.as_mut().poll(&mut cx).is_pending());
        // Marked before the guard: woken when it is taken
        before.put(|n| *n = 1);
        assert_eq!(
            woken.0.load(Ordering::SeqCst),
            0,
            "a mark alone wakes nobody"
        );
        let at_once = bell.wake_at_once();
        assert_eq!(woken.0.load(Ordering::SeqCst), 1);
        // Marked under the guard: woken by the mark itself
        during.put(|n| *n = 2);
        assert_eq!(woken.0.load(Ordering::SeqCst), 2);
        drop(at_once);
        assert!(early_next.as_mut().poll(&mut cx).is_ready());
        assert!(late_next.as_mut().poll(&mut cx).is_ready());
        drop((early_next, late_next));
        // After the guard, a mark only marks again (the relay or a ring would wake)
        let mut again = Box::pin(late.next());
        assert!(again.as_mut().poll(&mut cx).is_pending());
        during.put(|n| *n = 3);
        assert_eq!(woken.0.load(Ordering::SeqCst), 2);
        assert!(
            again.as_mut().poll(&mut cx).is_ready(),
            "the value is there"
        );
    }

    #[test]
    fn a_reader_marked_after_the_relays_last_round_and_before_the_close_is_woken() {
        let (bell, relay) = Bell::relayed();
        let (writer, mut reader) = handoff::<u32>(&bell);
        let woken = Arc::new(Count::default());
        let waker = Waker::from(Arc::clone(&woken));
        // The reader waits (a PreviewJob on its answer)
        let mut take = Box::pin(reader.take());
        assert!(take
            .as_mut()
            .poll(&mut Context::from_waker(&waker))
            .is_pending());
        // After the relay's round and before it looks for the close: the writer is dropped
        // unanswered (marking the reader and ringing), then the bell closes (a preview
        // worker panicking through a job just before its CloseRelay guard)
        let mut writer = Some(writer);
        relay.run_with(|| {
            if let Some(writer) = writer.take() {
                drop(writer);
                bell.close();
            }
        });
        assert_eq!(
            woken.0.load(Ordering::SeqCst),
            1,
            "the relay woke the reader"
        );
        assert!(take
            .as_mut()
            .poll(&mut Context::from_waker(&waker))
            .is_ready());
    }
}
