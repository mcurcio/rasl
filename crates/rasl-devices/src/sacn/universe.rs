//! [`SacnUniverseNode`] (`SacnUniverse`): one sACN universe in the graph. A port of
//! `rasl/devices/sacn/universe.py`.
//!
//! Owner, 2026-11-20 (rasl-2lg): a node is one universe. It exposes facts and makes no
//! policy: raw channel values, a packet counter and a stream-terminated flag. What to do
//! when a stream stops is wiring downstream; grouping channels into pixels is `Reshape`;
//! merging or splitting universes is `connect` ranges. It receives when any output is
//! connected, and sends when its `dmx` input is.

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ndarray::Array2;
use rasl_graph::node::config::{node_config_schema, parse_node_config};
use rasl_graph::{
    get_node_type, register_node, BaseNodeConfig, ConfigValue, CountSpec, Edge, InputPortSpec,
    Node, NodeBase, NodeConfigError, NodeContext, NodeError, NodeKind, NodeType, OutputPortSpec,
    PlanView, PlanWarning, PortIo, PortSpecs, Pusher, TickContext, Wiring,
};
use rasl_signal::{
    monotonic, Frame, MatrixPayload, MetaValue, Metadata, Tags, BOOL, COUNTER, MATRIX,
};
use rasl_units::{fmt_g, Frequency};
use serde::Deserialize;

use super::protocol::E131_PORT;
use super::transport::{
    open_output, open_receiver, Held, PushBatch, SacnOutput, SacnReceiver, Subscription,
    UniverseUpdate, UpdateCallback,
};
use crate::common::{check_range, level_byte, value_error};

/// Settings that only matter when the node sends.
const SEND_SETTINGS: [&str; 7] = [
    "target",
    "fps",
    "priority",
    "source_name",
    "ttl",
    "send_port",
    "sync",
];

/// The settings as written; `None` where the config leaves a setting out (so the plan can
/// warn about send settings on a receive-only node). Its schema is the node's, with
/// Python's descriptions; [`SacnUniverseNode`]'s schema adds the defaults.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
struct Written {
    #[schemars(range(min = 0, max = 63999), description = "sACN universe number")]
    universe: i64,
    #[schemars(
        range(min = 1, max = 512),
        description = "DMX channels (slots) on the dmx output and in packets sent"
    )]
    #[serde(default, deserialize_with = "present")]
    channels: Option<i64>,
    #[schemars(
        description = "Local address: the interface multicast groups are joined on, and the one packets are sent from"
    )]
    #[serde(default, deserialize_with = "present")]
    bind: Option<String>,
    #[schemars(range(min = 1, max = 65535), description = "UDP port to receive on")]
    #[serde(default, deserialize_with = "present")]
    port: Option<i64>,
    #[schemars(
        description = "Send to this IP address by unicast; unset sends to the universe's multicast group"
    )]
    target: Option<String>,
    #[schemars(description = "Packets sent per second (1 to 1000)")]
    #[serde(default, deserialize_with = "present")]
    fps: Option<Frequency>,
    #[schemars(
        range(min = 0, max = 200),
        description = "sACN priority of packets sent"
    )]
    #[serde(default, deserialize_with = "present")]
    priority: Option<i64>,
    #[schemars(description = "sACN source name of packets sent (UTF-8, 63 bytes at most)")]
    #[serde(default, deserialize_with = "present")]
    source_name: Option<String>,
    #[schemars(
        range(min = 1, max = 255),
        description = "Time to live of multicast packets sent"
    )]
    #[serde(default, deserialize_with = "present")]
    ttl: Option<i64>,
    #[schemars(
        range(min = 0, max = 65535),
        description = "Local UDP port to send from; 0 picks one"
    )]
    #[serde(default, deserialize_with = "present")]
    send_port: Option<i64>,
    #[schemars(
        range(min = 0, max = 63999),
        description = "Synchronization universe of packets sent; 0 for none"
    )]
    #[serde(default, deserialize_with = "present")]
    sync: Option<i64>,
    #[schemars(
        description = "Jitter buffer on received frames (Rust only): play them out evenly on the sender's timeline, delay seconds behind it"
    )]
    #[serde(default, deserialize_with = "present")]
    jitter: Option<JitterWritten>,
}

