//! Counts: how many times something happened, carried as a payload, and read by the nodes
//! they drive. [`RollingCounter`] is a port of `signal/counter.py`, with a source added.
//!
//! - [`RollingCounter`]: a count that wraps, and the [`CountSource`] it belongs to: one life
//!   of the count, from 0. New counts are made with [`RollingCounter::start`], which issues
//!   a new source; each owner (a Home Assistant button's press count, an sACN receiver's
//!   packet count for a universe, a `Rises` node) calls it whenever its count starts (or
//!   starts again) at 0, so a restarted count comes with a new source.
//!   [`RollingCounter::new`] takes the source it is given.
//! - [`CountReader`]: what a node holds for each count it reads: the steps since its last
//!   reading from the same source. A moment travels as a count that only grows, so a reader
//!   pulled at any rate, or one pull late, sees every step once, from its first reading of
//!   the source on: a step that comes before that reading (one reader pull after the reader
//!   starts or is rewired, or after its source changes) is part of the first reading, which
//!   never fires.
//! - [`rose`]: the one rising-edge rule for a bool read pull by pull.
//!
//! A counter is not a matrix: no rows, no columns, no data, so it cannot be sliced,
//! repeated or merged with other sources into one port (the graph refuses those at load).

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::payload::{PayloadDescriptor, PayloadError, COUNTER};

/// One life of a count, from 0 until its owner drops it. Unique within the process: a
/// reader that sees another source knows the count it held is not this one (another
/// thing's count, or the same thing's count restarted), and takes no steps from it.
///
/// Process-local: it names a count's life inside one rasl, never data (it is not in a
/// counter's [`RollingCounter::describe`] record).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CountSource(NonZeroU64);

impl CountSource {
    /// A source no other has been or will be in this process.
    pub fn issue() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        Self(NonZeroU64::new(id).expect("a source id never wraps to 0"))
    }
}

/// A count that wraps at `modulus`, of one [`CountSource`]; compare two readings with
/// [`RollingCounter::advanced_since`], or read them pull by pull with a [`CountReader`].
///
/// Two readings `modulus` or more steps apart alias: with the default modulus of 65536, a
/// counter advanced once per sACN packet at 44 Hz aliases after more than 24 minutes.
///
/// Equal readings have one value, modulus and source. Its `Debug` shows value and modulus
/// only: the source is process-local and differs run to run, so output that prints a counter
/// (a console sink) stays the same from run to run.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct RollingCounter {
    value: u64,
    modulus: u64,
    source: CountSource,
}

impl std::fmt::Debug for RollingCounter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RollingCounter")
            .field("value", &self.value)
            .field("modulus", &self.modulus)
            .finish()
    }
}

impl RollingCounter {
    /// The default modulus: 65536.
    pub const DEFAULT_MODULUS: u64 = 1 << 16;

    /// A count at 0 with the default modulus, of a new source: what an owner makes whenever
    /// its count starts (or starts again) at 0.
    pub fn start() -> Self {
        Self {
            value: 0,
            modulus: Self::DEFAULT_MODULUS,
            source: CountSource::issue(),
        }
    }

    /// A counter of `source` at `value`, wrapping at `modulus`.
    ///
    /// # Errors
    /// [`PayloadError`] with Python's message if `modulus` is below 2 or `value` is outside
    /// `[0, modulus)`.
    pub fn new(value: i64, modulus: i64, source: CountSource) -> Result<Self, PayloadError> {
        if modulus < 2 {
            return Err(PayloadError(format!(
                "RollingCounter modulus must be at least 2, got {modulus}"
            )));
        }
        if !(0..modulus).contains(&value) {
            return Err(PayloadError(format!(
                "RollingCounter value must be in [0, {modulus}), got {value}"
            )));
        }
        Ok(Self {
            value: value as u64,
            modulus: modulus as u64,
            source,
        })
    }

    /// The count, in `[0, modulus)`.
    pub fn value(self) -> u64 {
        self.value
    }

    /// The modulus.
    pub fn modulus(self) -> u64 {
        self.modulus
    }

    /// The source: the life of the count this reading belongs to.
    pub fn source(self) -> CountSource {
        self.source
    }

    /// A counter `by` steps on (negative or larger than the modulus too), wrapped; the
    /// same source.
    pub fn advanced(self, by: i64) -> Self {
        let m = self.modulus as i128;
        let value = (self.value as i128 + by as i128).rem_euclid(m);
        Self {
            value: value as u64,
            ..self
        }
    }

    /// Steps from `previous` to this reading, in `[0, modulus)`, counting across the wrap.
    ///
    /// # Errors
    /// [`PayloadError`] if `previous` has another modulus or another source (the steps
    /// between two lives of a count, or two counts, mean nothing).
    pub fn advanced_since(self, previous: Self) -> Result<u64, PayloadError> {
        if previous.modulus != self.modulus {
            return Err(PayloadError(format!(
                "Cannot compare counters of modulus {} and {}",
                self.modulus, previous.modulus
            )));
        }
        if previous.source != self.source {
            return Err(PayloadError(
                "Cannot compare counters of two sources".into(),
            ));
        }
        Ok((self.value + self.modulus - previous.value) % self.modulus)
    }

    /// The counter's introspection record: value and modulus (Python's; the source is
    /// process-local, not data).
    pub fn describe(self) -> PayloadDescriptor {
        let mut attrs = BTreeMap::new();
        attrs.insert("value", self.value.to_string());
        attrs.insert("modulus", self.modulus.to_string());
        PayloadDescriptor {
            type_name: COUNTER.class_name,
            domain: COUNTER.domain,
            attrs,
        }
    }
}

/// What a node holds for one count it reads (a CueStack's `go`): each pull it takes that
/// pull's reading and gives the steps since its last reading from the same source.
///
/// - A first reading gives 0: a count that was already at 41 when the reader started is 41
///   moments from before it, not 41 new ones.
/// - A reading from another source gives 0 and is the new first reading: the input was
///   rewired to another count, or its owner restarted the count at 0.
/// - No reading (no frame, or a frame that is not a counter) gives 0 and forgets the source,
///   so the next reading is a first one.
///
/// So a reader never fires on a first reading or a new source, and over any run of readings
/// from one source it gives each step once, whatever its pull rate. A step that comes before
/// the first reading of a run (before the reader's first pull after it starts or is rewired)
/// is in that reading, so it gives nothing. It allocates nothing,
/// queues nothing and never fails. A node keeps it as its state: a reader node kept across a
/// reload keeps it, a restarted one starts fresh.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CountReader {
    last: Option<RollingCounter>,
}

impl CountReader {
    /// Take this pull's reading; the steps since the last reading from its source.
    pub fn read(&mut self, reading: Option<RollingCounter>) -> u64 {
        let steps = match (self.last, reading) {
            (Some(before), Some(now)) => now.advanced_since(before).unwrap_or(0),
            _ => 0,
        };
        self.last = reading;
        steps
    }
}

/// Whether a bool's reading `now` after the reading `before` is a rising edge: false to
/// true. The first reading never is (`before` is `None`), so a node's start or a live
/// reload never fires.
pub fn rose(before: Option<bool>, now: bool) -> bool {
    before == Some(false) && now
}
