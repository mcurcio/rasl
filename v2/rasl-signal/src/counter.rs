//! [`RollingCounter`]: a count that wraps, carried as a payload. A port of
//! `signal/counter.py`.
//!
//! A counter is not a matrix: no rows, no columns, no data, so it cannot be sliced,
//! repeated or merged with other sources into one port (the graph refuses those at load).

use std::collections::BTreeMap;

use crate::payload::{PayloadDescriptor, PayloadError, COUNTER};

/// A count that wraps at `modulus`; compare two readings with [`RollingCounter::advanced_since`].
///
/// Two readings `modulus` or more steps apart alias: with the default modulus of 65536, a
/// counter advanced once per sACN packet at 44 Hz aliases after more than 24 minutes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RollingCounter {
    value: u64,
    modulus: u64,
}

impl RollingCounter {
    /// The default modulus: 65536.
    pub const DEFAULT_MODULUS: u64 = 1 << 16;

    /// A counter at `value` wrapping at `modulus`.
    ///
    /// # Errors
    /// [`PayloadError`] with Python's message if `modulus` is below 2 or `value` is outside
    /// `[0, modulus)`.
    pub fn new(value: i64, modulus: i64) -> Result<Self, PayloadError> {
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

    /// A counter `by` steps on (negative or larger than the modulus too), wrapped.
    pub fn advanced(self, by: i64) -> Self {
        let m = self.modulus as i128;
        let value = (self.value as i128 + by as i128).rem_euclid(m);
        Self {
            value: value as u64,
            modulus: self.modulus,
        }
    }

    /// Steps from `previous` to this reading, in `[0, modulus)`, counting across the wrap.
    ///
    /// # Errors
    /// [`PayloadError`] if `previous` has another modulus.
    pub fn advanced_since(self, previous: Self) -> Result<u64, PayloadError> {
        if previous.modulus != self.modulus {
            return Err(PayloadError(format!(
                "Cannot compare counters of modulus {} and {}",
                self.modulus, previous.modulus
            )));
        }
        Ok((self.value + self.modulus - previous.value) % self.modulus)
    }

    /// The counter's introspection record: value and modulus.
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

impl Default for RollingCounter {
    fn default() -> Self {
        Self {
            value: 0,
            modulus: Self::DEFAULT_MODULUS,
        }
    }
}
