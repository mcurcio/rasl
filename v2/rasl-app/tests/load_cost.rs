//! What a load costs as nesting deepens: a config of 1000 graphs nested in one chain (each
//! graph type holds the next, the last a Waveform) and of 2000. Reading, expanding and
//! building walk the nesting once, each type worked out once and looked up by name, so twice
//! the graphs may cost at most 2.5 times as much.
//!
//! A timed test, not a benchmark, and ignored: timing is too noisy for CI. Run it in a
//! release build:
//!
//! ```text
//! cargo test --release -p rasl-app --test load_cost -- --ignored --nocapture
//! ```

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rasl_app::engine::Engine;

/// The smaller config's nested graphs; the larger has twice as many.
const GRAPHS: usize = 1000;
/// Loads timed per config, alternating between the two.
const ROUNDS: usize = 7;
/// The most twice the graphs may cost.
const MAX_RATIO: f64 = 2.5;

/// `graphs` nested graphs, two to a running graph's node: a `Pair` holding a `Leaf`. Each
/// `Pair` reads the one before it through its input and passes its `channels` setting
/// (which the Waveform requires) down, so every line looks up a nested graph's ports and its
/// type's required settings.
fn config(graphs: usize) -> String {
    let mut text = String::from(
        "graph Leaf { param channels w.output_channels; node Waveform w; output out w; }\n\
         graph Pair {\n    input a;\n    param channels l.channels;\n    node Leaf l;\n    \
         node Smooth s { connect a input; }\n    output out l;\n    output smooth s;\n}\n\
         graph {\n    node Pair p0 { channels 1; }\n",
    );
    for i in 1..graphs / 2 {
        text += &format!("    node Pair p{i} {{ channels 1; connect p{}; }}\n", i - 1);
    }
    text += "}\n";
    text
}

/// A config of `graphs` nested graphs, written to a file of its own.
struct Config {
    dir: PathBuf,
    path: PathBuf,
}

impl Config {
    fn new(graphs: usize) -> Self {
        let dir =
            std::env::temp_dir().join(format!("rasl-load-cost-{}-{graphs}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cost.conf");
        std::fs::write(&path, config(graphs)).unwrap();
        Self { dir, path }
    }

    /// Load it, and how long that took.
    fn load(&self) -> Duration {
        let start = Instant::now();
        let engine = load(&self.path);
        let took = start.elapsed();
        drop(engine);
        took
    }
}

fn load(path: &Path) -> Engine {
    Engine::load(path).unwrap_or_else(|e| panic!("{e}"))
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort_unstable();
    times[times.len() / 2]
}

#[test]
#[ignore = "timed: run in a release build, locally"]
fn a_load_of_twice_the_nested_graphs_costs_at_most_two_and_a_half_times_as_much() {
    let small = Config::new(GRAPHS);
    let large = Config::new(2 * GRAPHS);
    // Warm up, and check the chain is what it says
    assert_eq!(load(&large.path).plan.clocks.len(), 2 * GRAPHS + 1);
    small.load();
    let (mut small_times, mut large_times) = (Vec::new(), Vec::new());
    for _ in 0..ROUNDS {
        small_times.push(small.load());
        large_times.push(large.load());
    }
    std::fs::remove_dir_all(&small.dir).unwrap();
    std::fs::remove_dir_all(&large.dir).unwrap();
    let (small, large) = (median(small_times), median(large_times));
    let ratio = large.as_secs_f64() / small.as_secs_f64();
    println!(
        "median load: {GRAPHS} graphs {small:?}, {} graphs {large:?}, ratio {ratio:.3}",
        2 * GRAPHS
    );
    assert!(ratio <= MAX_RATIO, "twice the graphs cost {ratio:.3}x");
}
