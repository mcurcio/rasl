//! A handoff slot: one place between a writer and a reader on different threads or tasks,
//! where a newer value pushes out one not yet taken ("latest wins, nothing queues").
//!
//! A sibling of [`crate::mailbox`]'s `Mailbox` and `Queue`, and woken the same way, through a
//! [`Bell`]: an immediate bell wakes the reader at once; a relayed bell only marks it, and the
//! bell's relay thread, at normal priority, does the waking. Consumers: the config reload
//! (`rasl_config::reload`: the next load waiting for the reload task) and the editor's
//! preview (`rasl_preview`: the next job waiting for the worker, and each job's answer).
//!
//! The slot itself is lock-free, by construction: it is one [`AtomicCell`] holding
//! `Option<Box<T>>`, which is pointer-sized, so every `put` and every take is one atomic swap
//! (the module-level assertion below refuses a target where it is not). Neither end takes a
//! lock in the slot or waits for the other; the only blocking is the reader's own wait.
//!
//! Waking the reader is the bell's, and costs what the reader's waker costs. The writer
//! marks the bell and then rings it, in `put` and when it is dropped, so no other party ever
//! has to ring. On an immediate bell the mark is the wake (ringing does nothing): a thread
//! unpark for [`HandoffReader::take_blocking`]; for a tokio task, tokio's schedule, which
//! may take that scheduler's lock (fine between control-side threads). On a relayed bell the
//! mark is an atomic store and the ring an atomic swap and a thread unpark; the relay thread,
//! at normal priority, does the waking. So a writer that must not touch the app's tokio
//! scheduler (the preview worker) writes to a slot on a relayed bell.
//!
//! No value is ever stranded: once the reader is dropped, the value waiting is dropped with
//! it and every later `put` gives its value straight back. Not for the show thread: `put`
//! allocates (one `Box`).
//!
//! Prior art: a conflating channel (`tokio::sync::watch`). That one cannot tell its writer
//! which value it pushed out, and both consumers must answer that value (SUPERSEDED, a
//! superseded preview job), and it locks. `arc-swap` would give the same swap through a new
//! dependency; `crossbeam-utils` is already built (for `triple_buffer`).

use std::future::poll_fn;
use std::sync::atomic::{fence, AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Poll, Wake, Waker};
use std::thread::Thread;

use crossbeam_utils::atomic::AtomicCell;

use crate::mailbox::{Bell, Signal};

// `Box<T>` is one pointer for every sized `T`, so this one check covers every slot. A
// module-level const, so `cargo check` evaluates it (a const block inside a generic function
// is evaluated only when the function is built for a type).
const _: () = assert!(
    AtomicCell::<Option<Box<u8>>>::is_lock_free(),
    "the handoff slot needs a lock-free pointer swap on this target"
);

struct Shared<T> {
    /// The value waiting: swapped in by `put`, swapped out by a take. Never locked.
    value: AtomicCell<Option<Box<T>>>,
    /// Set when the writer is dropped.
    closed: AtomicBool,
    /// Set when the reader is dropped: `put` then gives its value straight back.
    reader_gone: AtomicBool,
    /// The reader's wake-up, registered with `bell`.
    signal: Arc<Signal>,
    bell: Bell,
}

impl<T> Shared<T> {
    fn take(&self) -> Option<T> {
        self.value.take().map(|boxed| *boxed)
    }

    /// Mark the reader for the bell, then ring it: the writer's whole wake.
    fn wake_reader(&self) {
        self.bell.mark(&self.signal);
        self.bell.ring();
    }
}

/// The writing end. Not `Clone`: one writer. `Sync`, so callers on many tasks may share it
/// behind a reference; two `put`s at once are two swaps, and each gets back what it pushed
/// out.
pub struct HandoffWriter<T: Send> {
    shared: Arc<Shared<T>>,
}

/// The reading end. Not `Clone`: one reader.
pub struct HandoffReader<T: Send> {
    shared: Arc<Shared<T>>,
}

/// A new, empty slot whose writer wakes its reader through `bell` (as `mailbox` and `queue`).
/// Making one registers it with the bell (on a relayed bell, the bell's lock).
pub fn handoff<T: Send>(bell: &Bell) -> (HandoffWriter<T>, HandoffReader<T>) {
    let shared = Arc::new(Shared {
        value: AtomicCell::new(None),
        closed: AtomicBool::new(false),
        reader_gone: AtomicBool::new(false),
        signal: bell.register(),
        bell: bell.clone(),
    });
    (
        HandoffWriter {
            shared: Arc::clone(&shared),
        },
        HandoffReader { shared },
    )
}