/// The `jitter { delay; mode; }` block as written.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct JitterWritten {
    #[schemars(description = "Seconds behind the sender's timeline, above 0 and at most 1")]
    delay: f64,
    #[schemars(description = "hold (the default: never interpolate DMX) or linear")]
    #[serde(default)]
    mode: rasl_graph::JitterMode,
}

/// A setting that may be left out but, as in Python, not written as null.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// `SacnUniverse`'s own settings (Python's `SacnUniverseNode.Config` less the base
/// settings), checked.
#[derive(Debug, Clone, PartialEq)]
pub struct SacnUniverseConfig {
    /// The universe, 0..63999.
    pub universe: u16,
    /// DMX channels (slots) on the `dmx` output and in packets sent, 1..512.
    pub channels: usize,
    /// The local address: the interface groups are joined on and packets sent from.
    pub bind: String,
    /// The UDP port received on.
    pub port: u16,
    /// Send to this address by unicast; `None` sends to the universe's multicast group.
    pub target: Option<String>,
    /// Packets sent a second, 1..1000 Hz.
    pub fps: Frequency,
    /// Priority of packets sent, 0..200.
    pub priority: u8,
    /// Source name of packets sent, 63 bytes of UTF-8 at most.
    pub source_name: String,
    /// Time to live of multicast packets sent, 1..255.
    pub ttl: u32,
    /// The local port sent from; 0 picks one.
    pub send_port: u16,
    /// The synchronization universe of packets sent; 0 for none.
    pub sync: u16,
    /// Send-only settings the config sets, sorted (Python's `model_fields_set` ∩ send settings).
    pub send_settings: Vec<String>,
    /// The jitter buffer on received frames, if any (Rust only).
    pub jitter: Option<rasl_graph::JitterSpec>,
}

impl SacnUniverseConfig {
    /// The base settings and these from a config, checked as Python's model checks them.
    ///
    /// # Errors
    /// [`NodeConfigError`] with pydantic's words for an unknown setting, a setting out of
    /// range, a source name over 63 bytes, or an `fps` outside 1..1000 Hz.
    pub fn parse(value: &ConfigValue) -> Result<(BaseNodeConfig, Self), NodeConfigError> {
        let (base, w): (BaseNodeConfig, Written) = parse_node_config(value)?;
        check_range("universe", w.universe, 0, 63999)?;
        let channels = w.channels.unwrap_or(512);
        check_range("channels", channels, 1, 512)?;
        let port = w.port.unwrap_or(i64::from(E131_PORT));
        check_range("port", port, 1, 65535)?;
        let priority = w.priority.unwrap_or(100);
        check_range("priority", priority, 0, 200)?;
        let ttl = w.ttl.unwrap_or(8);
        check_range("ttl", ttl, 1, 255)?;
        let send_port = w.send_port.unwrap_or(0);
        check_range("send_port", send_port, 0, 65535)?;
        let sync = w.sync.unwrap_or(0);
        check_range("sync", sync, 0, 63999)?;
        let source_name = w.source_name.clone().unwrap_or_else(|| "RASL".into());
        if source_name.len() > 63 {
            return Err(value_error(
                "source_name",
                "source_name must be 63 bytes or fewer in UTF-8",
            ));
        }
        let fps = w
            .fps
            .unwrap_or_else(|| Frequency::from_hz(40.0).expect("40 Hz"));
        if !(1.0..=1000.0).contains(&fps.hz()) {
            return Err(value_error(
                "fps",
                format!("fps must be between 1hz and 1000hz (got {fps})"),
            ));
        }
        let jitter = match &w.jitter {
            Some(j) if !(j.delay > 0.0 && j.delay <= 1.0) => {
                return Err(value_error(
                    "jitter",
                    format!(
                        "jitter delay must be above 0 and at most 1 second (got {})",
                        j.delay
                    ),
                ));
            }
            Some(j) => Some(rasl_graph::JitterSpec {
                delay: j.delay,
                mode: j.mode,
            }),
            None => None,
        };
        let set = [
            ("target", w.target.is_some()),
            ("fps", w.fps.is_some()),
            ("priority", w.priority.is_some()),
            ("source_name", w.source_name.is_some()),
            ("ttl", w.ttl.is_some()),
            ("send_port", w.send_port.is_some()),
            ("sync", w.sync.is_some()),
        ];
        let mut send_settings: Vec<String> = set
            .iter()
            .filter(|(_, s)| *s)
            .map(|(n, _)| (*n).to_string())
            .collect();
        send_settings.sort();
        debug_assert!(send_settings
            .iter()
            .all(|s| SEND_SETTINGS.contains(&s.as_str())));
        let config = Self {
            universe: w.universe as u16,
            channels: channels as usize,
            bind: w.bind.unwrap_or_else(|| "0.0.0.0".into()),
            port: port as u16,
            target: w.target,
            fps,
            priority: priority as u8,
            source_name,
            ttl: ttl as u32,
            send_port: send_port as u16,
            sync: sync as u16,
            send_settings,
            jitter,
        };
        Ok((base, config))
    }
}

