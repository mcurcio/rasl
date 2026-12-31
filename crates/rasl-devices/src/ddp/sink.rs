//! [`DdpSinkNode`] (`DdpSink`): sends a matrix to a DDP device each pull. A port of
//! `rasl/devices/ddp/sink.py`.

use std::any::Any;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rasl_graph::node::config::{node_config_schema, parse_node_config};
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputPortSpec, Node, NodeBase, NodeConfigError,
    NodeContext, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext,
    Wiring,
};
use rasl_signal::MATRIX;
use rasl_units::Frequency;
use serde::Deserialize;

use super::client::{DdpClient, DDP_PORT};
use crate::common::{
    check_ge, level_byte, spawn_outlet, value_error, Outbox, Outlet, Resolver, SinkStats,
};

/// `DdpSink`'s own settings (Python's `DdpSinkNode.Config` less the base settings). The
/// schema's descriptions are Python's.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct DdpSinkConfig {
    /// The input port's name.
    #[serde(default = "default_input_port")]
    #[schemars(description = "Input port name")]
    pub input_port: String,
    /// The device's IP address or host name.
    #[schemars(description = "Target IP address (required)")]
    pub target: String,
    /// Pulls a second (at most 1000 Hz).
    #[serde(default = "default_fps")]
    #[schemars(description = "Pull rate (e.g. '30', '30hz', '30fps')")]
    pub fps: Frequency,
    /// Most elements (pixels) sent; the rest of a longer frame is cut.
    #[serde(default)]
    #[schemars(
        range(min = 1),
        description = "Maximum number of elements to send (e.g. pixels)."
    )]
    pub max_count: Option<u64>,
    /// Set DDP's push flag on every packet, not only a frame's last.
    #[serde(default)]
    #[schemars(
        description = "Send DDP_PUSH flag on every packet (instead of only the last packet)."
    )]
    pub push_every_packet: bool,
}

fn default_input_port() -> String {
    "input".into()
}

fn default_fps() -> Frequency {
    Frequency::from_hz(20.0).expect("20 Hz is a frequency")
}

impl DdpSinkConfig {
    /// The base settings and these from a config, checked as Python's validators check them.
    ///
    /// # Errors
    /// [`NodeConfigError`] for an unknown setting, a missing `target`, an `fps` above
    /// 1000 Hz or a `max_count` below 1.
    pub fn parse(value: &ConfigValue) -> Result<(BaseNodeConfig, Self), NodeConfigError> {
        let (base, config): (BaseNodeConfig, Self) = parse_node_config(value)?;
        if let Some(max_count) = config.max_count {
            check_ge("max_count", max_count, 1)?;
        }
        if config.fps.hz() > 1000.0 {
            return Err(value_error("fps", "fps too high (max 1000hz)"));
        }
        Ok((base, config))
    }
}

/// Sends any matrix to a DDP device: values row by row, each clipped to 0..1 and sent as
/// `v * 255` truncated. A colour of any model arrives as sRGB (the port's `device_model`);
/// a plain matrix is sent raw at any width.
///
/// Drives the scheduler at `fps`. Each pull quantizes the input's frame into a
/// latest-wins mailbox; the node's own task sends it whole, waiting for socket buffer space
/// up to [`SEND_WAIT`] or one frame period, whichever is shorter, so a slow network never
/// reaches the show thread (owner, 2026-12-17). A frame not sent whole (cut short,
/// superseded by a newer one before the task got to it, or failed) is counted as dropped.
/// A send error is logged, never raised.
pub struct DdpSinkNode {
    base: NodeBase,
    config: DdpSinkConfig,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    outbox: Option<Outbox<DdpOutlet>>,
    port: u16,
    span: tracing::Span,
    stats: Arc<SinkStats>,
}

/// The problems the sink counts, by their log events' names.
const PROBLEMS: [&str; 6] = [
    "ddp_no_address",
    "ddp_resolve_failed",
    "ddp_socket_error",
    "ddp_frame_cut",
    "ddp_send_error",
    "ddp_send_slow",
];

/// How long the sending task waits for socket buffer space before giving up on the rest
/// of a frame. Python sent without waiting and dropped the frame at once.
pub const SEND_WAIT: Duration = Duration::from_millis(50);

/// Bytes each mailbox slot holds before a frame outgrows it, without `max_count`: 4096
/// RGB pixels. With `max_count`, room for that many 4-channel pixels.
const DEFAULT_FRAME_BYTES: usize = 4096 * 3;

/// One frame for the sending task: the bytes, and the channels a pixel has (for the
/// diagnostics). Clones keep the capacity, so every mailbox slot is sized at start.
#[derive(Debug, Default)]
struct DdpFrame {
    bytes: Vec<u8>,
    channels: usize,
}

impl Clone for DdpFrame {
    fn clone(&self) -> Self {
        let mut bytes = Vec::with_capacity(self.bytes.capacity());
        bytes.extend_from_slice(&self.bytes);
        Self {
            bytes,
            channels: self.channels,
        }
    }
}