impl<T: Send> HandoffWriter<T> {
    /// Leave `value` for the reader and wake it: mark the bell, then ring it. Returns the
    /// value this pushed out: the one put before and not yet taken, which the reader will
    /// never see. One atomic swap; never waits, never locks in the slot. After the reader is
    /// dropped, gives `value` straight back; when the reader is dropped during the put and
    /// this pushed a value out, gives back that one and drops `value` (which the reader
    /// would have dropped had it gone a moment later).
    pub fn put(&self, value: T) -> Option<T> {
        let shared = &self.shared;
        if shared.reader_gone.load(Ordering::Acquire) {
            return Some(value);
        }
        let pushed = shared.value.swap(Some(Box::new(value)));
        self.after_swap(pushed)
    }

    /// Whether the reader is gone: nothing put from now on will be read. A writer doing
    /// long work for the reader checks it to stop early (the preview worker, between ticks).
    pub fn reader_gone(&self) -> bool {
        self.shared.reader_gone.load(Ordering::Acquire)
    }

    /// The rest of `put` once its swap pushed out `pushed`.
    fn after_swap(&self, pushed: Option<Box<T>>) -> Option<T> {
        let shared = &self.shared;
        // Pairs with the reader's drop: either it sees this value and drops it, or this sees
        // it gone and takes back what waits, so nothing stays in a slot nobody reads
        fence(Ordering::SeqCst);
        if shared.reader_gone.load(Ordering::Relaxed) {
            // What waits is dropped with the reader, unless nothing was pushed out: then it
            // is the value given back. The pushed-out one is always given back
            let waiting = shared.take();
            return match pushed {
                Some(pushed) => Some(*pushed),
                None => waiting,
            };
        }
        shared.wake_reader();
        pushed.map(|boxed| *boxed)
    }
}

impl<T: Send> Drop for HandoffWriter<T> {
    /// Closes the slot and wakes the reader as `put` does (mark, then ring): the reader
    /// takes what waits, then gets `None`.
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
        self.shared.wake_reader();
    }
}

impl<T: Send> Drop for HandoffReader<T> {
    /// Drops the value waiting, if any (and so whatever it owns), and from then on every
    /// `put` gives its value straight back: no value is left in a slot nobody reads.
    fn drop(&mut self) {
        self.shared.reader_gone.store(true, Ordering::Release);
        fence(Ordering::SeqCst);
        drop(self.shared.take());
    }
}

impl<T: Send> HandoffReader<T> {
    /// The value waiting, or `Some(None)` when the writer is gone and nothing waits, or
    /// `None` to wait on.
    fn try_take(&self) -> Option<Option<T>> {
        if let Some(value) = self.shared.take() {
            return Some(Some(value));
        }
        // The writer's last put comes before its close: once the close is seen, a take
        // sees that put
        if self.shared.closed.load(Ordering::Acquire) {
            return Some(self.shared.take());
        }
        None
    }

    /// The value waiting, as soon as there is one (taking it empties the slot: one atomic
    /// swap); `None` once the writer is dropped and nothing waits. Cancel-safe: a value is
    /// taken only when the future completes. For a reader on an async task.
    pub async fn take(&mut self) -> Option<T> {
        poll_fn(|cx| {
            if let Some(taken) = self.try_take() {
                return Poll::Ready(taken);
            }
            self.shared.signal.waker.register(cx.waker());
            match self.try_take() {
                Some(taken) => Poll::Ready(taken),
                None => Poll::Pending,
            }
        })
        .await
    }

    /// [`take`](Self::take), parking the calling thread until a value or the close: for a
    /// reader on a thread of its own that runs no executor while it waits (the preview
    /// worker). The writer's wake is a thread unpark, which takes no lock.
    pub fn take_blocking(&mut self) -> Option<T> {
        let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
        loop {
            if let Some(taken) = self.try_take() {
                return taken;
            }
            self.shared.signal.waker.register(&waker);
            if let Some(taken) = self.try_take() {
                return taken;
            }
            // A wake between the check and here leaves the thread's token set: park returns
            std::thread::park();
        }
    }
}