/// The clock a received universe stamps its frames on.
pub type StampClock = Arc<dyn Fn() -> f64 + Send + Sync>;

static STAMP_CLOCK: std::sync::RwLock<Option<StampClock>> = std::sync::RwLock::new(None);

/// Make every universe that starts receiving from now on stamp its frames with `clock`
/// instead of [`monotonic`] (`None` goes back to it). Process-wide: the parity tracer sets
/// it to its synthetic clock, as Python's tracer patches `universe.time.monotonic`, since
/// Smooth, Energy and Threshold tell a new frame from a held one by its stamp, and
/// Allocate and SlotSum keep the newer of two inputs' stamps.
pub fn set_stamp_clock(clock: Option<StampClock>) {
    *STAMP_CLOCK.write().expect("stamp clock lock") = clock;
}

/// What the receive callback writes with, shared with it.
struct Receiving {
    active: AtomicBool,
    clock: Option<StampClock>,
    terminated: Mutex<Option<bool>>,
    topic: Arc<str>,
    channels: usize,
    metadata: Metadata,
    dmx: Option<Pusher>,
    count: Option<Pusher>,
    terminated_out: Option<Pusher>,
}

impl Receiving {
    /// Add what the receiver accepted to `batch`, for the outputs (pushed with the rest
    /// of the packet's release: published together at the next tick start). Runs on the
    /// receiver's task.
    fn on_update(&self, update: &UniverseUpdate, batch: &mut PushBatch) {
        if !self.active.load(Ordering::Acquire) {
            return;
        }
        let now = self.clock.as_ref().map_or_else(monotonic, |clock| clock());
        let mut metadata = Metadata::new();
        let cid: String = update
            .source
            .cid
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        metadata.insert("sourceCid".into(), MetaValue::Str(cid.into()));
        metadata.insert(
            "sourceName".into(),
            MetaValue::Str(update.source.name.as_str().into()),
        );
        metadata.insert(
            "priority".into(),
            MetaValue::Int(i64::from(update.source.priority)),
        );
        metadata.insert(
            "sequence".into(),
            MetaValue::Int(i64::from(update.sequence)),
        );
        metadata.extend(
            self.metadata
                .iter()
                .map(|(k, v)| (Arc::clone(k), v.clone())),
        );
        let metadata = Arc::new(metadata);
        let topic = &self.topic;
        let mut emit = |pusher: &Option<Pusher>, payload: rasl_signal::Payload| {
            if let Some(p) = pusher {
                batch.push((
                    p.clone(),
                    Frame::with_all(Arc::clone(topic), now, payload, Arc::clone(&metadata)),
                ));
            }
        };
        let flag = |v: f32| {
            MatrixPayload::of_type(&BOOL, Array2::from_elem((1, 1), v), Tags::default())
                .expect("a bool is a matrix")
                .into()
        };
        let mut terminated = self.terminated.lock().expect("lock");
        if update.terminated {
            *terminated = Some(true);
            emit(&self.terminated_out, flag(1.0));
            return;
        }
        let slots = update.slots.as_deref().unwrap_or_default();
        let mut values = Array2::<f32>::zeros((self.channels, 1));
        for (v, &s) in values.iter_mut().zip(slots.iter().take(self.channels)) {
            *v = f32::from(s) / 255.0f32;
        }
        emit(&self.count, update.counter.into());
        emit(&self.dmx, MatrixPayload::new(values).into());
        if *terminated != Some(false) {
            *terminated = Some(false);
            emit(&self.terminated_out, flag(0.0));
        }
    }
}

