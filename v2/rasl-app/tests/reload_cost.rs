//! What a reload costs as graphs multiply: the same edit (one graph's clock rate changed,
//! one graph added) reloaded into a show of 1000 nested graphs and of 2000. Loading the
//! edited config, working the update out (`plan_update`) and applying it are linear in the
//! graphs, so twice the graphs may cost at most 2.5 times as much.
//!
//! A timed test, not a benchmark, and ignored: timing is too noisy for CI. Run it in a
//! release build:
//!
//! ```text
//! cargo test --release -p rasl-app --test reload_cost -- --ignored --nocapture
//! ```

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rasl_app::engine::Engine;
use rasl_config::reload::plan_update;
use rasl_runtime::{RunPlan, Runtime, ShowMode, SimClock};

/// The smaller show's nested graphs; the larger has twice as many.
const GRAPHS: usize = 1000;
/// Reloads timed per show, alternating between the two configs.
const ROUNDS: usize = 7;
/// The most twice the graphs may cost.
const MAX_RATIO: f64 = 2.5;

/// `graphs` nested graphs of two Waveforms each; `edited` slows the first and adds one.
fn config(graphs: usize, edited: bool) -> String {
    let mut text = String::from(
        "graph Pair {\n    node Waveform a { output_channels 1; }\n    \
         node Waveform b { output_channels 1; }\n}\ngraph {\n",
    );
    for i in 0..graphs {
        if i == 0 && edited {
            text += "    node Pair p0 { clock { rate 0.5; } }\n";
        } else {
            text += &format!("    node Pair p{i};\n");
        }
    }
    if edited {
        text += &format!("    node Pair p{graphs};\n");
    }
    text += "}\n";
    text
}

/// A show of `graphs` nested graphs, and the two configs it reloads between.
struct Show {
    runtime: Runtime,
    updater: rasl_runtime::Updater,
    running: RunPlan,
    dir: PathBuf,
    texts: [String; 2],
}

impl Show {
    async fn new(graphs: usize) -> Self {
        let dir =
            std::env::temp_dir().join(format!("rasl-reload-cost-{}-{graphs}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let texts = [config(graphs, false), config(graphs, true)];
        let engine = load(&dir, &texts[0]);
        let running = engine.plan.clone();
        let (mut runtime, updater) = engine
            .into_runtime(Some(Arc::new(SimClock::new())), ShowMode::Inline)
            .unwrap();
        runtime.start_nodes().await.unwrap();
        Self {
            runtime,
            updater,
            running,
            dir,
            texts,
        }
    }

    /// Reload into config `which` (0 or 1), and how long it took.
    async fn reload(&mut self, which: usize) -> Duration {
        let start = Instant::now();
        let mut engine = load(&self.dir, &self.texts[which]);
        let update = plan_update(&self.running, engine.next_plan()).expect("a change");
        self.updater
            .update_now(&mut self.runtime, update)
            .await
            .unwrap();
        let took = start.elapsed();
        self.running = engine.plan;
        took
    }
}

fn load(dir: &Path, text: &str) -> Engine {
    let path = dir.join("cost.conf");
    std::fs::write(&path, text).unwrap();
    Engine::load(&path).unwrap()
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort_unstable();
    times[times.len() / 2]
}

#[tokio::test]
#[ignore = "timed: run in a release build, locally"]
async fn a_reload_of_twice_the_nested_graphs_costs_at_most_two_and_a_half_times_as_much() {
    let mut small = Show::new(GRAPHS).await;
    let mut large = Show::new(2 * GRAPHS).await;
    let (mut small_times, mut large_times) = (Vec::new(), Vec::new());
    for round in 0..ROUNDS {
        // Edited, then back: every round is one reload each way
        let which = (round + 1) % 2;
        small_times.push(small.reload(which).await);
        large_times.push(large.reload(which).await);
    }
    small.runtime.stop_nodes().await;
    large.runtime.stop_nodes().await;
    std::fs::remove_dir_all(&small.dir).unwrap();
    std::fs::remove_dir_all(&large.dir).unwrap();
    let (small, large) = (median(small_times), median(large_times));
    let ratio = large.as_secs_f64() / small.as_secs_f64();
    println!(
        "median reload: {GRAPHS} graphs {small:?}, {} graphs {large:?}, ratio {ratio:.3}",
        2 * GRAPHS
    );
    assert!(ratio <= MAX_RATIO, "twice the graphs cost {ratio:.3}x");
}