impl DdpSinkNode {
    /// A node from its base and own settings (as [`DdpSinkConfig::parse`] gives them).
    pub fn new((base, config): (BaseNodeConfig, DdpSinkConfig)) -> Self {
        let mut port = InputPortSpec::new(&MATRIX).describe(
            "any matrix, sent as clip(0..1) x 255: a colour of any model is converted to sRGB \
             on input; a plain matrix is sent raw at any width",
        );
        port.device_model = Some(&rasl_color::RGB);
        Self {
            base: NodeBase::new(&base),
            inputs: PortSpecs::new([(config.input_port.clone(), port)]),
            outputs: PortSpecs::default(),
            config,
            outbox: None,
            port: DDP_PORT,
            span: tracing::Span::none(),
            stats: SinkStats::new(&PROBLEMS),
        }
    }

    /// Send to `port` instead of DDP's 4048 (tests, which listen on an ephemeral port).
    #[cfg(test)]
    pub(crate) fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(DdpSinkConfig::parse(value)?)))
    }

    fn schema() -> serde_json::Value {
        node_config_schema::<DdpSinkConfig>()
    }

    /// Frames sent whole, and frames handed to the sending task but not (yet) sent whole,
    /// since the node was made.
    pub fn stats(&self) -> (u64, u64) {
        (self.stats.sent(), self.stats.dropped())
    }

    /// The node's counters, readable while it runs.
    pub fn sink_stats(&self) -> Arc<SinkStats> {
        Arc::clone(&self.stats)
    }
}

#[async_trait::async_trait]
impl Node for DdpSinkNode {
    /// External: Drives devices.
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
    fn pull_rate(&self, _wiring: &Wiring) -> Option<f64> {
        Some(self.config.fps.hz())
    }

