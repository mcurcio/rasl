//! What nesting costs: the same Waveforms, each with a sink, run written flat in one graph
//! and nested one pair to a graph in 1000 graphs nobody has slowed. Every graph owns a clock,
//! and an unchanged one costs a copy of its outer graph's time per tick, so nesting may add
//! at most 1% to a tick.
//!
//! A timed test, not a benchmark, and ignored: timing is too noisy for CI. Run it in a
//! release build:
//!
//! ```text
//! cargo test --release -p rasl-app --test nesting_cost -- --ignored --nocapture
//! ```
//!
//! CI counts instructions instead (`tools/cost_check.py`, under Valgrind's callgrind): the
//! ignored test `counted` runs the same ticks on each plan in [`flat_ticks`] and
//! [`nested_ticks`], and the check holds nested to at most 2% more than flat (owner,
//! 2026-12-18: "Gate at 2% now").

use std::any::Any;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rasl_app::engine::Engine;
use rasl_graph::{
    parse_node_config, register_node, ConfigValue, InputPortSpec, Node, NodeBase, NodeConfigError,
    NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, Wiring,
};
use rasl_runtime::{Runtime, ShowMode, SimClock};
use rasl_signal::MATRIX;

/// How many Waveforms, each with its sink.
const PAIRS: usize = 1000;
/// Ticks run on each plan before timing.
const WARM_UP: u32 = 200;
/// Rounds, each timing both plans in turn.
const ROUNDS: usize = 5;
/// Ticks per plan per round.
const TICKS: u32 = 2000;
/// The most nesting may add to a tick's median time.
const MAX_RATIO: f64 = 1.01;

/// `CostSink`: a sink at 100 Hz that reads its input and does nothing else, so a tick's time
/// is the Waveforms' and the runtime's.
struct CostSink {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
}

impl Node for CostSink {
    fn base(&self) -> &NodeBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut NodeBase {
        &mut self.base
    }
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn pull_rate(&self, _: &Wiring) -> Option<f64> {
        Some(100.0)
    }
    fn pull(&mut self, _: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        std::hint::black_box(io.read("input")?);
        Ok(())
    }
}

