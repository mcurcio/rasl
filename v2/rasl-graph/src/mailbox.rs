//! Handing data from the show thread to an I/O task without blocking the show thread.
//!
//! Sources and sinks do their I/O on other threads (owner, 2026-12-17: "all the I/O that
//! sources and sinks do should happen in other threads"): a sink's `pull` copies what it
//! sends into a [`Mailbox`] or a [`Queue`], and an async task owned by the node takes it
//! from there and talks to the network at its own pace. A source's I/O task does the same
//! the other way, and its `pull` takes the newest value.
//!
//! The show side never allocates, locks or makes a system call in the steady state: a
//! [`Mailbox`] is a triple buffer, a [`Queue`] a preallocated ring, and the wake is a
//! [`tokio::sync::Notify`], whose `notify_one` is an atomic update when the task is not
//! waiting, and otherwise takes Notify's short waiter lock once; that lock makes a system
//! call only if the reader is registering its wait at that same instant. Under a real-time
//! scheduler (`SCHED_FIFO`) that brief lock can still invert priority if a normal-priority
//! reader is preempted while holding it: microseconds, and rare, but not zero.

use std::sync::Arc;

use tokio::sync::Notify;

/// A latest-wins slot from one producer to one consumer: the consumer always gets the newest
/// value and skips any it was too slow to see (a frame to send, the last packet received).
/// Make one with [`mailbox`].
pub struct Mailbox<T: Send> {
    input: triple_buffer::Input<T>,
    notify: Arc<Notify>,
}

/// The consuming end of a [`Mailbox`].
pub struct MailboxReader<T: Send> {
    output: triple_buffer::Output<T>,
    notify: Arc<Notify>,
}

/// A [`Mailbox`] and its reader, every slot starting as `initial` (sized as the data will
/// be, so filling a slot never allocates).
pub fn mailbox<T: Clone + Send>(initial: T) -> (Mailbox<T>, MailboxReader<T>) {
    let (input, output) = triple_buffer::triple_buffer(&initial);
    let notify = Arc::new(Notify::new());
    (
        Mailbox {
            input,
            notify: Arc::clone(&notify),
        },
        MailboxReader { output, notify },
    )
}

impl<T: Send> Mailbox<T> {
    /// Fill a free slot in place with `fill` (it holds an older value: overwrite all of it)
    /// and publish it, waking the reader. Never blocks.
    pub fn put(&mut self, fill: impl FnOnce(&mut T)) {
        fill(self.input.input_buffer_mut());
        self.input.publish();
        self.notify.notify_one();
    }
}

impl<T: Send> MailboxReader<T> {
    /// The newest value, waiting until one is published that this reader has not seen.
    pub async fn next(&mut self) -> &T {
        while !self.output.updated() {
            self.notify.notified().await;
        }
        self.output.read()
    }

    /// The newest value without waiting, and whether it is new since the last read.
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
    notify: Arc<Notify>,
}

/// The consuming end of a [`Queue`].
pub struct QueueReader<T> {
    consumer: rtrb::Consumer<T>,
    notify: Arc<Notify>,
}

/// A [`Queue`] of `capacity` values and its reader. For a show side that never allocates,
/// `T` holds its data inline (an array), not in a `Vec`.
pub fn queue<T>(capacity: usize) -> (Queue<T>, QueueReader<T>) {
    let (producer, consumer) = rtrb::RingBuffer::new(capacity);
    let notify = Arc::new(Notify::new());
    (
        Queue {
            producer,
            notify: Arc::clone(&notify),
        },
        QueueReader { consumer, notify },
    )
}

impl<T> Queue<T> {
    /// Add `value`, waking the reader. Never blocks.
    ///
    /// # Errors
    /// The value back, if the queue is full.
    pub fn put(&mut self, value: T) -> Result<(), T> {
        match self.producer.push(value) {
            Ok(()) => {
                self.notify.notify_one();
                Ok(())
            }
            Err(rtrb::PushError::Full(value)) => Err(value),
        }
    }
}

impl<T> QueueReader<T> {
    /// The oldest value, waiting until there is one. `None` once the producer is gone and
    /// the queue is empty.
    pub async fn next(&mut self) -> Option<T> {
        loop {
            if let Ok(value) = self.consumer.pop() {
                return Some(value);
            }
            if self.consumer.is_abandoned() {
                return None;
            }
            self.notify.notified().await;
        }
    }
}