    /// Start the sending task. It looks the target up and opens the socket itself
    /// ([`Resolver`]): a target that does not resolve never fails the start, so one dark
    /// strip never stops the show (Python resolved on every packet).
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        self.span = ctx.span.clone();
        self.stats.report(ctx);
        let capacity = self.config.max_count.map_or(DEFAULT_FRAME_BYTES, |n| {
            usize::try_from(n)
                .unwrap_or(usize::MAX)
                .saturating_mul(4)
                .min(DEFAULT_FRAME_BYTES * 16)
        });
        let period = Duration::from_secs_f64(1.0 / self.config.fps.hz());
        self.outbox = Some(spawn_outlet(
            ctx,
            DdpFrame {
                bytes: Vec::with_capacity(capacity),
                channels: 0,
            },
            &self.stats,
            DdpOutlet {
                wait: SEND_WAIT.min(period),
                resolver: Resolver::new(&self.config.target, self.port),
                client: None,
                target: self.config.target.clone(),
                push_every_packet: self.config.push_every_packet,
                span: self.span.clone(),
                diag: Diagnostics::default(),
                stats: Arc::clone(&self.stats),
            },
        ));
        tracing::info!(parent: &self.span, event = "ddp_sink_started", target = %self.config.target,
            fps = self.config.fps.hz(), input_port = %self.config.input_port);
        Ok(())
    }

    /// Quantize the input's frame into the sending task's mailbox: values row by row,
    /// `clip(0..1) x 255`, cut to `max_count` pixels. Nothing goes for no frame or an empty
    /// one. Allocates only when a frame is larger than any before it.
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(outbox) = self.outbox.as_mut() else {
            return Ok(());
        };
        self.stats.check_task()?;
        let Some(frame) = io.read(&self.config.input_port)? else {
            return Ok(());
        };
        let Some(matrix) = frame.payload().as_matrix() else {
            return Ok(());
        };
        let channels = matrix.channels();
        let mut len = matrix.data().len();
        if let Some(max_count) = self.config.max_count {
            let max_len = usize::try_from(max_count)
                .unwrap_or(usize::MAX)
                .saturating_mul(channels);
            if max_len > 0 {
                len = len.min(max_len);
            }
        }
        if len == 0 {
            return Ok(());
        }
        self.stats.hand_over(|| {
            outbox.put(|slot| {
                slot.channels = channels;
                slot.bytes.clear();
                slot.bytes
                    .extend(matrix.data().iter().take(len).map(|&v| level_byte(v)));
            })
        });
        Ok(())
    }

    /// Drop the mailbox; the runtime cancels the sending task, which closes the socket.
    async fn stop(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        self.outbox = None;
        let (frames_sent, frames_dropped) = self.stats();
        tracing::info!(parent: &ctx.span, event = "ddp_sink_stopped", target = %self.config.target,
            frames_sent, frames_dropped);
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The sending task's side of a [`DdpSinkNode`].
struct DdpOutlet {
    wait: Duration,
    resolver: Resolver,
    /// Opened on the first send with an address, and again when the address changes.
    client: Option<DdpClient>,
    target: String,
    push_every_packet: bool,
    span: tracing::Span,
    diag: Diagnostics,
    stats: Arc<SinkStats>,
}

#[async_trait::async_trait]
impl Outlet for DdpOutlet {
    type Item = DdpFrame;

    /// Send the frame whole, packet after packet, waiting for buffer space up to the
    /// outlet's wait; what is left after that is dropped with the frame (the push flag is on
    /// the last packet only, so a device never shows a part).
    async fn send(&mut self, frame: &DdpFrame) {
        let lookup = self.resolver.lookup().await;
        if lookup.failed {
            self.stats.met("ddp_resolve_failed");
        }
        if let Some(e) = &lookup.error {
            // once per outage; the retries after it are quiet until it resolves again
            tracing::warn!(parent: &self.span, event = "ddp_resolve_failed", target = %self.target,
                error = %e, have_address = lookup.addr.is_some());
        }
        if let Some(failures) = lookup.recovered_after {
            tracing::info!(parent: &self.span, event = "ddp_resolve_recovered", target = %self.target,
                failed_lookups = failures);
        }
        let Some(addr) = lookup.addr else {
            self.stats.met("ddp_no_address");
            return;
        };
        if lookup.changed || self.client.is_none() {
            let mut client = DdpClient::new(addr);
            if let Err(e) = client.connect(false) {
                // drop the old socket too, so the next send reopens to the new address
                self.client = None;
                self.stats.met("ddp_socket_error");
                tracing::error!(parent: &self.span, event = "ddp_socket_error", target = %self.target,
                    error = %e);
                return;
            }
            self.client = Some(client);
        }
        let Some(client) = self.client.as_mut() else {
            return;
        };
        let started = Instant::now();
        self.diag
            .run(&self.span, &self.target, &frame.bytes, frame.channels);
        let mut offset = 0;
        let mut sending = Duration::ZERO;
        let outcome = loop {
            let attempt = Instant::now();
            let result = client.send_nonblocking(&frame.bytes, offset, self.push_every_packet);
            sending += attempt.elapsed();
            match result {
                Ok(0) => break Ok(true),
                Ok(next) if started.elapsed() < self.wait => {
                    offset = next;
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                Ok(_) => break Ok(false),
                Err(e) => break Err(e),
            }
        };
        match outcome {
            Ok(true) => self.stats.sent_one(),
            Ok(false) => {
                self.stats.met("ddp_frame_cut");
                tracing::warn!(parent: &self.span, event = "ddp_frame_cut", target = %self.target,
                    payload_bytes = frame.bytes.len(), sent_bytes = offset,
                    waited_ms = started.elapsed().as_secs_f64() * 1000.0);
            }
            Err(e) => {
                self.resolver.send_failed();
                self.stats.met("ddp_send_error");
                tracing::error!(parent: &self.span, event = "ddp_send_error", target = %self.target,
                    error = %e);
            }
        }
        let send_ms = sending.as_secs_f64() * 1000.0;
        if send_ms > 10.0 {
            self.stats.met("ddp_send_slow");
            tracing::warn!(parent: &self.span, event = "ddp_send_slow", target = %self.target,
                send_ms, payload_bytes = frame.bytes.len(), next_offset = offset);
        }
    }
}

/// Python's `_run_diagnostics` on the bytes about to go: a checksum and level summary,
/// logged once a second, or at once when a frame looks wrong (mostly white, or very
/// different from the last).
#[derive(Debug, Default)]
struct Diagnostics {
    prev_checksum: Option<u32>,
    prev: Vec<u8>,
    last_log: f64,
}

impl Diagnostics {
    fn run(&mut self, span: &tracing::Span, target: &str, bytes: &[u8], channels: usize) {
        if bytes.is_empty() {
            return;
        }
        let now = rasl_signal::monotonic();
        let should_log = now - self.last_log >= 1.0;
        let checksum = crc32fast::hash(bytes);
        let white = bytes.iter().filter(|&&b| b == 255).count();
        let zero = bytes.iter().filter(|&&b| b == 0).count();
        let white_ratio = white as f64 / bytes.len() as f64;
        let delta_mean = (self.prev.len() == bytes.len()).then(|| {
            let total: u64 = bytes
                .iter()
                .zip(&self.prev)
                .map(|(&a, &b)| u64::from(a.abs_diff(b)))
                .sum();
            total as f64 / bytes.len() as f64
        });
        let suspicious = white_ratio > 0.90 || delta_mean.is_some_and(|d| d > 40.0);
        if suspicious || should_log {
            let min = bytes.iter().min().copied().unwrap_or(0);
            let max = bytes.iter().max().copied().unwrap_or(0);
            tracing::info!(parent: span, event = "ddp_frame_diag", target, bytes = bytes.len(), checksum,
                prev_checksum = ?self.prev_checksum, channels, min, max, non_finite = 0, below0 = 0,
                above1 = 0, white_ratio, zero_ratio = zero as f64 / bytes.len() as f64,
                delta_mean = ?delta_mean, suspicious);
            self.last_log = now;
        }
        self.prev_checksum = Some(checksum);
        self.prev.clear();
        self.prev.extend_from_slice(bytes);
    }
}

register_node!(NodeType::new(
    "DdpSinkNode",
    NodeKind::Sink,
    DdpSinkNode::build,
    DdpSinkNode::schema
)
.with_aliases(&["DdpSink"]));

#[cfg(test)]
mod tests;