fn cost_sink(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    let (base, _) = parse_node_config::<serde_json::Map<String, ConfigValue>>(config)?;
    Ok(Box::new(CostSink {
        base: NodeBase::new(&base),
        inputs: PortSpecs::new([("input", InputPortSpec::new(&MATRIX))]),
        outputs: PortSpecs::new(Vec::<(&'static str, OutputPortSpec)>::new()),
    }))
}

fn cost_sink_schema() -> ConfigValue {
    serde_json::json!({
        "type": "object",
        "properties": {"id": {"type": "string"}},
        "required": ["id"],
    })
}

register_node!(NodeType::new(
    "CostSink",
    NodeKind::Sink,
    cost_sink,
    cost_sink_schema
));

const WAVE: &str = "shape sine; frequency_hz 0.5; output_channels 1;";

/// The pairs written flat in the show's graph, and their sinks' ids.
fn flat() -> (String, Vec<String>) {
    let mut text = String::from("graph {\n");
    for i in 0..PAIRS {
        text += &format!(
            "    node Waveform w{i} {{ {WAVE} }}\n    node CostSink k{i} {{ connect w{i}; }}\n"
        );
    }
    text += "}\n";
    (text, (0..PAIRS).map(|i| format!("k{i}")).collect())
}

/// The same pairs, each in a nested graph of its own, and their sinks' ids.
fn nested() -> (String, Vec<String>) {
    let mut text = format!(
        "graph Pair {{\n    node Waveform w {{ {WAVE} }}\n    node CostSink k {{ connect w; }}\n}}\ngraph {{\n"
    );
    for i in 0..PAIRS {
        text += &format!("    node Pair p{i};\n");
    }
    text += "}\n";
    (text, (0..PAIRS).map(|i| format!("p{i}/k")).collect())
}

/// One plan running inline on a simulated clock, and the next tick to run.
struct Timed {
    runtime: Runtime,
    clock: SimClock,
    sinks: Vec<String>,
    next: u32,
    times: Vec<Duration>,
}

impl Timed {
    async fn new(name: &str, (text, sinks): (String, Vec<String>)) -> Self {
        let dir = std::env::temp_dir().join(format!("rasl-nesting-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cost.conf");
        std::fs::write(&path, text).unwrap();
        let engine = Engine::load(&path);
        std::fs::remove_dir_all(&dir).unwrap();
        let clock = SimClock::new();
        let (mut runtime, _updater) = engine
            .unwrap()
            .into_runtime(Some(Arc::new(clock.clone())), ShowMode::Inline)
            .unwrap();
        runtime.start_nodes().await.unwrap();
        Self {
            runtime,
            clock,
            sinks,
            next: 0,
            times: Vec::new(),
        }
    }

    /// Run `ticks` ticks at 100 Hz, keeping each one's time when `keep`.
    async fn run(&mut self, ticks: u32, keep: bool) {
        let sinks: Vec<&str> = self.sinks.iter().map(String::as_str).collect();
        for _ in 0..ticks {
            let n = self.next;
            self.next += 1;
            let t = f64::from(n) * 0.01;
            self.clock.set(t);
            let context = TickContext::new(u64::from(n), t, 0.01, t);
            let start = Instant::now();
            self.runtime.tick(&context, &sinks).await;
            let took = start.elapsed();
            if keep {
                self.times.push(took);
            }
        }
    }

    fn median(&mut self) -> Duration {
        self.times.sort_unstable();
        self.times[self.times.len() / 2]
    }
}

#[tokio::test]
#[ignore = "timed: run in a release build, locally"]
async fn nesting_in_a_thousand_unchanged_graphs_adds_at_most_one_percent_to_a_tick() {
    let mut flat = Timed::new("flat", flat()).await;
    let mut nested = Timed::new("nested", nested()).await;
    assert_eq!(
        nested.runtime.clock_set().len(),
        PAIRS + 2,
        "the root, the show, a clock per graph"
    );
    flat.run(WARM_UP, false).await;
    nested.run(WARM_UP, false).await;
    for _ in 0..ROUNDS {
        flat.run(TICKS, true).await;
        nested.run(TICKS, true).await;
    }
    flat.runtime.stop_nodes().await;
    nested.runtime.stop_nodes().await;
    let (flat, nested) = (flat.median(), nested.median());
    let ratio = nested.as_secs_f64() / flat.as_secs_f64();
    println!(
        "median tick: flat {flat:?}, nested {nested:?}, ratio {ratio:.4} ({PAIRS} pairs, \
         {ROUNDS} rounds of {TICKS} ticks)"
    );
    assert!(ratio <= MAX_RATIO, "nesting costs {ratio:.4}x a flat tick");
}

/// Ticks per plan that CI counts.
const COUNTED_TICKS: u32 = 50;

/// `ticks` ticks on the flat plan: what CI counts for it.
#[inline(never)]
fn flat_ticks(rt: &tokio::runtime::Runtime, timed: &mut Timed, ticks: u32) {
    // Distinct bodies, so the two are not folded into one function
    std::hint::black_box(1);
    rt.block_on(timed.run(ticks, false));
}

/// `ticks` ticks on the nested plan: what CI counts for it.
#[inline(never)]
fn nested_ticks(rt: &tokio::runtime::Runtime, timed: &mut Timed, ticks: u32) {
    std::hint::black_box(2);
    rt.block_on(timed.run(ticks, false));
}

/// The ticks CI counts: both plans warmed up, then [`COUNTED_TICKS`] on each, in
/// [`flat_ticks`] and [`nested_ticks`] (`tools/cost_check.py` reads their instructions).
#[test]
#[ignore = "counted under callgrind by tools/cost_check.py"]
fn counted() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut flat = rt.block_on(Timed::new("counted-flat", flat()));
    let mut nested = rt.block_on(Timed::new("counted-nested", nested()));
    rt.block_on(flat.run(WARM_UP / 4, false));
    rt.block_on(nested.run(WARM_UP / 4, false));
    flat_ticks(&rt, &mut flat, COUNTED_TICKS);
    nested_ticks(&rt, &mut nested, COUNTED_TICKS);
    rt.block_on(flat.runtime.stop_nodes());
    rt.block_on(nested.runtime.stop_nodes());
}
