//! Recording a candidate trace from the engine, run the way the retired Python tracer ran
//! the goldens (the run rules are in `parity/README.md` and [`crate::rules`]):
//!
//! - **Clock.** Ticks come from [`DueTimes`] from `t0`, on a [`SimClock`] with the show
//!   inline ([`ShowMode::Inline`]): nothing sleeps, no tick is late or dropped. The clock
//!   reads `t0` while the nodes start, so each node's first `dt` is its first tick's `t`.
//!   tokio's own clock is paused and moved to each tick's time too, so a node task that
//!   sleeps (a cron node's minute timer) wakes on the synthetic clock.
//!   A received sACN universe stamps its frames with the synthetic time
//!   ([`set_stamp_clock`]).
//! - **Cron.** Cron nodes read `cron_epoch + t`, plus [`MINUTE_WAKE_MARGIN`]: Rust's cron
//!   node reads its clock on a task that wakes that long after each minute begins, where
//!   Python's reads it in the pull. With the margin added, the task wakes on the tick at
//!   the minute, the tick at which Python's pull sees the new minute.
//! - **Network.** [`rasl_devices::net`] is set offline: every packet is recorded, nothing is
//!   sent, sACN's CID and LIFX's source id are the run rules'. Offline, devices send in
//!   their pull or end of tick instead of on their tasks, so each packet is recorded in its
//!   tick and in pull order.
//! - **Stimulus.** Before each tick, every universe an sACN receiver has a subscriber for
//!   gets the run rules' packets ([`SacnStimulus`]), handed to the receiver as real ones
//!   are, and delivered before the tick starts.
//! - **Rows.** A [`TickObserver`] on the executor records each published frame (`out`),
//!   each filled input (`in`) and each failed pull; the network records each packet. Rows
//!   go through [`TraceWriter`].
//!
//! Error rows carry the Rust error's message: Rust errors have no Python class name, so a
//! golden's `Type: ` prefix has no counterpart (compare with [`strip_error_type`]).
//!
//! The network, cron clock, CID and LIFX source are process-wide, so traces in one process
//! run one at a time ([`trace`] holds a lock while it runs).

use std::collections::BTreeMap;
use std::io::Write;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rasl_app::engine::Engine;
use rasl_devices::net::{self, Offline, PacketTap};
use rasl_devices::sacn::protocol::{self, DataOptions};
use rasl_devices::sacn::set_stamp_clock;
use rasl_devices::sacn::transport::Packet;
use rasl_graph::{NodeError, TickContext};
use rasl_nodes::effects::cron::{set_wall_clock, MINUTE_WAKE_MARGIN};
use rasl_runtime::{Clock, DueTimes, ShowMode, SimClock, TickObserver};
use rasl_signal::frame::MetaValue;
use rasl_signal::{Frame, Payload};
use serde_json::{Map, Value};

use crate::rules::{RunRules, SacnStimulus};
use crate::writer::{Data, Frame as FrameRow, Header, TraceWriter};

/// Why a trace could not be recorded.
#[derive(Debug, thiserror::Error)]
pub enum TracerError {
    /// The config did not load.
    #[error("{0}")]
    Load(#[from] rasl_config::LoadError),
    /// A node declares a bad rate, or a node failed to start.
    #[error("{0}")]
    Runtime(#[from] rasl_runtime::RuntimeError),
    /// Writing the trace failed, or the tracer's tokio runtime did not start.
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// What to trace.
#[derive(Debug, Clone)]
pub struct Run<'a> {
    /// The config file to load.
    pub config: &'a Path,
    /// The config as the header names it: the path as given to Python's tracer, relative
    /// to the repository root (`examples/family_room.conf`, `parity/graphs/ddp.conf`).
    pub label: &'a str,
    /// Ticks to run.
    pub ticks: i64,
    /// Keep every how many ticks' rows (1: all).
    pub record_every: i64,
}

/// A row seen during a tick, kept until the tracer writes it.
enum Event {
    Frame {
        node: String,
        port: String,
        input: bool,
        frame: Frame,
    },
    Packet {
        proto: &'static str,
        dest: SocketAddr,
        bytes: Vec<u8>,
    },
    Error {
        node: String,
        text: String,
    },
}

/// Where the network and the executor report, until the tracer writes the rows.
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<Event>>>);

impl Recorder {
    fn push(&self, event: Event) {
        self.0.lock().expect("recorder lock").push(event);
    }

