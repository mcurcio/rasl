//! Recording a candidate trace from the Rust runtime, run the way `tools/parity/trace.py`
//! runs Python (the rules are in `v2/parity/README.md`):
//!
//! - **Clock.** Ticks come from [`DueTimes`] with `t0 = 0`, on a [`SimClock`]: nothing
//!   sleeps, no tick is late or dropped. The clock reads `t0` while the nodes start, so each
//!   node's first `dt` is its first tick's `t`. Cron nodes read [`CRON_EPOCH`] plus `t`.
//! - **Network.** [`rasl_devices::net`] is set offline: every packet is recorded, nothing is
//!   sent, sACN's CID and LIFX's source id are the fixed ones.
//! - **Stimulus.** Before each tick every universe an sACN receiver has a subscriber for gets
//!   one E1.31 data packet ([`stimulus_slots`]), handed to the receiver as a real one is.
//! - **Rows.** A [`TickObserver`] on the executor records each published frame and failed
//!   pull; the network records each packet. Rows are written in the order they happened.
//!
//! The network and cron settings are process-wide, so traces in one process must run one at
//! a time ([`trace`] holds a lock while it runs).

use std::io::Write;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use rasl_app::engine::Engine;
use rasl_devices::net::{self, Offline, PacketTap};
use rasl_devices::sacn::protocol::{self, DataOptions};
use rasl_devices::sacn::transport::Packet;
use rasl_graph::{NodeError, TickContext};
use rasl_runtime::{Clock, DueTimes, SimClock, TickObserver};
use rasl_signal::{Frame, Payload};
use serde_json::{json, Map, Value};

use crate::trace::TRACE_FORMAT;

/// What a cron node's clock reads at `t = 0` (naive local time), as in Python's tracer.
pub const CRON_EPOCH: &str = "2026-01-01T00:00:00";
/// The sACN CID every sender and receiver uses while tracing.
pub const FIXED_SACN_CID: [u8; 16] = [
    0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
];
/// The LIFX source id every client uses while tracing.
pub const FIXED_LIFX_SOURCE: u32 = 0x5241_5346;
/// The stimulus packets' CID.
pub const STIMULUS_CID: [u8; 16] = [
    0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xab, 0xac, 0xad, 0xae, 0xaf,
];
/// The stimulus packets' source name.
pub const STIMULUS_SOURCE_NAME: &str = "rasl-parity";
/// The stimulus packets' priority.
pub const STIMULUS_PRIORITY: u8 = 100;
/// DMX slots in each stimulus packet.
pub const STIMULUS_SLOTS: usize = 512;

/// The DMX slots the stimulus sends `universe` before tick `tick`: slot `i` is
/// `(i * 7 + tick * 3 + universe * 11) % 256`.
pub fn stimulus_slots(universe: u16, tick: u64) -> Vec<u8> {
    (0..STIMULUS_SLOTS as u64)
        .map(|i| ((i * 7 + tick * 3 + u64::from(universe) * 11) % 256) as u8)
        .collect()
}

