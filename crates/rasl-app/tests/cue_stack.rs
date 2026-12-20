//! The cue stack end to end: a config's repeated `cues` blocks build a CueStack, and a
//! `goto` moves it to another cue's look.

use std::sync::{Arc, Mutex};

use rasl_app::engine::Engine;
use rasl_runtime::{ShowMode, SimClock};

type Seen = Arc<Mutex<Vec<(f32, f32)>>>;

struct Recorder(Seen);

impl rasl_runtime::TickObserver for Recorder {
    fn published(&mut self, node: &str, port: &str, frame: &rasl_signal::Frame) {
        if node == "stack" && port == "out" {
            let m = frame.payload().as_matrix().unwrap();
            self.0
                .lock()
                .unwrap()
                .push((m.data()[[0, 0]], m.data()[[1, 0]]));
        }
    }
    fn input(&mut self, _: &str, _: &str, _: &rasl_signal::Frame) {}
    fn failed(&mut self, node: &str, error: &rasl_graph::NodeError) {
        panic!("{node} failed: {error}");
    }
}

const CONFIG: &str = "graph {
    node literal a matrix [[1.0], [2.0]];
    node literal b matrix [[3.0], [4.0]];
    node literal pick matrix [[1.0]];
    node CueStack stack {
        cues { name dark; }
        cues { name bright; fade 0.5; }
        home dark;
        connect a cue0;
        connect b cue1;
        connect pick goto;
    }
    node ConsoleSink out { fps 10; connect stack; }
}
";

#[tokio::test]
async fn a_config_cue_stack_fades_to_the_cue_goto_names() {
    let dir = std::env::temp_dir().join(format!("rasl-cues-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cues.conf");
    std::fs::write(&path, CONFIG).unwrap();
    let engine = Engine::load(&path);
    std::fs::remove_dir_all(&dir).unwrap();
    let engine = engine.unwrap();

    let clock = SimClock::new();
    let (mut runtime, _updater) = engine
        .into_runtime(Some(Arc::new(clock.clone())), ShowMode::Inline)
        .unwrap();
    let seen: Seen = Arc::default();
    runtime.executor_mut().observer = Some(Box::new(Recorder(seen.clone())));
    runtime.start_nodes().await.unwrap();
    for n in 0..10u32 {
        let t = f64::from(n) * 0.1;
        clock.set(t);
        runtime
            .tick(
                &rasl_graph::TickContext::new(u64::from(n), t, 0.1, t),
                &["out"],
            )
            .await;
    }
    runtime.stop_nodes().await;
    let seen = seen.lock().unwrap();
    // goto fires on its first frame: the fade starts at once from cue 0
    assert_eq!(seen.first(), Some(&(1.0, 2.0)));
    assert!(seen.iter().any(|(v, _)| *v > 1.0 && *v < 3.0), "{seen:?}");
    assert_eq!(seen.last(), Some(&(3.0, 4.0)));
}