    fn take(&self) -> Vec<Event> {
        std::mem::take(&mut *self.0.lock().expect("recorder lock"))
    }
}

impl PacketTap for Recorder {
    fn sent(&self, proto: &'static str, dest: SocketAddr, data: &[u8]) {
        self.push(Event::Packet {
            proto,
            dest,
            bytes: data.to_vec(),
        });
    }
}

impl TickObserver for Recorder {
    fn published(&mut self, node: &str, port: &str, frame: &Frame) {
        self.push(Event::Frame {
            node: node.into(),
            port: port.into(),
            input: false,
            frame: frame.clone(),
        });
    }

    fn input(&mut self, node: &str, port: &str, frame: &Frame) {
        self.push(Event::Frame {
            node: node.into(),
            port: port.into(),
            input: true,
            frame: frame.clone(),
        });
    }

    fn failed(&mut self, node: &str, error: &NodeError) {
        self.push(Event::Error {
            node: node.into(),
            text: error.to_string(),
        });
    }
}

/// The descriptor attributes that only restate the array (Python's `_ARRAY_ATTRS`).
const ARRAY_ATTRS: [&str; 6] = ["shape", "channels", "dimensions", "count", "size", "dtype"];

/// A payload's `layout` as Python writes it: its descriptor's attributes, less the ones
/// that restate the array, numbers as numbers.
fn layout(payload: &Payload) -> Value {
    let desc = payload.describe();
    let mut map = Map::new();
    for (k, v) in &desc.attrs {
        if ARRAY_ATTRS.contains(k) {
            continue;
        }
        let value = v
            .parse::<i64>()
            .map_or_else(|_| Value::from(v.as_str()), Value::from);
        map.insert((*k).to_string(), value);
    }
    Value::Object(map)
}

/// Frame metadata as JSON.
fn metadata(frame: &Frame) -> Value {
    let map: Map<String, Value> = frame
        .metadata()
        .iter()
        .map(|(k, v)| {
            let value = match v {
                MetaValue::Bool(b) => Value::from(*b),
                MetaValue::Int(i) => Value::from(*i),
                MetaValue::Float(f) => Value::from(*f),
                MetaValue::Str(s) => Value::from(&**s),
            };
            (k.to_string(), value)
        })
        .collect();
    Value::Object(map)
}

fn write_events<W: Write>(writer: &mut TraceWriter<W>, events: Vec<Event>) -> std::io::Result<()> {
    for event in events {
        match event {
            Event::Frame {
                node,
                port,
                input,
                frame,
            } => {
                let payload = frame.payload();
                let desc = payload.describe();
                let matrix = payload.as_matrix().map(|m| {
                    let data = m.data();
                    let shape = [data.nrows(), data.ncols()];
                    let values: Vec<f32> = data.iter().copied().collect();
                    (shape, values)
                });
                writer.frame(&FrameRow {
                    node: &node,
                    port: &port,
                    input,
                    topic: frame.topic(),
                    metadata: metadata(&frame),
                    type_name: desc.type_name,
                    domain: desc.domain,
                    layout: layout(payload),
                    data: matrix
                        .as_ref()
                        .map(|(shape, values)| (&shape[..], Data::F32(values))),
                })?;
            }
            Event::Packet { proto, dest, bytes } => {
                writer.packet(proto, &format!("{}:{}", dest.ip(), dest.port()), &bytes)?;
            }
            Event::Error { node, text } => writer.error(&node, &text)?,
        }
    }
    Ok(())
}

/// A golden's error text without Python's `Type: ` prefix, to compare with a Rust trace's.
pub fn strip_error_type(text: &str) -> &str {
    match text.split_once(": ") {
        Some((kind, rest))
            if !kind.is_empty() && kind.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') =>
        {
            rest
        }
        _ => text,
    }
}

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Puts the process back on the network, the system clock and random ids when the trace
/// ends.
struct Restore;

impl Drop for Restore {
    fn drop(&mut self) {
        net::set_offline(None);
        set_wall_clock(None);
        set_stamp_clock(None);
    }
}

/// Let the node tasks run what the tick (or the clock's move) made ready: wake the readers
/// the tick's pulls marked ([`rasl_runtime::Runtime::wake_marked`]), then yield until they
/// have run. On a current-thread runtime a yield lets every ready task run once; a task
/// that is woken, reads a mailbox and parks again needs a few.
async fn settle(runtime: &rasl_runtime::Runtime) {
    const ROUNDS: usize = 8;
    runtime.wake_marked();
    for _ in 0..ROUNDS {
        tokio::task::yield_now().await;
    }
}

/// Record `run` as a trace, writing JSON Lines to `out`. Runs on its own current-thread
/// tokio runtime with tokio's clock paused, so call it outside one.
///
/// # Errors
/// If the config does not load, a node fails to start, or writing fails.
///
/// # Panics
/// Inside a tokio runtime.
pub fn trace<W: Write>(run: &Run<'_>, out: W) -> Result<W, TracerError> {
    let _one = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()?;
    rt.block_on(trace_on(run, out, None))
}

/// Run `run` as [`trace`] does (the same clocks, stimulus and offline devices) but record
/// nothing: instead, the allocator calls this thread made in each tick as the show thread
/// runs it ([`rasl_runtime::Runtime::tick_as_show_thread`]: lateness, statistics and due
/// times included; the control side's turn after it is not counted), one per tick. They count only when
/// [`rasl_graph::testing::alloc::CountingAllocator`] is the global allocator (else all 0).
/// Offline device sends, which a running runtime makes on each device's task, are not
/// counted ([`rasl_graph::testing::alloc::uncounted`]).
///
/// # Errors
/// As [`trace`].
///
/// # Panics
/// Inside a tokio runtime.
pub fn tick_allocations(run: &Run<'_>) -> Result<Vec<u64>, TracerError> {
    let _one = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()?;
    let mut calls = Vec::with_capacity(usize::try_from(run.ticks).unwrap_or(0));
    rt.block_on(trace_on(run, std::io::sink(), Some(&mut calls)))?;
    Ok(calls)
}

/// The run itself: a trace written to `out`, or, with `calls`, nothing recorded and each
/// tick's allocator calls pushed there.
async fn trace_on<W: Write>(
    run: &Run<'_>,
    out: W,
    mut calls: Option<&mut Vec<u64>>,
) -> Result<W, TracerError> {
    let rules = RunRules::load();
    let recorder = Recorder::default();
    let offline = Arc::new(Offline::new(
        Arc::new(recorder.clone()),
        rules.sacn_cid,
        rules.lifx_source,
    ));
    net::set_offline(Some(Arc::clone(&offline)));
    let _restore = Restore;

    let t0 = rules.t0;
    let clock = Arc::new(SimClock::new());
    clock.set(t0);
    let epoch = chrono::NaiveDateTime::parse_from_str(&rules.cron_epoch, "%Y-%m-%dT%H:%M:%S")
        .expect("the run rules' cron_epoch parses");
    let margin = chrono::Duration::from_std(MINUTE_WAKE_MARGIN).expect("a small margin");
    // A received universe stamps its frames with the tick's synthetic time, as in Python's
    // tracer, not the process's monotonic clock
    let stamp_clock = Arc::clone(&clock);
    set_stamp_clock(Some(Arc::new(move || stamp_clock.now())));
    let cron_clock = Arc::clone(&clock);
    set_wall_clock(Some(Arc::new(move || {
        let since = cron_clock.now() - t0;
        epoch + chrono::Duration::nanoseconds((since * 1e9).round() as i64) + margin
    })));

    let engine = Engine::load(run.config)?;
    let order = engine.order();
    // Parity never reloads: the updater is dropped
    let (mut runtime, _updater) =
        engine.into_runtime(Some(Arc::clone(&clock) as Arc<dyn Clock>), ShowMode::Inline)?;
    if calls.is_none() {
        runtime.executor_mut().observer = Some(Box::new(recorder.clone()));
    }

    let drivers = runtime.rate_drivers().clone();
    let rates: BTreeMap<String, f64> = drivers.iter().cloned().collect();
    let header = Header {
        config: run.label.to_string(),
        ticks: run.ticks,
        record_every: run.record_every,
        rates,
        order,
    };
    let mut writer = TraceWriter::new(out, &header, &rules)?;
    let mut stimulus = SacnStimulus::new(&rules);

    // Starting the graph: tick -1
    runtime.start_nodes().await?;
    settle(&runtime).await;
    write_events(&mut writer, recorder.take())?;

    let mut due = (!drivers.is_empty()).then(|| DueTimes::new(&drivers, t0, None));
    // tokio's paused clock at t0: each tick moves it to base + (target - t0), not by summed
    // steps, which would drift below the tick in floating point
    let base = tokio::time::Instant::now();
    for n in 0..run.ticks {
        let Some(due) = due.as_mut() else { break };
        let Some((target, sinks)) = due.next() else {
            break;
        };
        // Both clocks move to the tick; a node task due by then runs before it
        clock.set(target);
        let at = base + Duration::from_secs_f64((target - t0).max(0.0));
        let now = tokio::time::Instant::now();
        if at > now {
            tokio::time::advance(at - now).await;
        }
        settle(&runtime).await;
        let keep = {
            let names: Vec<&str> = sinks.iter().map(String::as_str).collect();
            writer.begin_tick(n, target - t0, &names)?
        };
        // What the advance woke (a cron task) is not this tick's row
        let before = recorder.take();
        if keep {
            write_events(&mut writer, before)?;
        }

        // The stimulus arrives between ticks, as packets from the network would
        for receiver in offline.receivers() {
            let universes = receiver.subscribed_universes();
            for p in stimulus.packets(&universes, n) {
                let raw = protocol::encode_data(
                    &p.cid,
                    p.universe,
                    p.sequence,
                    p.priority,
                    &p.source_name,
                    &p.slots,
                    DataOptions {
                        terminated: p.terminated,
                        ..DataOptions::default()
                    },
                )
                .expect("a valid stimulus packet");
                let packet = Packet::decode(&raw).expect("the stimulus decodes");
                receiver.on_packet(packet, target);
            }
            receiver.deliver();
        }

        if let Some(calls) = calls.as_deref_mut() {
            // The show thread's own tick, as it runs there (lateness, statistics, due
            // times), counted alone; then the control side's turn, not counted
            let before = rasl_graph::testing::alloc::calls();
            runtime.tick_as_show_thread(target, &sinks, due);
            calls.push(rasl_graph::testing::alloc::calls() - before);
            runtime.control_turn();
        } else {
            let tick = TickContext::new(n as u64, target - t0, 0.0, target);
            runtime.tick(&tick, &sinks).await;
        }
        settle(&runtime).await;
        for receiver in offline.receivers() {
            receiver.drop_idle();
        }
        let events = recorder.take();
        if keep {
            write_events(&mut writer, events)?;
        }
        if calls.is_none() {
            due.advance(&sinks, target);
        }
    }

    // Stopping the graph: tick == ticks
    writer.begin_shutdown();
    runtime.stop_nodes().await;
    settle(&runtime).await;
    write_events(&mut writer, recorder.take())?;
    Ok(writer.finish()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_python_error_type_is_stripped() {
        assert_eq!(strip_error_type("ValueError: bad: thing"), "bad: thing");
        assert_eq!(strip_error_type("no type here"), "no type here");
        assert_eq!(strip_error_type("a b: c"), "a b: c");
    }
}
