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
//! [`Bell::immediate`], which wakes its reader at once.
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

    pub(crate) fn mark(&self, signal: &Signal) {
        if self.inner.relayed {
            signal.marked.store(true, Ordering::Release);
            self.inner.rung.store(true, Ordering::Release);
        } else {
            signal.waker.wake();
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
        let mut woken = self.inner.woken.lock().unwrap_or_else(|e| e.into_inner());
        {
            let signals = self.inner.signals.lock().unwrap_or_else(|e| e.into_inner());
            woken.extend(signals.iter().filter_map(Weak::upgrade));
        }
        for signal in woken.drain(..) {
            if signal.marked.load(Ordering::Acquire) {
                signal.wake();
            }
        }
    }

    /// Wait for rings and wake the marked readers, until [`Bell::close`]. Blocks: run it on
    /// its own thread.
    pub fn run(self) {
        let _ = self.inner.relay.set(std::thread::current());
        loop {
            self.wake_marked();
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
    /// and publish it, marking the reader for the bell. Wait-free.
    pub fn put(&mut self, fill: impl FnOnce(&mut T)) {
        fill(self.input.input_buffer_mut());
        self.input.publish();
        self.bell.mark(&self.signal);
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
