//! Tick jitter on the system clock: a 10-node chain (9 transforms and a 60 Hz sink) run for
//! a while, reporting how late each sink pull started after its due time and the CPU the
//! process used. Its Python twin is `examples/jitter.py`; run both on the same machine.
//!
//! `cargo run --release -p rasl-runtime --example jitter -- [seconds] [spin_us]`
//!
//! `spin_us` is [`SystemClock::with_spin`]'s spin (default [`SystemClock::DEFAULT_SPIN`]);
//! 0 sleeps on tokio's timer alone, which is what the Python runtime does on asyncio's.

use std::any::Any;
use std::sync::{Arc, Mutex};

use ndarray::Array2;
use rasl_graph::{
    BaseNodeConfig, Edge, InputPortSpec, Node, NodeBase, NodeError, OutputPortSpec, PortIo,
    PortSpecs, TickContext, Wiring,
};
use rasl_runtime::{Clock, RunPlan, Runtime, RuntimeOptions, SystemClock};
use rasl_signal::{Frame, MatrixPayload, MATRIX};

const ROWS: usize = 300;

/// Adds 1 to every value of its input (a source writes zeros), 300 RGB rows.
struct Step {
    hz: Option<f64>,
    clock: Arc<dyn Clock>,
    lateness: Arc<Mutex<Vec<f64>>>,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    base: NodeBase,
}

#[async_trait::async_trait]
impl Node for Step {
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }
    fn base(&self) -> &NodeBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut NodeBase {
        &mut self.base
    }
    fn pull_rate(&self, _: &Wiring) -> Option<f64> {
        self.hz
    }
    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        if self.hz.is_some() {
            let late = self.clock.now() - tick.wall_time;
            self.lateness.lock().unwrap().push(late * 1000.0);
        }
        let data = match io.read("in")?.and_then(|f| f.payload().as_matrix()) {
            Some(m) => m.data() + 1.0,
            None => Array2::zeros((ROWS, 3)),
        };
        io.write("out", Frame::new("x", tick.t, MatrixPayload::new(data)))
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// CPU time this process has used, in seconds (Linux: `/proc/self/schedstat`).
fn cpu_seconds() -> Option<f64> {
    let stat = std::fs::read_to_string("/proc/self/schedstat").ok()?;
    let ns: f64 = stat.split_whitespace().next()?.parse().ok()?;
    Some(ns / 1e9)
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    let i = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[i]
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let seconds: f64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(10.0);
    let spin = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .map_or(SystemClock::DEFAULT_SPIN, std::time::Duration::from_micros);
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::with_spin(spin));
    let lateness = Arc::new(Mutex::new(Vec::new()));
    let ids: Vec<String> = (0..10).map(|i| format!("n{i}")).collect();
    let mut plan = RunPlan::new(ids.iter().map(String::as_str));
    let mut nodes: Vec<(String, Box<dyn Node>)> = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        if i > 0 {
            plan = plan.connect(Edge::new(ids[i - 1].as_str(), "out", id.as_str(), "in"));
        }
        nodes.push((
            id.clone(),
            Box::new(Step {
                hz: (i == 9).then_some(60.0),
                clock: Arc::clone(&clock),
                lateness: Arc::clone(&lateness),
                inputs: PortSpecs::new([("in", InputPortSpec::new(&MATRIX))]),
                outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX))]),
                base: NodeBase::new(&BaseNodeConfig {
                    id: id.clone(),
                    metadata: Default::default(),
                    max_consecutive_errors: None,
                }),
            }),
        ));
    }
    let options = RuntimeOptions {
        clock: Some(clock),
        ..RuntimeOptions::default()
    };
    let mut runtime = Runtime::new(plan, nodes, options).unwrap();
    runtime.stop_after(seconds);
    let (cpu0, wall0) = (cpu_seconds(), std::time::Instant::now());
    runtime.run().await.unwrap();
    let cpu = cpu_seconds()
        .zip(cpu0)
        .map(|(b, a)| format!("{:.1}%", 100.0 * (b - a) / wall0.elapsed().as_secs_f64()))
        .unwrap_or_else(|| "n/a".into());

    let mut late = lateness.lock().unwrap().clone();
    late.sort_by(f64::total_cmp);
    let mean = late.iter().sum::<f64>() / late.len() as f64;
    println!(
        "rust (spin {} us): {} ticks in {seconds} s at 60 Hz, lateness ms: mean {:.3}, p50 {:.3}, p99 {:.3}, max {:.3}, cpu {cpu}",
        spin.as_micros(),
        late.len(),
        mean,
        percentile(&late, 0.5),
        percentile(&late, 0.99),
        late[late.len() - 1]
    );
}
