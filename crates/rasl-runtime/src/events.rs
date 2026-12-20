//! The show thread's log events, handed to the control side through preallocated rings.
//!
//! On the show thread a `tracing` event never reaches the application's subscriber (which
//! may lock, write to a terminal or a socket, or one day export to OpenTelemetry). The
//! thread's own subscriber ([`ShowSubscriber`]) writes the event's fields into a text
//! buffer taken from a ring of empty ones, and puts it on a second ring; the control side
//! ([`EventDrain`]) emits it through the application's subscriber as the
//! `rasl_runtime::show` target, and hands the buffer back. In the steady state the show
//! thread allocates nothing and takes no lock for a log line. When no empty buffer is left
//! (the control side is behind), the event is counted and dropped, never waited for.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

/// Events in flight at most; also how many text buffers there are.
const CAPACITY: usize = 256;
/// Bytes of one event's text; longer text is cut.
const TEXT_BYTES: usize = 512;

/// One event from the show thread.
struct ShowEvent {
    level: Level,
    /// The event's own target and source line, for the re-emitted event.
    origin: &'static Metadata<'static>,
    text: String,
}

/// The show thread's subscriber: see the module docs. Install it on the show thread only
/// (`tracing::subscriber::set_default`).
pub(crate) struct ShowSubscriber {
    full: std::sync::Mutex<rtrb::Producer<ShowEvent>>,
    empty: std::sync::Mutex<rtrb::Consumer<String>>,
    max_level: tracing::level_filters::LevelFilter,
    dropped: Arc<AtomicU64>,
}

/// The control side's end: re-emits the show thread's events.
pub(crate) struct EventDrain {
    full: rtrb::Consumer<ShowEvent>,
    empty: rtrb::Producer<String>,
    dropped: Arc<AtomicU64>,
    reported: u64,
}

/// A subscriber for the show thread, passing events up to `max_level` (the application's:
/// `LevelFilter::current()`), and its drain, with every text buffer preallocated.
pub(crate) fn event_rings(
    max_level: tracing::level_filters::LevelFilter,
) -> (ShowSubscriber, EventDrain) {
    let (full_tx, full_rx) = rtrb::RingBuffer::new(CAPACITY);
    let (mut empty_tx, empty_rx) = rtrb::RingBuffer::new(CAPACITY);
    for _ in 0..CAPACITY {
        let _ = empty_tx.push(String::with_capacity(TEXT_BYTES));
    }
    let dropped = Arc::new(AtomicU64::new(0));
    (
        ShowSubscriber {
            // Only the show thread touches these: the locks are never contended
            full: std::sync::Mutex::new(full_tx),
            empty: std::sync::Mutex::new(empty_rx),
            max_level,
            dropped: Arc::clone(&dropped),
        },
        EventDrain {
            full: full_rx,
            empty: empty_tx,
            dropped,
            reported: 0,
        },
    )
}

/// Writes into a string up to its capacity, never growing it.
struct Bounded<'a>(&'a mut String);

impl std::fmt::Write for Bounded<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let room = self.0.capacity() - self.0.len();
        if s.len() <= room {
            self.0.push_str(s);
            return Ok(());
        }
        let mut cut = room;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        self.0.push_str(&s[..cut]);
        Err(std::fmt::Error)
    }
}

struct Fields<'a>(Bounded<'a>);

impl Visit for Fields<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let out = &mut self.0;
        let _ = if out.0.is_empty() {
            Ok(())
        } else {
            out.write_str(" ")
        };
        let _ = if field.name() == "message" {
            write!(out, "{value:?}")
        } else {
            write!(out, "{}={value:?}", field.name())
        };
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.record_debug(field, &format_args!("{value}"));
    }
}

