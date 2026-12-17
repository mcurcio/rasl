//! Tick jitter on the system clock: a 10-node chain (9 transforms and a 60 Hz sink) run for
//! a while, reporting how late each tick woke after its due time (the runtime's own
//! lateness histogram: p50 to p99.99 and the exact worst) and the CPU the process used. Its
//! Python twin is `examples/jitter.py`; run both on the same machine.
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
//!   --push-hz N      a source pushed N times a second from another thread feeds the chain
//!   --reload-every S restart a node of the chain every S seconds (a make-before-break
//!                    plan update)
//! ```

use std::any::Any;
use std::sync::{Arc, Mutex};

use rasl_graph::{
    BaseNodeConfig, Edge, FrameHeader, InputPortSpec, Node, NodeBase, NodeContext, NodeError,
    OutputPortSpec, PortIo, PortSpecs, Pusher, TickContext, Wiring,
};
use rasl_runtime::{
    Clock, PlanUpdate, RunPlan, Runtime, RuntimeOptions, ShowMode, ShowThreadOptions, SystemClock,
};
use rasl_signal::{Frame, MatrixPayload, Tags, MATRIX};

const ROWS: usize = 300;

/// Adds 1 to every value of its input (a source writes zeros), 300 rows, into its output's
/// double buffer.
struct Step {
    hz: Option<f64>,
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

/// A chain node with id `id`; the last one is the 60 Hz sink.
fn step(id: &str, sink: bool) -> Box<dyn Node> {
    let base = NodeBase::new(&BaseNodeConfig {
        id: id.into(),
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
    Box::new(Step {
        header,
        hz: sink.then_some(60.0),
        inputs: PortSpecs::new([("in", InputPortSpec::new(&MATRIX))]),
        outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX))]),
        base,
    })
}

/// A source with no pull: its frames are pushed from another thread.
struct Pushed {
    pusher: Arc<Mutex<Option<Pusher>>>,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    base: NodeBase,
}

#[async_trait::async_trait]
impl Node for Pushed {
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
    fn has_pull(&self) -> bool {
        false
    }
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        *self.pusher.lock().unwrap() = ctx.pusher("out");
        Ok(())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct Args {
    seconds: f64,
    inline: bool,
    spin_us: Option<u64>,
    fifo: Option<u8>,
    cpu: Option<usize>,
    mlock: bool,
    load: bool,
    push_hz: Option<f64>,
    reload_every: Option<f64>,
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
        push_hz: None,
        reload_every: None,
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
            "--push-hz" => args.push_hz = value(),
            "--reload-every" => args.reload_every = value(),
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
    let ids: Vec<String> = (0..10).map(|i| format!("n{i}")).collect();
    let mut order: Vec<&str> = ids.iter().map(String::as_str).collect();
    let pusher: Arc<Mutex<Option<Pusher>>> = Arc::default();
    if args.push_hz.is_some() {
        order.insert(0, "p");
    }
    let mut plan = RunPlan::new(order);
    let mut nodes: Vec<(String, Box<dyn Node>)> = Vec::new();
    if args.push_hz.is_some() {
        plan = plan.connect(Edge::new("p", "out", "n0", "in"));
        nodes.push((
            "p".into(),
            Box::new(Pushed {
                pusher: Arc::clone(&pusher),
                inputs: PortSpecs::empty(),
                outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX))]),
                base: NodeBase::new(&BaseNodeConfig {
                    id: "p".into(),
                    metadata: Default::default(),
                    max_consecutive_errors: None,
                }),
            }),
        ));
    }
    for (i, id) in ids.iter().enumerate() {
        if i > 0 {
            plan = plan.connect(Edge::new(ids[i - 1].as_str(), "out", id.as_str(), "in"));
        }
        nodes.push((id.clone(), step(id, i == 9)));
    }
    let update_plan = plan.clone();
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
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut pushes = None;
    if let Some(hz) = args.push_hz {
        let (stop, pusher) = (Arc::clone(&stop), Arc::clone(&pusher));
        pushes = Some(std::thread::spawn(move || {
            let period = std::time::Duration::from_secs_f64(1.0 / hz);
            let mut n = 0.0f32;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let held = pusher.lock().unwrap().clone();
                if let Some(pusher) = held {
                    let data = ndarray::Array2::from_elem((ROWS, 1), n);
                    pusher.push(Frame::new("p", f64::from(n), MatrixPayload::new(data)));
                    n += 1.0;
                }
                std::thread::sleep(period);
            }
        }));
    }
    let mut reloads = 0;
    if let Some(every) = args.reload_every {
        let handle = runtime.handle();
        let stop = Arc::clone(&stop);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs_f64(every)).await;
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                let mut update = PlanUpdate::new(update_plan.clone());
                update.restarted = vec!["n4".into()];
                update.nodes = vec![("n4".into(), step("n4", false))];
                match handle.request_update(update) {
                    Ok(applied) => {
                        let _ = applied.await;
                    }
                    Err(e) => eprintln!("reload not sent: {e}"),
                }
            }
        });
        reloads = (args.seconds / every) as usize;
    }
    let (cpu0, wall0) = (cpu_seconds(), std::time::Instant::now());
    runtime.run().await.unwrap();
    let cpu = cpu_seconds()
        .zip(cpu0)
        .map(|(b, a)| format!("{:.1}%", 100.0 * (b - a) / wall0.elapsed().as_secs_f64()))
        .unwrap_or_else(|| "n/a".into());

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    if let Some(pushes) = pushes {
        pushes.join().unwrap();
    }
    let late = &runtime.timing().lateness;
    let counters = runtime.handle().stats().counters;
    println!(
        "rust {} (spin {} us{}{}{}{}{}{}): {} ticks in {} s at 60 Hz, lateness ms: p50 {:.3}, p99 {:.3}, p99.9 {:.3}, p99.99 {:.3}, max {:.3} ({} early), cpu {cpu}, {counters:?}",
        if args.inline { "inline" } else { "show thread" },
        spin.as_micros(),
        args.fifo.map(|p| format!(", fifo {p}")).unwrap_or_default(),
        args.cpu.map(|c| format!(", cpu {c}")).unwrap_or_default(),
        if args.mlock { ", mlock" } else { "" },
        if args.load { ", under load" } else { "" },
        args.push_hz.map(|hz| format!(", pushes {hz} Hz")).unwrap_or_default(),
        args.reload_every.map(|_| format!(", {reloads} reloads")).unwrap_or_default(),
        late.count(),
        args.seconds,
        late.quantile_ms(0.5),
        late.quantile_ms(0.99),
        late.quantile_ms(0.999),
        late.quantile_ms(0.9999),
        late.max_ms(),
        late.early(),
    );
}
