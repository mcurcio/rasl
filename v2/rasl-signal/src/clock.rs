//! [`monotonic`]: the one clock frames are stamped on (Python's `time.monotonic()`).

/// Seconds on the process's monotonic clock, counted from its first read. The runtime's
/// tick clock, sources that stamp frames outside a pull and device receivers all read this
/// one, so stamps from any two places compare (Python uses `time.monotonic()` everywhere).
pub fn monotonic() -> f64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f64()
}