/// One sACN universe. With its `dmx` input connected it sends the universe; with any
/// output connected it receives it. Both may be wired at once.
///
/// Sending: `fps` times a second it sends the input's latest frame as one data packet:
/// values row by row, clipped to 0..1, times 255 (truncated), cut or padded to `channels`
/// slots. Nothing is sent before the first frame. It goes to the universe's multicast
/// group, or to `target`. With `sync` set, receivers hold the packet until the
/// synchronization packet the sender sends after every tick it sent data in. When no node
/// sends the universe any more, three stream-terminated packets are sent (not on a live
/// reload that keeps it).
///
/// Receiving: `dmx` (default output) is `channels` rows of 1 column, each slot / 255; a
/// packet with fewer slots leaves the rest 0. `count` is written at the node's start, then
/// advances once per data packet accepted from the winning source; its frames name their
/// source, the receiver's count of the universe, which a reload that keeps the receiver
/// keeps. `terminated` is true once the winning source ends its stream (and no other is
/// live), false again when data arrives. The receiver on
/// (`bind`, `port`) is shared with every other universe received there.
pub struct SacnUniverseNode {
    base: NodeBase,
    config: SacnUniverseConfig,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    receiver: Option<(Held<SacnReceiver>, Subscription, Arc<Receiving>)>,
    output: Option<Held<SacnOutput>>,
    slots: Vec<u8>,
    source_name: Arc<str>,
}

impl SacnUniverseNode {
    /// A node from its base and own settings (as [`SacnUniverseConfig::parse`] gives them).
    pub fn new((base, config): (BaseNodeConfig, SacnUniverseConfig)) -> Self {
        let mut dmx_in = InputPortSpec::new(&MATRIX)
            .describe("Values to send: a plain matrix raw, a colour of any model as sRGB");
        dmx_in.device_model = Some(&rasl_color::RGB);
        let outputs = PortSpecs::new([
            (
                "dmx",
                OutputPortSpec::new(&MATRIX)
                    .count(CountSpec::Fixed(config.channels))
                    .components(1)
                    .pushed(),
            ),
            ("count", OutputPortSpec::new(&COUNTER).pushed()),
            (
                "terminated",
                OutputPortSpec::new(&BOOL)
                    .count(CountSpec::Fixed(1))
                    .pushed(),
            ),
        ])
        .with_default("dmx");
        Self {
            base: NodeBase::new(&base),
            inputs: PortSpecs::new([("dmx", dmx_in)]),
            outputs,
            slots: vec![0; config.channels],
            source_name: config.source_name.as_str().into(),
            config,
            receiver: None,
            output: None,
        }
    }

    /// Its settings.
    pub fn config(&self) -> &SacnUniverseConfig {
        &self.config
    }

    /// The shared output it sends through, while started and sending.
    pub fn output(&self) -> Option<&Arc<SacnOutput>> {
        self.output.as_ref().map(Held::get)
    }