/// A waker that unparks a thread.
struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    /// A value that counts its drops.
    struct Counted(Arc<AtomicUsize>);

    impl Drop for Counted {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_put_waits_for_the_reader_and_a_later_put_pushes_it_out() {
        let (writer, mut reader) = handoff::<u32>(&Bell::immediate());
        assert_eq!(writer.put(1), None);
        assert_eq!(writer.put(2), Some(1));
        assert_eq!(reader.take_blocking(), Some(2));
        assert_eq!(writer.put(3), None);
        drop(writer);
        // What waits is still taken after the close, then the close
        assert_eq!(reader.take_blocking(), Some(3));
        assert_eq!(reader.take_blocking(), None);
    }

    #[test]
    fn the_writer_sees_when_its_reader_is_gone() {
        let (writer, reader) = handoff::<u32>(&Bell::immediate());
        assert!(!writer.reader_gone());
        drop(reader);
        assert!(writer.reader_gone());
        assert_eq!(writer.put(1), Some(1));
    }

    #[tokio::test]
    async fn an_async_reader_is_woken_by_a_put_and_by_the_close() {
        let (writer, mut reader) = handoff::<u32>(&Bell::immediate());
        let task = tokio::spawn(async move {
            let first = reader.take().await;
            let second = reader.take().await;
            (first, second)
        });
        tokio::task::yield_now().await;
        assert_eq!(writer.put(7), None);
        tokio::task::yield_now().await;
        drop(writer);
        assert_eq!(task.await.unwrap(), (Some(7), None));
    }

    #[tokio::test]
    async fn a_cancelled_take_loses_nothing() {
        let (writer, mut reader) = handoff::<u32>(&Bell::immediate());
        let waited = tokio::time::timeout(Duration::from_millis(10), reader.take()).await;
        assert!(waited.is_err());
        writer.put(5);
        assert_eq!(reader.take().await, Some(5));
    }

    #[test]
    fn a_blocked_reader_thread_is_woken_by_a_put_from_another_thread() {
        let (writer, mut reader) = handoff::<u32>(&Bell::immediate());
        let thread = std::thread::spawn(move || reader.take_blocking());
        std::thread::sleep(Duration::from_millis(20));
        writer.put(9);
        assert_eq!(thread.join().unwrap(), Some(9));
    }

    #[test]
    fn on_a_relayed_bell_the_writer_alone_wakes_the_reader_through_the_relay() {
        let (bell, relay) = Bell::relayed();
        let relay = std::thread::spawn(move || relay.run());
        let (writer, mut reader) = handoff::<u32>(&bell);
        let thread = std::thread::spawn(move || {
            let first = reader.take_blocking();
            let second = reader.take_blocking();
            (first, second)
        });
        std::thread::sleep(Duration::from_millis(20));
        // No one but the writer rings: a put, then the writer's drop
        writer.put(4);
        std::thread::sleep(Duration::from_millis(20));
        drop(writer);
        assert_eq!(thread.join().unwrap(), (Some(4), None));
        bell.close();
        relay.join().unwrap();
    }

    #[test]
    fn a_dropped_reader_drops_what_waits_and_every_later_put_comes_back() {
        let drops = Arc::new(AtomicUsize::new(0));
        let (writer, reader) = handoff::<Counted>(&Bell::immediate());
        assert!(writer.put(Counted(Arc::clone(&drops))).is_none());
        drop(reader);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        let back = writer.put(Counted(Arc::clone(&drops)));
        assert!(back.is_some());
        drop(back);
        assert_eq!(drops.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_put_racing_the_readers_drop_gives_back_what_it_pushed_out() {
        let drops = Arc::new(AtomicUsize::new(0));
        let (writer, reader) = handoff::<(u32, Counted)>(&Bell::immediate());
        assert!(writer.put((1, Counted(Arc::clone(&drops)))).is_none());
        // A put's swap, then the reader's drop marking it gone (its take still to come),
        // then the rest of the put
        let pushed = writer
            .shared
            .value
            .swap(Some(Box::new((2, Counted(Arc::clone(&drops))))));
        writer.shared.reader_gone.store(true, Ordering::SeqCst);
        let back = writer.after_swap(pushed);
        // The value pushed out comes back (a superseded preview job is answered Superseded);
        // the one put is dropped
        assert_eq!(back.as_ref().map(|(n, _)| *n), Some(1));
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        drop(back);
        drop(reader);
        assert_eq!(drops.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_put_completes_while_the_reader_thread_is_stopped() {
        let (writer, mut reader) = handoff::<u32>(&Bell::immediate());
        // The reader is never scheduled while the writer puts: every put returns at once
        for n in 0..1000 {
            writer.put(n);
        }
        assert_eq!(reader.take_blocking(), Some(999));
    }
}
