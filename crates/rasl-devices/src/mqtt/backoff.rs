//! How long to wait before trying again something the broker did not accept: a connection,
//! or a subscription.

use std::time::Duration;

/// The first wait; it doubles after each failure.
pub const RETRY_FIRST: Duration = Duration::from_secs(1);

/// The longest wait.
pub const RETRY_MAX: Duration = Duration::from_secs(60);

/// The wait after `failures` failures in a row (1 or more): 1, 2, 4 ... seconds, capped at
/// [`RETRY_MAX`].
pub fn retry_delay(failures: u32) -> Duration {
    let exponent = failures.max(1).saturating_sub(1).min(31);
    RETRY_FIRST.saturating_mul(1u32 << exponent).min(RETRY_MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_the_retry_delay_doubles_up_to_a_cap() {
        let delays: Vec<u64> = [0, 1, 2, 3, 4, 6, 7, 8, 100, u32::MAX]
            .into_iter()
            .map(|n| retry_delay(n).as_secs())
            .collect();
        assert_eq!(delays, [1, 1, 2, 4, 8, 32, 60, 60, 60, 60]);
    }
}
