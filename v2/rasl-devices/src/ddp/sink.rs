//! [`DdpSinkNode`] (`DdpSink`): sends a matrix to a DDP device each pull. A port of
//! `rasl/devices/ddp/sink.py`.

use std::any::Any;
use std::time::Instant;

use rasl_graph::node::config::parse_config;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputPortSpec, Node, NodeConfigError, NodeContext,
    NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, Wiring,
};
use rasl_signal::{Metadata, MATRIX};
use rasl_units::Frequency;
use serde::Deserialize;
use serde_json::json;

use super::client::{DdpClient, DDP_PORT};
use crate::color;
use crate::common::{
    check_ge, frame_metadata, level_byte, monotonic, node_schema, resolve, value_error,
};

/// `DdpSink`'s settings (Python's `DdpSinkNode.Config`).
#[derive(Debug, Clone, Deserialize)]
pub struct DdpSinkConfig {
    /// The settings every node has.
    #[serde(flatten)]
    pub base: BaseNodeConfig,
    /// The input port's name.
    #[serde(default = "default_input_port")]
    pub input_port: String,
    /// The device's IP address or host name.
    pub target: String,
    /// Pulls a second (at most 1000 Hz).
    #[serde(default = "default_fps")]
    pub fps: Frequency,
    /// Most elements (pixels) sent; the rest of a longer frame is cut.
    #[serde(default)]
    pub max_count: Option<u64>,
    /// Set DDP's push flag on every packet, not only a frame's last.
    #[serde(default)]
    pub push_every_packet: bool,
}

fn default_input_port() -> String {
    "input".into()
}

fn default_fps() -> Frequency {
    Frequency::from_hz(20.0).expect("20 Hz is a frequency")
}

impl DdpSinkConfig {
    /// The settings from a config, checked as Python's validators check them.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a missing `target`, an `fps` above 1000 Hz or a `max_count` below 1.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let config: Self = parse_config(value)?;
        if let Some(max_count) = config.max_count {
            check_ge("max_count", max_count, 1)?;
        }
        if config.fps.hz() > 1000.0 {
            return Err(value_error("fps", "fps too high (max 1000hz)"));
        }
        Ok(config)
    }
}

/// Sends any matrix to a DDP device: values row by row, each clipped to 0..1 and sent as
/// `v * 255` truncated. A colour of any model arrives as sRGB (the port's `device_model`);
/// a plain matrix is sent raw at any width.
///
/// Drives the scheduler at `fps`. Each pull sends the input's frame whole without blocking;
/// a frame the socket cannot take whole is counted as dropped. A send error is logged,
/// never raised.
pub struct DdpSinkNode {
    config: DdpSinkConfig,
    metadata: Metadata,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    client: Option<DdpClient>,
    port: u16,
    span: tracing::Span,
    bytes: Vec<u8>,
    frames_sent: u64,
    frames_dropped: u64,
    diag: Diagnostics,
}

