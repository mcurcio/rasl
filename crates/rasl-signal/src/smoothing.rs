//! Exponential smoothing over time: how far a filter moves in a step. A port of
//! `signal/smoothing.py`.
//!
//! A filter with time constant `period` moves toward its target by `1 - exp(-dt / period)`
//! in a step of `dt` seconds, so the result over a span of time does not depend on how
//! often it is stepped. An extra `rate` (per second) adds to `1 / period`.

/// The share of the way to its target a filter moves in a step:
/// `1 - exp(-dt * (1 / period + rate))`, computed as `-expm1(..)` in f64.
///
/// `dt` and `period` are seconds, `rate` per second. A `period` of 0 or less turns
/// smoothing off (share 1); a `dt` of 0 or less gives 0; a NaN or negative `rate` reads as 0.
pub fn share(dt: f64, period: f64, rate: f64) -> f64 {
    if period <= 0.0 {
        return 1.0;
    }
    if dt <= 0.0 {
        return 0.0;
    }
    let extra = if rate > 0.0 { rate } else { 0.0 };
    -(-dt * (1.0 / period + extra)).exp_m1()
}

/// The quintic ease ("smootherstep") at `x`, the fraction of a fade gone by:
/// `6x^5 - 15x^4 + 10x^3`, continuous in value, speed and acceleration at both ends. `x` is
/// clamped to 0..1 first (a NaN reads as 0), and every `x >= 1` gives exactly 1.0, so a
/// fade that has ended lands exactly on its target.
pub fn quintic(x: f64) -> f64 {
    if x >= 1.0 {
        return 1.0;
    }
    if x.is_nan() || x <= 0.0 {
        return 0.0;
    }
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

/// [`share`] with one rate per value, as float32 (Python's array overload): the f64 rate of
/// each value, then the share cast to f32.
pub fn share_each(dt: f64, period: f64, rates: &[f32]) -> Vec<f32> {
    rates
        .iter()
        .map(|&r| share(dt, period, f64::from(r)) as f32)
        .collect()
}

#[cfg(test)]
mod quintic_tests {
    use super::quintic;

    #[test]
    fn ends_exactly_and_is_symmetric() {
        assert_eq!(quintic(0.0), 0.0);
        assert_eq!(quintic(1.0), 1.0);
        assert_eq!(quintic(7.0), 1.0);
        assert_eq!(quintic(-1.0), 0.0);
        assert_eq!(quintic(f64::NAN), 0.0);
        assert!((quintic(0.5) - 0.5).abs() < 1e-15);
        for i in 1..100 {
            let x = f64::from(i) / 100.0;
            assert!((quintic(x) + quintic(1.0 - x) - 1.0).abs() < 1e-12);
            assert!(quintic(x) > quintic(x - 0.01));
        }
    }

    #[test]
    fn starts_and_ends_flat() {
        let h = 1e-6;
        assert!(quintic(h) / h < 1e-9);
        assert!((1.0 - quintic(1.0 - h)) / h < 1e-9);
    }
}
