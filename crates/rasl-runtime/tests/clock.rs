//! SystemClock on real time (every other test pauses tokio's clock, which takes the
//! sleep-only path): a sleep never ends early, and with the spin it ends close to its
//! deadline. The bounds are loose so a busy CI runner passes; examples/jitter.rs measures.

use rasl_runtime::{Clock, SystemClock};

async fn lateness_ms(clock: &SystemClock) -> Vec<f64> {
    let mut late = Vec::new();
    for _ in 0..20 {
        let deadline = clock.now() + 0.005;
        clock.sleep_until(deadline).await;
        late.push((clock.now() - deadline) * 1000.0);
    }
    late
}

#[tokio::test]
async fn a_spinning_sleep_ends_at_its_deadline_not_before() {
    let late = lateness_ms(&SystemClock::new()).await;
    assert!(late.iter().all(|&ms| ms >= 0.0), "{late:?}");
    let mut sorted = late.clone();
    sorted.sort_by(f64::total_cmp);
    assert!(sorted[sorted.len() / 2] < 1.0, "median lateness {late:?}");
}

#[tokio::test]
async fn a_sleep_without_spin_ends_at_or_after_its_deadline() {
    let late = lateness_ms(&SystemClock::with_spin(std::time::Duration::ZERO)).await;
    assert!(late.iter().all(|&ms| ms >= 0.0), "{late:?}");
}

#[test]
fn the_clock_reads_the_monotonic_clock_frames_are_stamped_on() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let clock = SystemClock::new();
        let (before, now, after) = (
            rasl_signal::monotonic(),
            clock.now(),
            rasl_signal::monotonic(),
        );
        assert!(
            before - 1e-3 <= now && now <= after + 1e-3,
            "{before} {now} {after}"
        );
    });
}