    /// The shared receiver, while started and receiving.
    pub fn receiver(&self) -> Option<&Arc<SacnReceiver>> {
        self.receiver.as_ref().map(|(r, _, _)| r.get())
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(SacnUniverseConfig::parse(value)?)))
    }

    /// The derived schema with Python's defaults, which the written settings (all optional,
    /// to see which a config sets) cannot carry.
    fn schema() -> serde_json::Value {
        let mut schema = node_config_schema::<Written>();
        let defaults = [
            ("channels", serde_json::json!(512)),
            ("bind", serde_json::json!("0.0.0.0")),
            ("port", serde_json::json!(E131_PORT)),
            ("target", serde_json::Value::Null),
            ("fps", serde_json::json!("40hz")),
            ("priority", serde_json::json!(100)),
            ("source_name", serde_json::json!("RASL")),
            ("ttl", serde_json::json!(8)),
            ("send_port", serde_json::json!(0)),
            ("sync", serde_json::json!(0)),
        ];
        if let Some(properties) = schema["properties"].as_object_mut() {
            for (name, default) in defaults {
                if let Some(serde_json::Value::Object(p)) = properties.get_mut(name) {
                    // Only target may be null, as in Python
                    if name != "target" {
                        if let Some(serde_json::Value::Array(types)) = p.get("type") {
                            let types: Vec<_> =
                                types.iter().filter(|t| *t != "null").cloned().collect();
                            if let [one] = types.as_slice() {
                                p.insert("type".into(), one.clone());
                            }
                        }
                        if let Some(serde_json::Value::Array(any)) = p.remove("anyOf") {
                            let mut any: Vec<_> =
                                any.into_iter().filter(|t| t["type"] != "null").collect();
                            if let [serde_json::Value::Object(one)] = any.as_mut_slice() {
                                for (k, v) in std::mem::take(one) {
                                    p.entry(k).or_insert(v);
                                }
                            } else {
                                p.insert("anyOf".into(), any.into());
                            }
                        }
                    }
                    p.insert("default".into(), default);
                }
            }
        }
        schema
    }

    /// Stop receiving and give back the shared receiver and output with their holds.
    async fn release(&mut self) {
        if let Some((receiver, subscription, receiving)) = self.receiver.take() {
            receiving.active.store(false, Ordering::Release);
            receiver.get().unsubscribe(subscription);
            receiver.release().await;
        }
        if let Some(output) = self.output.take() {
            output.release().await;
        }
    }

    async fn open(
        &mut self,
        ctx: &NodeContext,
        sends: bool,
        receives: bool,
    ) -> Result<(), NodeError> {
        let error = |e: rasl_graph::ResourceError| NodeError::new(e.0);
        let c = &self.config;
        if sends {
            let output = open_output(ctx, &c.bind, c.send_port, c.universe, c.target.as_deref())
                .await
                .map_err(error)?;
            output.get().report(ctx);
            self.output = Some(output);
        }
        if receives {
            let receiver = open_receiver(ctx, &c.bind, c.port).await.map_err(error)?;
            let receiving = Arc::new(Receiving {
                active: AtomicBool::new(true),
                clock: STAMP_CLOCK.read().expect("stamp clock lock").clone(),
                terminated: Mutex::new(None),
                topic: format!("sacn.universe.{}", c.universe).into(),
                channels: c.channels,
                metadata: self.base.metadata().clone(),
                dmx: ctx.pusher("dmx"),
                count: ctx.pusher("count"),
                terminated_out: ctx.pusher("terminated"),
            });
            let callback_state = Arc::clone(&receiving);
            let callback: UpdateCallback =
                Arc::new(move |u, batch| callback_state.on_update(u, batch));
            let subscription = receiver.get().subscribe(c.universe, callback);
            // The count is readable from the start: after a restart the new node's output
            // shows the count the old one did, so a reader keeps its source and misses no
            // packet. Read after subscribing, so every later update is at least this count.
            if let (Some(pusher), Some(count)) =
                (&receiving.count, receiver.get().count(c.universe))
            {
                let now = receiving
                    .clock
                    .as_ref()
                    .map_or_else(monotonic, |clock| clock());
                pusher.push(Frame::with_all(
                    Arc::clone(&receiving.topic),
                    now,
                    count,
                    Arc::new(receiving.metadata.clone()),
                ));
            }
            self.receiver = Some((receiver, subscription, receiving));
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl Node for SacnUniverseNode {
    /// The `jitter` setting: one buffer over the received outputs.
    fn push_jitter(&self) -> Option<rasl_graph::JitterSpec> {
        self.config.jitter
    }

    /// External: Sends to and receives from the network.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::External
    }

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
    fn pull_rate(&self, wiring: &Wiring) -> Option<f64> {
        wiring.has_input("dmx").then(|| self.config.fps.hz())
    }
    fn restart_on_wiring_change(&self) -> bool {
        true
    }

    /// Universe 0 has no multicast group, so sending it needs a `target`.
    fn validate_connections(&self, incoming: &[Edge]) -> Result<(), String> {
        let sends = incoming.iter().any(|e| &*e.target_port == "dmx");
        if sends && self.config.universe == 0 && self.config.target.is_none() {
            return Err(format!(
                "Node '{}': universe 0 has no multicast group; set target to send it",
                self.base.id()
            ));
        }
        Ok(())
    }

    /// Open what the wiring asks for: the shared output when `dmx` is an input, the
    /// shared receiver when an output is connected. A start that fails partway gives back
    /// what it acquired.
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        let sends = ctx.wiring.has_input("dmx");
        let receives = !ctx.wiring.outputs.is_empty();
        if !(sends || receives) {
            tracing::info!(parent: &ctx.span, event = "sacn_universe_unwired", universe = self.config.universe);
            return Ok(());
        }
        if let Err(e) = self.open(ctx, sends, receives).await {
            self.release().await;
            return Err(e);
        }
        Ok(())
    }

    /// Stage the `dmx` input's latest frame as one data packet, when sending; the shared
    /// sender's task sends it after the tick. A full buffer only drops the packet; any
    /// other send failure fails the next pull (Python's failed the pull that sent).
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(output) = self.output.as_ref().map(Held::get) else {
            return Ok(());
        };
        let Some(frame) = io.read("dmx")? else {
            return Ok(());
        };
        let Some(matrix) = frame.payload().as_matrix() else {
            return Ok(());
        };
        self.slots.fill(0);
        for (slot, &v) in self.slots.iter_mut().zip(matrix.data().iter()) {
            *slot = level_byte(v);
        }
        let c = &self.config;
        output
            .send(&self.slots, c.priority, &self.source_name, c.ttl, c.sync)
            .map_err(|e| NodeError::new(e.to_string()))
    }

    /// Stop receiving and give up the shared receiver and output.
    async fn stop(&mut self, _ctx: &NodeContext) -> Result<(), NodeError> {
        self.release().await;
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

// ---- plan warnings ---------------------------------------------------------------------

/// Where a sender's packets go: a universe, and a unicast target or its multicast group.
type Destination = (u16, Option<String>);

/// A rational number, for Python's `Fraction(rate).limit_denominator(10_000)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ratio {
    n: i128,
    d: i128,
}