impl DdpSinkNode {
    /// A node from its settings.
    pub fn new(config: DdpSinkConfig) -> Self {
        let mut port = InputPortSpec::new(&MATRIX).describe(
            "any matrix, sent as clip(0..1) x 255: a colour of any model is converted to sRGB \
             on input; a plain matrix is sent raw at any width",
        );
        port.device_model = color::model_type(color::SRGB);
        Self {
            metadata: frame_metadata(&config.base),
            inputs: PortSpecs::new([(config.input_port.clone(), port)]),
            outputs: PortSpecs::default(),
            config,
            client: None,
            port: DDP_PORT,
            span: tracing::Span::none(),
            bytes: Vec::new(),
            frames_sent: 0,
            frames_dropped: 0,
            diag: Diagnostics::default(),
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
        node_schema(
            "Config",
            "sink",
            json!({
                "input_port": {"type": "string", "default": "input", "description": "Input port name"},
                "target": {"type": "string", "description": "Target IP address (required)"},
                "fps": {"default": "20hz", "description": "Pull rate (e.g. '30', '30hz', '30fps')"},
                "max_count": {"anyOf": [{"type": "integer", "minimum": 1}, {"type": "null"}], "default": null,
                              "description": "Maximum number of elements to send (e.g. pixels)."},
                "push_every_packet": {"type": "boolean", "default": false,
                                      "description": "Send DDP_PUSH flag on every packet (instead of only the last packet)."},
            }),
            &["target"],
        )
    }

    /// Frames sent whole, and frames dropped (not sent whole), since the node was made.
    pub fn stats(&self) -> (u64, u64) {
        (self.frames_sent, self.frames_dropped)
    }

    /// The bytes the last pull sent (or tried to), for tests.
    pub fn last_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Fill `self.bytes` from the input's frame; `Some(channels)` when there is one to send.
    fn quantize(&mut self, io: &dyn PortIo) -> Result<Option<usize>, NodeError> {
        let Some(frame) = io.read(&self.config.input_port)? else {
            return Ok(None);
        };
        let Some(matrix) = frame.payload().as_matrix() else {
            return Ok(None);
        };
        let channels = matrix.channels();
        self.bytes.clear();
        self.bytes
            .extend(matrix.data().iter().map(|&v| level_byte(v)));
        if let Some(max_count) = self.config.max_count {
            let max_len = usize::try_from(max_count)
                .unwrap_or(usize::MAX)
                .saturating_mul(channels);
            if max_len > 0 && self.bytes.len() > max_len {
                self.bytes.truncate(max_len);
            }
        }
        Ok((!self.bytes.is_empty()).then_some(channels))
    }
}

#[async_trait::async_trait]
impl Node for DdpSinkNode {
    fn id(&self) -> &str {
        &self.config.base.id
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
    fn max_consecutive_errors(&self) -> Option<u32> {
        self.config.base.max_consecutive_errors
    }
    fn pull_rate(&self, _wiring: &Wiring) -> Option<f64> {
        Some(self.config.fps.hz())
    }

    /// Resolve the target once and open a non-blocking socket. A target that does not
    /// resolve fails the start (the runtime retries it); Python resolved on every packet.
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        self.span = ctx.span.clone();
        let addr = resolve(&self.config.target, self.port).await?;
        let mut client = DdpClient::new(addr);
        client.connect(false)?;
        self.client = Some(client);
        tracing::info!(parent: &self.span, event = "ddp_sink_started", target = %self.config.target,
            fps = self.config.fps.hz(), input_port = %self.config.input_port);
        Ok(())
    }

    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        if self.client.is_none() {
            return Ok(());
        }
        let Some(channels) = self.quantize(io)? else {
            return Ok(());
        };
        let send_start = Instant::now();
        self.diag
            .run(&self.span, &self.config.target, &self.bytes, channels);
        let client = self.client.as_mut().expect("checked above");
        match client.send_nonblocking(&self.bytes, 0, self.config.push_every_packet) {
            Ok(next_offset) => {
                let send_ms = send_start.elapsed().as_secs_f64() * 1000.0;
                if next_offset == 0 {
                    self.frames_sent += 1;
                } else {
                    self.frames_dropped += 1;
                }
                if send_ms > 10.0 {
                    tracing::warn!(parent: &self.span, event = "ddp_send_slow", target = %self.config.target,
                        send_ms, payload_bytes = self.bytes.len(), next_offset);
                }
            }
            Err(e) => {
                tracing::error!(parent: &self.span, event = "ddp_send_error", target = %self.config.target,
                    error = %e);
            }
        }
        Ok(())
    }

    async fn stop(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        if let Some(mut client) = self.client.take() {
            client.close();
        }
        tracing::info!(parent: &ctx.span, event = "ddp_sink_stopped", target = %self.config.target,
            frames_sent = self.frames_sent, frames_dropped = self.frames_dropped);
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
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
        let now = monotonic();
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
