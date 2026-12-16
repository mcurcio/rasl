//! Tick jitter on the system clock: a 10-node chain (9 transforms and a 60 Hz sink) run for
//! a while, reporting how late each sink pull started after its due time. Its Python twin
//! is `examples/jitter.py`; run both on the same machine to compare.
//!
//! `cargo run --release -p rasl-runtime --example jitter -- [seconds]`

use std::any::Any;
use std::sync::{Arc, Mutex};

use ndarray::Array2;
use rasl_graph::{
    Edge, InputPortSpec, Node, NodeError, OutputPortSpec, PortIo, PortSpecs, TickContext, Wiring,
};
use rasl_runtime::{Clock, RunPlan, Runtime, RuntimeOptions, SystemClock};
use rasl_signal::{Frame, MatrixPayload, Metadata, MATRIX};

const ROWS: usize = 300;

/// Adds 1 to every value of its input (a source writes zeros), 300 RGB rows.
struct Step {
    id: String,
    hz: Option<f64>,
    clock: Arc<dyn Clock>,
    lateness: Arc<Mutex<Vec<f64>>>,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    metadata: Metadata,
}

#[async_trait::async_trait]
impl Node for Step {
    fn id(&self) -> &str {
        &self.id
    }
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }
    fn metadata(&self) -> &Metadata {
        &self.metadata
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
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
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
                id: id.clone(),
                hz: (i == 9).then_some(60.0),
                clock: Arc::clone(&clock),
                lateness: Arc::clone(&lateness),
                inputs: PortSpecs::new([("in", InputPortSpec::new(&MATRIX))]),
                outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX))]),
                metadata: Metadata::new(),
            }),
        ));
    }
    let options = RuntimeOptions {
        clock: Some(clock),
        ..RuntimeOptions::default()
    };
    let mut runtime = Runtime::new(plan, nodes, options).unwrap();
    runtime.stop_after(seconds);
    runtime.run().await.unwrap();

    let mut late = lateness.lock().unwrap().clone();
    late.sort_by(f64::total_cmp);
    let mean = late.iter().sum::<f64>() / late.len() as f64;
    println!(
        "rust: {} ticks in {seconds} s at 60 Hz, lateness ms: mean {:.3}, p50 {:.3}, p99 {:.3}, max {:.3}",
        late.len(),
        mean,
        percentile(&late, 0.5),
        percentile(&late, 0.99),
        late[late.len() - 1]
    );
}