fn gcd(a: i128, b: i128) -> i128 {
    if b == 0 {
        a.abs()
    } else {
        gcd(b, a % b)
    }
}

impl Ratio {
    fn new(n: i128, d: i128) -> Self {
        let g = gcd(n, d).max(1);
        let s = if d < 0 { -1 } else { 1 };
        Self {
            n: s * n / g,
            d: s * d / g,
        }
    }

    /// A float's exact value (Python's `Fraction(float)`).
    fn from_f64(v: f64) -> Self {
        let (mantissa, exponent) = {
            let bits = v.to_bits();
            let exp = ((bits >> 52) & 0x7ff) as i32;
            let frac = (bits & ((1u64 << 52) - 1)) as i128;
            let sign = if bits >> 63 == 1 { -1 } else { 1 };
            if exp == 0 {
                (sign * frac, -1074)
            } else {
                (sign * (frac | (1i128 << 52)), exp - 1075)
            }
        };
        if exponent >= 0 {
            Self::new(mantissa << exponent.min(60), 1)
        } else {
            // Rates are at most 1000 Hz, so the exponent is at least -1074 only for zero
            let shift = (-exponent).min(120);
            Self::new(mantissa, 1i128 << shift)
        }
    }

    /// CPython's `Fraction.limit_denominator`.
    fn limit_denominator(self, max_d: i128) -> Self {
        if self.d <= max_d {
            return self;
        }
        let (mut p0, mut q0, mut p1, mut q1) = (0i128, 1i128, 1i128, 0i128);
        let (mut n, mut d) = (self.n, self.d);
        loop {
            let a = n.div_euclid(d);
            let q2 = q0 + a * q1;
            if q2 > max_d {
                break;
            }
            (p0, q0, p1, q1) = (p1, q1, p0 + a * p1, q2);
            (n, d) = (d, n - a * d);
        }
        let k = (max_d - q0) / q1;
        // Python 3.11+: choose bound2 when 2*d*(q0 + k*q1) <= self.d
        if 2 * d * (q0 + k * q1) <= self.d {
            Self::new(p1, q1)
        } else {
            Self::new(p0 + k * p1, q0 + k * q1)
        }
    }

