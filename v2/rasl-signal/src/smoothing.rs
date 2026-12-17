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

/// [`share`] with one rate per value, as float32 (Python's array overload): the f64 rate of
/// each value, then the share cast to f32.
pub fn share_each(dt: f64, period: f64, rates: &[f32]) -> Vec<f32> {
    rates
        .iter()
        .map(|&r| share(dt, period, f64::from(r)) as f32)
        .collect()
}

/// The quintic ease (smootherstep) `6x^5 - 15x^4 + 10x^3`, continuous in value, speed and
/// acceleration at both ends: the curve every transition fade follows. `x` is the share of
/// the fade's time gone; it is clamped to 0..1, and the result is exactly 1.0 at `x >= 1`
/// (and 0.0 for NaN).
pub fn quintic(x: f64) -> f64 {
    if x >= 1.0 {
        return 1.0;
    }
    if x.is_nan() || x <= 0.0 {
        return 0.0;
    }
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}
