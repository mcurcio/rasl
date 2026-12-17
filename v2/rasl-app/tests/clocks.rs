//! Show clocks end to end (time model): a config's `clock` block reaches the runtime, and a
//! Waveform in it runs on the clock's show time while one outside runs on the root clock.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use rasl_app::engine::Engine;
use rasl_graph::TickContext;
use rasl_runtime::{ClockCommand, ShowMode, SimClock};

type Seen = Arc<Mutex<BTreeMap<String, Vec<f32>>>>;

struct Recorder(Seen);

impl rasl_runtime::TickObserver for Recorder {
    fn published(&mut self, node: &str, _: &str, frame: &rasl_signal::Frame) {
        if let Some(m) = frame.payload().as_matrix() {
            let mut seen = self.0.lock().unwrap();
            seen.entry(node.to_string())
                .or_default()
                .push(m.data()[[0, 0]]);
        }
    }
    fn input(&mut self, _: &str, _: &str, _: &rasl_signal::Frame) {}
    fn failed(&mut self, node: &str, error: &rasl_graph::NodeError) {
        panic!("{node} failed: {error}");
    }
}

const CONFIG: &str = "graph {
    clock half {
        rate 0.5;
        node Waveform slow { shape sawtooth; frequency_hz 1; output_channels 1; }
    }
    node Waveform wall { shape sawtooth; frequency_hz 1; output_channels 1; }
    node ConsoleSink a { fps 10; connect slow; }
    node ConsoleSink b { fps 10; connect wall; }
}
";

#[tokio::test]
async fn a_waveform_in_a_half_speed_clock_block_runs_at_half_speed() {
    let dir = std::env::temp_dir().join(format!("rasl-clocks-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("clocks.conf");
    std::fs::write(&path, CONFIG).unwrap();
    let engine = Engine::load(&path).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let clock = SimClock::new();
    let mut runtime = engine
        .into_runtime(Some(Arc::new(clock.clone())), ShowMode::Inline)
        .unwrap();
    let seen: Seen = Arc::default();
    runtime.executor_mut().observer = Some(Box::new(Recorder(seen.clone())));
    runtime.start_nodes().await.unwrap();
    for n in 0..40u32 {
        let t = f64::from(n) * 0.1;
        clock.set(t);
        if n == 20 {
            // Pause the clock: the slow wave holds still
            runtime
                .clock_command("half", ClockCommand::Stop { seconds: 0.0 })
                .unwrap();
        }
        runtime
            .tick(&TickContext::new(u64::from(n), t, 0.1, t), &["a", "b"])
            .await;
    }
    runtime.stop_nodes().await;

    let seen = seen.lock().unwrap();
    let (slow, wall) = (&seen["slow"], &seen["wall"]);
    assert_eq!(slow.len(), 40);
    for n in 0..20 {
        let t = n as f32 * 0.1;
        assert!((wall[n] - (t % 1.0)).abs() < 1e-5, "wall {n}: {}", wall[n]);
        assert!(
            (slow[n] - ((0.5 * t) % 1.0)).abs() < 1e-5,
            "slow {n}: {}",
            slow[n]
        );
    }
    assert!(slow[21..].iter().all(|&v| v == slow[21]), "{slow:?}");
}

const LIVE: &str = "graph {
    node literal fader matrix [[2.0]];
    clock follows {
        rate 0.5;
        connect fader;
        node Waveform slow { shape sawtooth; frequency_hz 1; output_channels 1; }
    }
    node ConsoleSink a { fps 10; connect slow; }
}
";

#[tokio::test]
async fn a_clock_with_a_live_rate_input_follows_it_from_the_next_tick() {
    let dir = std::env::temp_dir().join(format!("rasl-live-clock-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("live.conf");
    std::fs::write(&path, LIVE).unwrap();
    let engine = Engine::load(&path).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let clock = SimClock::new();
    let mut runtime = engine
        .into_runtime(Some(Arc::new(clock.clone())), ShowMode::Inline)
        .unwrap();
    let seen: Seen = Arc::default();
    runtime.executor_mut().observer = Some(Box::new(Recorder(seen.clone())));
    runtime.start_nodes().await.unwrap();
    for n in 0..10u32 {
        let t = f64::from(n) * 0.1;
        clock.set(t);
        runtime
            .tick(&TickContext::new(u64::from(n), t, 0.1, t), &["a"])
            .await;
    }
    runtime.stop_nodes().await;
    let seen = seen.lock().unwrap();
    let slow = &seen["slow"];
    // Tick 0 runs at the config rate; from tick 1 the input's 2.0, by the trapezoid rule
    let mut s = 0.0f64;
    let mut want = vec![0.0f32];
    let mut rel = 0.5;
    for _ in 1..10 {
        s += 0.5 * (rel + 2.0) * 0.1;
        rel = 2.0;
        want.push((s % 1.0) as f32);
    }
    for (n, (got, want)) in slow.iter().zip(&want).enumerate() {
        assert!((got - want).abs() < 1e-5, "tick {n}: {got} vs {want}");
    }
}