    fn as_f64(self) -> f64 {
        self.n as f64 / self.d as f64
    }
}

/// Warnings about how a plan's `SacnUniverse` nodes are wired and set (Python's
/// `SacnUniverseNode.plan_warnings`):
///
/// - two nodes sending one universe to one place: their packets interleave (owner,
///   2026-11-20: a warning, not an error);
/// - a synchronization universe whose senders' rates are neither equal nor whole multiples
///   of each other (owner, 2026-11-21);
/// - send settings on a node that only receives, receiving a universe this rasl sends,
///   and a sender fed more values than it has channels (owner, 2026-11-21).
pub fn plan_warnings(plan: &dyn PlanView, node_ids: &[&str]) -> Vec<PlanWarning> {
    let edges = plan.edges();
    let configs: BTreeMap<&str, SacnUniverseConfig> = node_ids
        .iter()
        .filter_map(|id| {
            Some((
                *id,
                SacnUniverseConfig::parse(plan.node_config(id)?).ok()?.1,
            ))
        })
        .collect();
    let sends = |id: &str| {
        edges
            .iter()
            .any(|e| &*e.target == id && &*e.target_port == "dmx")
    };
    let senders: Vec<&str> = node_ids
        .iter()
        .copied()
        .filter(|id| configs.contains_key(id) && sends(id))
        .collect();
    let mut warnings = Vec::new();
    let warn = |node_id: &str, code: &str, message: String| PlanWarning {
        node_id: node_id.to_string(),
        code: code.to_string(),
        message,
    };

    // Keyed on where packets go: one CID per runtime, so two local sockets interleave too
    let mut by_target: Vec<(Destination, Vec<&str>)> = Vec::new();
    for id in &senders {
        let c = &configs[id];
        let key = (c.universe, c.target.clone());
        match by_target.iter_mut().find(|(k, _)| *k == key) {
            Some((_, ids)) => ids.push(id),
            None => by_target.push((key, vec![id])),
        }
    }
    for ((universe, destination), ids) in &by_target {
        for id in &ids[1..] {
            let place = destination
                .clone()
                .unwrap_or_else(|| "its multicast group".into());
            warnings.push(warn(
                id,
                "rasl/sacn-duplicate",
                format!("'{id}' and '{}' both send universe {universe} to {place}; their packets will interleave", ids[0]),
            ));
        }
    }

    let mut by_sync: Vec<(u16, Vec<&str>)> = Vec::new();
    for id in &senders {
        let sync = configs[id].sync;
        if sync != 0 {
            match by_sync.iter_mut().find(|(k, _)| *k == sync) {
                Some((_, ids)) => ids.push(id),
                None => by_sync.push((sync, vec![id])),
            }
        }
    }
    for (sync, ids) in &by_sync {
        let rates: Vec<(&str, Ratio)> = ids
            .iter()
            .map(|id| {
                (
                    *id,
                    Ratio::from_f64(configs[id].fps.hz()).limit_denominator(10_000),
                )
            })
            .collect();
        let fastest = rates
            .iter()
            .map(|(_, r)| *r)
            .max_by(|a, b| (a.n * b.d).cmp(&(b.n * a.d)))
            .expect("one sender");
        // fastest / r is whole when r.n * fastest.d divides fastest.n * r.d
        let uneven: Vec<&str> = rates
            .iter()
            .filter(|(_, r)| (fastest.n * r.d) % (fastest.d * r.n) != 0)
            .map(|(id, _)| *id)
            .collect();
        if let Some(first) = uneven.first() {
            let listed: Vec<String> = rates
                .iter()
                .map(|(id, r)| format!("'{id}' at {} Hz", fmt_g(r.as_f64())))
                .collect();
            warnings.push(warn(
                first,
                "rasl/sacn-sync-rate",
                format!(
                    "sync universe {sync} has senders at rates that rarely share a tick ({}); use equal rates or whole multiples so they change together",
                    listed.join(", ")
                ),
            ));
        }
    }

    let mut sent: BTreeMap<u16, &str> = BTreeMap::new();
    for id in &senders {
        sent.entry(configs[id].universe).or_insert(id);
    }
    for id in node_ids {
        let Some(c) = configs.get(id) else { continue };
        let is_sender = senders.contains(id);
        if !is_sender && !c.send_settings.is_empty() {
            warnings.push(warn(
                id,
                "rasl/sacn-send-settings",
                format!(
                    "'{id}' sets {}, which only apply when it sends, but nothing is connected to its dmx input",
                    c.send_settings.join(", ")
                ),
            ));
        }
        let has_outputs = edges.iter().any(|e| &*e.source == *id);
        if let (true, Some(sender)) = (has_outputs, sent.get(&c.universe)) {
            warnings.push(warn(
                id,
                "rasl/sacn-own-universe",
                format!(
                    "'{id}' receives universe {}, which '{sender}' sends from this rasl; rasl drops its own packets, so it receives only other sources",
                    c.universe
                ),
            ));
        }
        if is_sender {
            if let Some(supplied) = supplied_to_dmx(plan, id).filter(|&s| s > c.channels) {
                warnings.push(warn(
                    id,
                    "rasl/sacn-truncated",
                    format!(
                        "'{id}' is fed {supplied} values but sends {} channels; the rest are dropped (raise channels, up to 512, or split across universes)",
                        c.channels
                    ),
                ));
            }
        }
    }
    warnings
}