impl Subscriber for ShowSubscriber {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.is_event() && *metadata.level() <= self.max_level
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(self.max_level)
    }

    fn new_span(&self, _span: &Attributes<'_>) -> Id {
        // No spans on the show thread: every span is the same, unrecorded one
        Id::from_u64(1)
    }

    fn record(&self, _span: &Id, _values: &Record<'_>) {}

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let Ok(mut empty) = self.empty.try_lock() else {
            return;
        };
        let Ok(mut text) = empty.pop() else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        drop(empty);
        text.clear();
        event.record(&mut Fields(Bounded(&mut text)));
        let metadata = event.metadata();
        let item = ShowEvent {
            level: *metadata.level(),
            origin: metadata,
            text,
        };
        // There are as many buffers as slots, so with a buffer in hand the ring has room
        let pushed = self
            .full
            .try_lock()
            .is_ok_and(|mut full| full.push(item).is_ok());
        if !pushed {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn enter(&self, _span: &Id) {}

    fn exit(&self, _span: &Id) {}
}

impl EventDrain {
    /// The texts of the events logged since the last call, taken off the ring: for tests
    /// that check what was logged.
    #[cfg(test)]
    pub(crate) fn texts(&mut self) -> Vec<String> {
        let mut texts = Vec::new();
        while let Ok(event) = self.full.pop() {
            texts.push(event.text);
        }
        texts
    }

    /// Emit every event the show thread logged since the last call through the
    /// application's subscriber, and say how many were dropped meanwhile.
    pub(crate) fn drain(&mut self) {
        while let Ok(ShowEvent {
            level,
            origin,
            mut text,
        }) = self.full.pop()
        {
            // The event's own place ("event src/executor.rs:360"), then its text
            let at = origin.name();
            match level {
                Level::ERROR => tracing::error!(target: "rasl_runtime::show", at, "{text}"),
                Level::WARN => tracing::warn!(target: "rasl_runtime::show", at, "{text}"),
                Level::INFO => tracing::info!(target: "rasl_runtime::show", at, "{text}"),
                Level::DEBUG => tracing::debug!(target: "rasl_runtime::show", at, "{text}"),
                Level::TRACE => tracing::trace!(target: "rasl_runtime::show", at, "{text}"),
            }
            text.clear();
            let _ = self.empty.push(text);
        }
        let dropped = self.dropped.load(Ordering::Relaxed);
        if dropped > self.reported {
            tracing::warn!(
                target: "rasl_runtime::show",
                dropped = dropped - self.reported,
                "show_log_events_dropped"
            );
            self.reported = dropped;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_an_event_crosses_with_its_fields_and_its_buffer_comes_back() {
        let (subscriber, mut drain) = event_rings(tracing::level_filters::LevelFilter::TRACE);
        let dropped = Arc::clone(&drain.dropped);
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(tick = 7, sinks = ?["a"], "tick_late");
        });
        let event = drain.full.peek().expect("one event");
        assert_eq!(event.level, Level::WARN);
        assert_eq!(event.text, r#"tick_late tick=7 sinks=["a"]"#);
        assert!(event.text.capacity() >= TEXT_BYTES);
        drain.drain();
        assert_eq!(drain.empty.slots(), 0, "every buffer is back");
        assert_eq!(dropped.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn test_with_no_buffer_left_an_event_is_dropped_and_counted() {
        let (subscriber, drain) = event_rings(tracing::level_filters::LevelFilter::TRACE);
        let dropped = Arc::clone(&drain.dropped);
        tracing::subscriber::with_default(subscriber, || {
            for i in 0..CAPACITY + 3 {
                tracing::info!(i, "busy");
            }
        });
        assert_eq!(dropped.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn test_long_text_is_cut_not_grown() {
        let mut text = String::with_capacity(8);
        let capacity = text.capacity();
        let _ = write!(Bounded(&mut text), "{}", "é".repeat(10));
        assert_eq!(text.capacity(), capacity);
        assert!(text.len() <= capacity && text.chars().all(|c| c == 'é'));
    }
}
