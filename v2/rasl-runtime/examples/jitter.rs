//! Tick jitter on the system clock: a 10-node chain (9 transforms and a 60 Hz sink) run for
//! a while, reporting how late each sink pull started after its due time (p50 to p99.99
//! and the worst) and the CPU the process used. Its Python twin is `examples/jitter.py`;
//! run both on the same machine.
//!
//! ```text
//! cargo run --release -p rasl-runtime --example jitter -- [options]
//!   --seconds N      how long (default 10)
//!   --inline         run the show on the tokio task, as before the show thread
//!   --spin-us N      the spin before each tick: the show thread's (default 100) or,
//!                    with --inline, SystemClock's (default 1500; 0 = tokio's timer alone,
//!                    as Python's asyncio)
//!   --fifo P         the show thread under SCHED_FIFO at priority P (needs CAP_SYS_NICE)
//!   --cpu C          pin the show thread to CPU C
//!   --mlock          lock the process's memory
//!   --load           busy tokio tasks beside the show (allocating, spinning, sleeping),
//!                    to show what the show thread is sequestered from
//! ```

use std::any::Any;
use std::sync::{Arc, Mutex};

use rasl_graph::{
    BaseNodeConfig, Edge, FrameHeader, InputPortSpec, Node, NodeBase, NodeError, OutputPortSpec,
    PortIo, PortSpecs, TickContext, Wiring,
};
use rasl_runtime::{
    Clock, RunPlan, Runtime, RuntimeOptions, ShowMode, ShowThreadOptions, SystemClock,
};
use rasl_signal::{Tags, MATRIX};

const ROWS: usize = 300;

/// Adds 1 to every value of its input (a source writes zeros), 300 rows, into its output's
/// double buffer.
struct Step {
    hz: Option<f64>,
    clock: Arc<dyn Clock>,
    lateness: Arc<Mutex<Vec<f64>>>,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    base: NodeBase,
    /// Built once; each pull sets the timestamp.
    header: FrameHeader,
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
        let input = io
            .read("in")?
            .and_then(|f| f.payload().as_matrix())
            .cloned();
        let mut acquired = io.acquire("out", ROWS)?;
        match input {
            Some(m) => acquired.buf.zip_mut_with(m.data(), |out, v| *out = v + 1.0),
            None => acquired.buf.fill(0.0),
        }
        self.header.timestamp = tick.t;
        io.commit("out", &self.header)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// CPU time every thread of this process has used, in seconds (Linux: `/proc/self/stat`,
/// in clock ticks of 10 ms).
fn cpu_seconds() -> Option<f64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    // Fields after the command name, which is in parentheses and may hold spaces
    let rest = &stat[stat.rfind(')')? + 2..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let utime: f64 = fields.get(11)?.parse().ok()?;
    let stime: f64 = fields.get(12)?.parse().ok()?;
    Some((utime + stime) / 100.0)
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    let i = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[i]
}

struct Args {
    seconds: f64,
    inline: bool,
    spin_us: Option<u64>,
    fifo: Option<u8>,
    cpu: Option<usize>,
    mlock: bool,
    load: bool,
}

fn args() -> Args {
    let mut args = Args {
        seconds: 10.0,
        inline: false,
        spin_us: None,
        fifo: None,
        cpu: None,
        mlock: false,
        load: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = || it.next().and_then(|v| v.parse::<f64>().ok());
        match arg.as_str() {
            "--seconds" => args.seconds = value().expect("--seconds N"),
            "--inline" => args.inline = true,
            "--spin-us" => args.spin_us = value().map(|v| v as u64),
            "--fifo" => args.fifo = value().map(|v| v as u8),
            "--cpu" => args.cpu = value().map(|v| v as usize),
            "--mlock" => args.mlock = true,
            "--load" => args.load = true,
            other => panic!("unknown argument {other}; see the example's docs"),
        }
    }
    args
}

/// Busy tasks on the tokio side: what the show thread must not feel.
fn start_load() {
    for i in 0..4 {
        tokio::spawn(async move {
            let mut junk: Vec<Vec<u8>> = Vec::new();
            loop {
                junk.push(vec![i as u8; 64 * 1024]);
                if junk.len() > 64 {
                    junk.clear();
                }
                let until = std::time::Instant::now() + std::time::Duration::from_micros(800);
                while std::time::Instant::now() < until {
                    std::hint::spin_loop();
                }
                tokio::time::sleep(std::time::Duration::from_micros(200)).await;
            }
        });
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let args = args();
    let (clock, show, spin) = if args.inline {
        let spin = args
            .spin_us
            .map_or(SystemClock::DEFAULT_SPIN, std::time::Duration::from_micros);
        (SystemClock::with_spin(spin), ShowMode::Inline, spin)
    } else {
        let mut options = ShowThreadOptions {
            fifo_priority: args.fifo,
            cpu: args.cpu,
            lock_memory: args.mlock,
            ..ShowThreadOptions::default()
        };
        if let Some(us) = args.spin_us {
            options.spin = std::time::Duration::from_micros(us);
        }
        let spin = options.spin;
        (SystemClock::new(), ShowMode::Thread(options), spin)
    };
    let clock: Arc<dyn Clock> = Arc::new(clock);
    let ticks = (args.seconds * 60.0) as usize + 120;
    let lateness = Arc::new(Mutex::new(Vec::with_capacity(ticks)));
    let ids: Vec<String> = (0..10).map(|i| format!("n{i}")).collect();
    let mut plan = RunPlan::new(ids.iter().map(String::as_str));
    let mut nodes: Vec<(String, Box<dyn Node>)> = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        if i > 0 {
            plan = plan.connect(Edge::new(ids[i - 1].as_str(), "out", id.as_str(), "in"));
        }
        let base = NodeBase::new(&BaseNodeConfig {
            id: id.clone(),
            metadata: Default::default(),
            max_consecutive_errors: None,
        });
        let header = FrameHeader {
            topic: "x".into(),
            timestamp: 0.0,
            payload_type: &MATRIX,
            tags: Tags::default(),
            metadata: Arc::clone(base.metadata_arc()),
        };
        nodes.push((
            id.clone(),
            Box::new(Step {
                header,
                hz: (i == 9).then_some(60.0),
                clock: Arc::clone(&clock),
                lateness: Arc::clone(&lateness),
                inputs: PortSpecs::new([("in", InputPortSpec::new(&MATRIX))]),
                outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX))]),
                base,
            }),
        ));
    }
    let options = RuntimeOptions {
        clock: Some(clock),
        show,
        ..RuntimeOptions::default()
    };
    let mut runtime = Runtime::new(plan, nodes, options).unwrap();
    runtime.stop_after(args.seconds);
    if args.load {
        start_load();
    }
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
        "rust {} (spin {} us{}{}{}{}): {} ticks in {} s at 60 Hz, lateness ms: mean {:.3}, p50 {:.3}, p99 {:.3}, p99.9 {:.3}, p99.99 {:.3}, max {:.3}, cpu {cpu}",
        if args.inline { "inline" } else { "show thread" },
        spin.as_micros(),
        args.fifo.map(|p| format!(", fifo {p}")).unwrap_or_default(),
        args.cpu.map(|c| format!(", cpu {c}")).unwrap_or_default(),
        if args.mlock { ", mlock" } else { "" },
        if args.load { ", under load" } else { "" },
        late.len(),
        args.seconds,
        mean,
        percentile(&late, 0.5),
        percentile(&late, 0.99),
        percentile(&late, 0.999),
        percentile(&late, 0.9999),
        late[late.len() - 1]
    );
}