/// Values one whole edge into `dmx` supplies, when known before the graph runs: the
/// source port's fixed count times its known width. The source node is rebuilt from its
/// settings to read its port, as the plan view carries settings, not nodes.
fn supplied_to_dmx(plan: &dyn PlanView, node_id: &str) -> Option<usize> {
    let edges: Vec<&Edge> = plan
        .edges()
        .iter()
        .filter(|e| &*e.target == node_id && &*e.target_port == "dmx")
        .collect();
    let [edge] = edges.as_slice() else {
        return None;
    };
    if edge.source_slice.is_some()
        || edge.target_slice.is_some()
        || edge.repeat > 1
        || edge.repeat_until.is_some()
    {
        return None;
    }
    let ty = get_node_type(plan.node_type(&edge.source)?)?;
    let source = (ty.build)(plan.node_config(&edge.source)?).ok()?;
    let spec = source.outputs().get(&edge.source_port)?;
    let rows = spec.count.fixed_count()?;
    let width = spec
        .components
        .or_else(|| spec.produces.resolve().and_then(|t| t.components))?;
    Some(rows * width)
}

register_node!(NodeType::new(
    "SacnUniverseNode",
    NodeKind::Transform,
    SacnUniverseNode::build,
    SacnUniverseNode::schema
)
.with_aliases(&["SacnUniverse"])
.with_plan_warnings(plan_warnings));

#[cfg(test)]
mod tests;