/// Why a trace could not be recorded.
#[derive(Debug, thiserror::Error)]
pub enum TracerError {
    /// The config did not load.
    #[error("{0}")]
    Load(#[from] rasl_config::LoadError),
    /// A node declares a bad rate.
    #[error("{0}")]
    Rate(#[from] rasl_runtime::RateError),
    /// A node failed to start.
    #[error("{0}")]
    Start(#[from] rasl_runtime::RuntimeError),
    /// Writing the trace failed.
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// Rows not yet written, and the tick they belong to.
#[derive(Default)]
struct Recorder {
    rows: Vec<Value>,
    tick: i64,
    t: f64,
}

impl Recorder {
    fn new() -> Self {
        Self {
            tick: -1,
            ..Self::default()
        }
    }
}

#[derive(Clone)]
struct Shared(Arc<Mutex<Recorder>>);

impl PacketTap for Shared {
    fn sent(&self, proto: &'static str, dest: SocketAddr, data: &[u8]) {
        let mut r = self.0.lock().expect("recorder lock");
        let row = json!({
            "kind": "packet", "tick": r.tick, "t": r.t, "proto": proto,
            "dest": format!("{}:{}", dest.ip(), dest.port()),
            "data": base64::engine::general_purpose::STANDARD.encode(data),
        });
        r.rows.push(row);
    }
}

impl TickObserver for Shared {
    fn published(&mut self, node: &str, port: &str, frame: &Frame) {
        let mut r = self.0.lock().expect("recorder lock");
        if r.tick < 0 {
            return;
        }
        let mut row = Map::new();
        row.insert("kind".into(), "frame".into());
        row.insert("tick".into(), r.tick.into());
        row.insert("t".into(), r.t.into());
        row.insert("node".into(), node.into());
        row.insert("port".into(), port.into());
        row.extend(encode_payload(frame.payload()));
        r.rows.push(Value::Object(row));
    }

    fn failed(&mut self, node: &str, error: &NodeError) {
        let mut r = self.0.lock().expect("recorder lock");
        let row = json!({
            "kind": "error", "tick": r.tick, "t": r.t, "node": node,
            "error": error.to_string(),
        });
        r.rows.push(row);
    }
}

/// The descriptor attributes that only restate the array (Python's `_ARRAY_ATTRS`).
const ARRAY_ATTRS: [&str; 6] = ["shape", "channels", "dimensions", "count", "size", "dtype"];

/// The `type, domain, layout, dtype, shape, data` fields of a frame row.
pub fn encode_payload(payload: &Payload) -> Map<String, Value> {
    let desc = payload.describe();
    let mut layout = Map::new();
    for (k, v) in &desc.attrs {
        if ARRAY_ATTRS.contains(k) {
            continue;
        }
        // Python writes numbers as numbers (a counter's value and modulus)
        let value = v
            .parse::<i64>()
            .map_or_else(|_| Value::from(v.as_str()), Value::from);
        layout.insert((*k).to_string(), value);
    }
    let mut row = Map::new();
    row.insert("type".into(), desc.type_name.into());
    row.insert("domain".into(), desc.domain.into());
    row.insert("layout".into(), Value::Object(layout));
    match payload.as_matrix() {
        Some(m) => {
            let data = m.data();
            let bytes: Vec<u8> = data.iter().flat_map(|v| v.to_le_bytes()).collect();
            row.insert("dtype".into(), "float32".into());
            row.insert("shape".into(), json!([data.nrows(), data.ncols()]));
            row.insert(
                "data".into(),
                base64::engine::general_purpose::STANDARD
                    .encode(bytes)
                    .into(),
            );
        }
        None => {
            row.insert("dtype".into(), Value::Null);
            row.insert("shape".into(), Value::Null);
            row.insert("data".into(), Value::Null);
        }
    }
    row
}

static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Puts the process back on the network and the system clock when the trace ends.
struct Restore;

impl Drop for Restore {
    fn drop(&mut self) {
        net::set_offline(None);
        rasl_nodes::effects::cron::set_wall_clock(None);
    }
}

/// Record `ticks` ticks of `config` as a trace, writing JSON Lines to `out`.
///
/// # Errors
/// If the config does not load, a node fails to start, or writing fails.
pub async fn trace(config: &Path, ticks: u64, out: &mut dyn Write) -> Result<(), TracerError> {
    let _one = ONE_AT_A_TIME.lock().await;
    let shared = Shared(Arc::new(Mutex::new(Recorder::new())));
    let offline = Arc::new(Offline::new(
        Arc::new(shared.clone()),
        FIXED_SACN_CID,
        FIXED_LIFX_SOURCE,
    ));
    net::set_offline(Some(Arc::clone(&offline)));
    let _restore = Restore;

    let clock = Arc::new(SimClock::new());
    clock.set(0.0);
    let epoch = chrono::NaiveDateTime::parse_from_str(CRON_EPOCH, "%Y-%m-%dT%H:%M:%S")
        .expect("CRON_EPOCH parses");
    let cron_clock = Arc::clone(&clock);
    rasl_nodes::effects::cron::set_wall_clock(Some(Arc::new(move || {
        epoch + chrono::Duration::nanoseconds((cron_clock.now() * 1e9).round() as i64)
    })));

    let engine = Engine::load(config)?;
    let order = engine.order();
    let mut runtime = engine.into_runtime(Some(Arc::clone(&clock) as Arc<dyn Clock>))?;
    runtime.executor.observer = Some(Box::new(shared.clone()));

    let mut rates: Vec<(String, f64)> = runtime.rate_drivers().clone();
    rates.sort_by(|a, b| a.0.cmp(&b.0));
    let rates_json: Map<String, Value> = rates.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    let name = config
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let header = json!({
        "kind": "header", "format": TRACE_FORMAT, "config": name, "ticks": ticks, "t0": 0.0,
        "rates": rates_json, "order": order, "cron_epoch": CRON_EPOCH,
        "sacn_cid": hex(&FIXED_SACN_CID), "lifx_source": FIXED_LIFX_SOURCE,
        "stimulus": {"sacn": {
            "cid": hex(&STIMULUS_CID), "source_name": STIMULUS_SOURCE_NAME,
            "priority": STIMULUS_PRIORITY, "sequence": "tick % 256",
            "slots": "512 slots; slot i = (i * 7 + tick * 3 + universe * 11) % 256",
            "when": "one packet per received universe, before each tick",
        }},
        "engine": "rust", "libc": libc_version(),
    });
    emit(out, &header)?;

    runtime.start_nodes().await?;
    flush(&shared, out)?;

    let drivers = runtime.rate_drivers().clone();
    let mut due = (!drivers.is_empty()).then(|| DueTimes::new(&drivers, 0.0, None));
    for n in 0..ticks {
        let Some(due) = due.as_mut() else { break };
        let Some((target, sinks)) = due.next() else {
            break;
        };
        clock.set(target);
        {
            let mut r = shared.0.lock().expect("recorder lock");
            r.tick = n as i64;
            r.t = target;
        }
        emit(
            out,
            &json!({"kind": "tick", "tick": n, "t": target, "sinks": sinks}),
        )?;

        // The stimulus arrives between ticks, as packets from the network would
        for receiver in offline.receivers() {
            for universe in receiver.subscribed_universes() {
                let raw = protocol::encode_data(
                    &STIMULUS_CID,
                    universe,
                    (n % 256) as u8,
                    STIMULUS_PRIORITY,
                    STIMULUS_SOURCE_NAME,
                    &stimulus_slots(universe, n),
                    DataOptions::default(),
                )
                .expect("a valid stimulus packet");
                let packet = Packet::decode(&raw).expect("the stimulus decodes");
                receiver.on_packet(packet, target);
            }
        }

        let tick = TickContext {
            tick: n,
            t: target,
            dt: 0.0,
            wall_time: target,
        };
        runtime.tick(&tick, &sinks).await;
        flush(&shared, out)?;
        due.advance(&sinks, target);
    }

    runtime.stop_nodes().await;
    shared.0.lock().expect("recorder lock").tick = ticks as i64;
    flush(&shared, out)?;
    Ok(())
}

fn emit(out: &mut dyn Write, row: &Value) -> std::io::Result<()> {
    serde_json::to_writer(&mut *out, row)?;
    out.write_all(b"\n")
}

fn flush(shared: &Shared, out: &mut dyn Write) -> std::io::Result<()> {
    let rows = std::mem::take(&mut shared.0.lock().expect("recorder lock").rows);
    for row in &rows {
        emit(out, row)?;
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The C library's name and version, as Python's `platform.libc_ver()` joins them.
fn libc_version() -> String {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: gnu_get_libc_version returns a static NUL-terminated string
        #[allow(unsafe_code)]
        unsafe {
            extern "C" {
                fn gnu_get_libc_version() -> *const std::ffi::c_char;
            }
            let v = std::ffi::CStr::from_ptr(gnu_get_libc_version());
            return format!("glibc-{}", v.to_string_lossy());
        }
    }
    #[allow(unreachable_code)]
    String::from("unknown")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stimulus_slots_follow_the_python_formula() {
        let s = stimulus_slots(3, 5);
        assert_eq!(s.len(), 512);
        assert_eq!(s[0], 48);
        assert_eq!(s[100], ((100 * 7 + 5 * 3 + 3 * 11) % 256) as u8);
    }
}
