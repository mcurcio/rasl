//! A latency histogram that records without allocating, locking or growing: fixed buckets
//! on a log scale (16 per power of two, so each is at most 1/16 of its value wide), plus the
//! exact maximum. For the tail of the show's wake-up lateness (p99.99, max), which a window
//! of recent samples cannot show.

/// Buckets: values below 16 ns each have their own; above, 16 per power of two up to 2^64.
const BUCKETS: usize = 61 * 16;

/// Counts of durations in nanoseconds, in fixed log-scale buckets.
#[derive(Clone, PartialEq, Eq)]
pub struct LatencyHistogram {
    counts: [u64; BUCKETS],
    count: u64,
    sum_ns: u64,
    max_ns: u64,
    /// Values that were negative (early), counted as 0.
    early: u64,
}

impl Default for LatencyHistogram {
    fn default() -> Self {
        Self {
            counts: [0; BUCKETS],
            count: 0,
            sum_ns: 0,
            max_ns: 0,
            early: 0,
        }
    }
}

impl std::fmt::Debug for LatencyHistogram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LatencyHistogram")
            .field("count", &self.count)
            .field("p50_ms", &self.quantile_ms(0.5))
            .field("p99_ms", &self.quantile_ms(0.99))
            .field("p99_99_ms", &self.quantile_ms(0.9999))
            .field("max_ms", &self.max_ms())
            .finish()
    }
}

fn index(ns: u64) -> usize {
    if ns < 16 {
        return ns as usize;
    }
    let exponent = 63 - ns.leading_zeros() as usize; // 4 or more
    let sub = ((ns >> (exponent - 4)) & 15) as usize;
    (exponent - 3) * 16 + sub
}

/// The largest value bucket `i` holds.
fn upper(i: usize) -> u64 {
    if i < 16 {
        return i as u64;
    }
    let exponent = i / 16 + 3;
    let sub = (i % 16) as u64;
    let width = 1u64 << (exponent - 4);
    ((16 + sub) << (exponent - 4)).saturating_add(width - 1)
}

impl LatencyHistogram {
    /// Record a duration in milliseconds; a negative one (early) counts as 0.
    pub fn record_ms(&mut self, ms: f64) {
        let ns = if ms > 0.0 {
            (ms * 1e6) as u64
        } else {
            self.early += 1;
            0
        };
        self.counts[index(ns)] += 1;
        self.count += 1;
        self.sum_ns = self.sum_ns.saturating_add(ns);
        self.max_ns = self.max_ns.max(ns);
    }

    /// Values recorded.
    pub fn count(&self) -> u64 {
        self.count
    }

    /// Values that were negative, recorded as 0.
    pub fn early(&self) -> u64 {
        self.early
    }

    /// The exact largest value, milliseconds.
    pub fn max_ms(&self) -> f64 {
        self.max_ns as f64 / 1e6
    }

    /// The values at most each of `bounds` (seconds, rising), and their sum. A bound inside
    /// one of this histogram's own buckets leaves that whole bucket to the next bound, so a
    /// value up to 1/16 below a bound may be counted only in the next.
    pub fn durations(&self, bounds: &[f64]) -> crate::Durations {
        let mut buckets = Vec::with_capacity(bounds.len());
        let (mut i, mut seen) = (0, 0);
        for bound in bounds {
            let bound_ns = (bound * 1e9).round() as u64;
            while i < BUCKETS && upper(i) <= bound_ns {
                seen += self.counts[i];
                i += 1;
            }
            buckets.push((*bound, seen));
        }
        crate::Durations {
            buckets,
            count: self.count,
            sum_seconds: self.sum_ns as f64 / 1e9,
        }
    }

    /// The value at quantile `q` (0 to 1), milliseconds: the top of its bucket (at most
    /// 1/16 above the true value), and never above the maximum. 0 with nothing recorded.
    pub fn quantile_ms(&self, q: f64) -> f64 {
        if self.count == 0 {
            return 0.0;
        }
        let rank = ((q.clamp(0.0, 1.0) * self.count as f64).ceil() as u64).max(1);
        let mut seen = 0;
        for (i, &n) in self.counts.iter().enumerate() {
            seen += n;
            if seen >= rank {
                return upper(i).min(self.max_ns) as f64 / 1e6;
            }
        }
        self.max_ms()
    }

    /// Forget everything recorded.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_durations_count_the_values_at_most_each_bound() {
        let mut histogram = LatencyHistogram::default();
        for ms in [-1.0, 0.05, 0.9, 3.0, 400.0] {
            histogram.record_ms(ms);
        }
        let read = histogram.durations(&[1e-4, 1e-3, 5e-3]);
        assert_eq!(read.buckets, [(1e-4, 2), (1e-3, 3), (5e-3, 4)]);
        assert_eq!(read.count, 5);
        assert!((read.sum_seconds - 0.403_95).abs() < 1e-9);
    }

    #[test]
    fn test_every_value_lands_in_a_bucket_that_holds_it() {
        for ns in (0..2000u64).chain([1 << 20, (1 << 20) + 12345, u64::MAX / 3]) {
            let i = index(ns);
            assert!(i < BUCKETS);
            assert!(upper(i) >= ns, "{ns} in bucket {i} up to {}", upper(i));
            if i > 0 {
                assert!(upper(i - 1) < ns, "{ns} belongs below bucket {i}");
            }
            assert!(upper(i) - ns <= ns / 16 + 1, "bucket of {ns} too wide");
        }
    }

    #[test]
    fn test_quantiles_and_the_max_of_a_known_spread() {
        let mut h = LatencyHistogram::default();
        for n in 1..=10_000 {
            h.record_ms(n as f64 / 1000.0); // 0.001 ms to 10 ms
        }
        h.record_ms(-0.5);
        assert_eq!(h.count(), 10_001);
        assert_eq!(h.early(), 1);
        assert_eq!(h.max_ms(), 10.0);
        let p50 = h.quantile_ms(0.5);
        assert!((5.0..=5.0 * 17.0 / 16.0).contains(&p50), "{p50}");
        let p9999 = h.quantile_ms(0.9999);
        assert!((9.99..=10.0).contains(&p9999), "{p9999}");
        assert_eq!(h.quantile_ms(1.0), 10.0);
    }
}
