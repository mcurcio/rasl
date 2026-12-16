//! [`GoveeLightNode`] (`GoveeLight`): sets a Govee light's colour each pull. A port of
//! `rasl/devices/govee/node.py` (PR 32).

use std::any::Any;

use rasl_graph::node::config::parse_config;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError,
    NodeContext, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext,
    TypeRef, Wiring,
};
use rasl_signal::{MatrixPayload, Metadata};
use rasl_units::Frequency;
use serde::Deserialize;
use serde_json::json;

use super::client::{GoveeLightClient, DEFAULT_GOVEE_PORT};
use crate::color;
use crate::common::{check_range, frame_metadata, node_schema, rounded_byte, Events};

/// `GoveeLight`'s settings (Python's `GoveeLightNode.Config`).
#[derive(Debug, Clone, Deserialize)]
pub struct GoveeLightConfig {
    /// The settings every node has.
    #[serde(flatten)]
    pub base: BaseNodeConfig,
    /// The device's IPv4 address or host name.
    pub host: String,
    /// The device's LAN control port.
    #[serde(default = "default_port")]
    pub port: i64,
    /// Pulls a second.
    #[serde(default = "default_fps")]
    pub fps: Frequency,
    /// The input port's name.
    #[serde(default = "default_input_port")]
    pub input_port: String,
}

fn default_port() -> i64 {
    i64::from(DEFAULT_GOVEE_PORT)
}

fn default_fps() -> Frequency {
    Frequency::from_hz(20.0).expect("20 Hz")
}

fn default_input_port() -> String {
    "light".into()
}

impl GoveeLightConfig {
    /// The settings from a config, checked.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a missing `host` or a `port` outside 1..65535.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let config: Self = parse_config(value)?;
        check_range("port", config.port, 1, 65535)?;
        Ok(config)
    }
}

/// A pull-driven sink that sends one RGB colour per pull to a Govee light as `colorwc`.
///
/// Each pull converts the input's colour to rgb (a plain matrix is read as rgb), rounds
/// each component of its one row to a byte (clipped to 0..1 first) and sends one
/// datagram. A frame that is not exactly one row, does not convert, finds the previous
/// datagram unsent, or meets a socket error is dropped and counted. An unreachable device
/// never fails the pull: the first failed send logs `govee_send_failed`, the next good one
/// `govee_send_recovered`.
pub struct GoveeLightNode {
    config: GoveeLightConfig,
    metadata: Metadata,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    client: Option<GoveeLightClient>,
    span: tracing::Span,
    frames_sent: u64,
    frames_dropped: u64,
    failing: bool,
    bad_row_count: Option<usize>,
    pub(crate) events: Events,
}

impl GoveeLightNode {
    /// A node from its settings.
    pub fn new(config: GoveeLightConfig) -> Self {
        let port = InputPortSpec::new(TypeRef::from("color"))
            .count(CountSpec::Fixed(1))
            .describe("one colour of any model, converted to rgb: the whole light's colour");
        Self {
            metadata: frame_metadata(&config.base),
            inputs: PortSpecs::new([(config.input_port.clone(), port)]),
            outputs: PortSpecs::default(),
            config,
            client: None,
            span: tracing::Span::none(),
            frames_sent: 0,
            frames_dropped: 0,
            failing: false,
            bad_row_count: None,
            events: Events::default(),
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(GoveeLightConfig::parse(value)?)))
    }

    fn schema() -> serde_json::Value {
        node_schema(
            "Config",
            "sink",
            json!({
                "host": {"type": "string", "description": "Target Govee device IPv4/hostname"},
                "port": {"type": "integer", "minimum": 1, "maximum": 65535, "default": 4003,
                         "description": "Govee LAN UDP control port (default 4003)"},
                "fps": {"default": "20hz", "description": "Pull rate (e.g. '30', '30hz', '30fps')"},
                "input_port": {"type": "string", "default": "light", "description": "Input ColorPayload port name"},
            }),
            &["host"],
        )
    }

    /// Frames sent and frames dropped since the node was made.
    pub fn stats(&self) -> (u64, u64) {
        (self.frames_sent, self.frames_dropped)
    }

    /// The payload's one row as rgb bytes, or `None` (logged) when it cannot be sent.
    pub(crate) fn rgb_row(&mut self, payload: &MatrixPayload) -> Option<[u8; 3]> {
        let rgb = match color::to_model(payload, color::SRGB) {
            Ok(rgb) => rgb,
            Err(e) => {
                tracing::error!(parent: &self.span, event = "govee_convert_failed", error = %e,
                    source_model = ?color::model_of(payload));
                self.events.note("govee_convert_failed", &e);
                return None;
            }
        };
        let data = rgb.data();
        if data.ncols() != 3 {
            tracing::error!(parent: &self.span, event = "govee_channel_mismatch", observed_shape = ?data.dim());
            self.events.note("govee_channel_mismatch", data.ncols());
            return None;
        }
        let rows = data.nrows();
        if rows != 1 {
            if Some(rows) != self.bad_row_count {
                tracing::warn!(parent: &self.span, event = "govee_row_count", expected = 1, received = rows);
                self.events.note("govee_row_count", rows);
            }
            self.bad_row_count = Some(rows);
            return None;
        }
        self.bad_row_count = None;
        Some([
            rounded_byte(data[[0, 0]]),
            rounded_byte(data[[0, 1]]),
            rounded_byte(data[[0, 2]]),
        ])
    }
}

#[async_trait::async_trait]
impl Node for GoveeLightNode {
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

    /// Open the UDP socket to the device. Sends nothing and waits for no answer; a host
    /// that does not resolve or has no route fails the start (the runtime retries it).
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        self.span = ctx.span.clone();
        let mut client = GoveeLightClient::new(&self.config.host, self.config.port as u16);
        client.start().await?;
        self.client = Some(client);
        self.failing = false;
        self.bad_row_count = None;
        tracing::info!(parent: &self.span, event = "govee_node_started", host = %self.config.host,
            port = self.config.port, fps = self.config.fps.hz());
        Ok(())
    }

    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        if self.client.is_none() {
            return Ok(());
        }
        let Some(frame) = io.read(&self.config.input_port)?.cloned() else {
            return Ok(());
        };
        let Some(matrix) = frame.payload().as_matrix() else {
            tracing::error!(parent: &self.span, event = "govee_invalid_payload", reason = "unsupported_type");
            self.frames_dropped += 1;
            return Ok(());
        };
        let Some([r, g, b]) = self.rgb_row(matrix) else {
            self.frames_dropped += 1;
            return Ok(());
        };
        let client = self.client.as_mut().expect("checked above");
        let sent = client
            .send_color(i64::from(r), i64::from(g), i64::from(b))
            .map_err(NodeError::new)?;
        let error = client.take_error();
        if error.is_some() || !sent {
            self.frames_dropped += 1;
            if !self.failing {
                let error = error.map_or_else(|| "send buffer full".to_string(), |e| e.to_string());
                tracing::warn!(parent: &self.span, event = "govee_send_failed", host = %self.config.host,
                    port = self.config.port, error = %error);
                self.events.note("govee_send_failed", &error);
            }
            self.failing = true;
            return Ok(());
        }
        if self.failing {
            tracing::info!(parent: &self.span, event = "govee_send_recovered", host = %self.config.host,
                port = self.config.port);
            self.events.note("govee_send_recovered", "");
        }
        self.failing = false;
        self.frames_sent += 1;
        Ok(())
    }

    /// Close the socket and log the sent and dropped frame counts.
    async fn stop(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        if let Some(mut client) = self.client.take() {
            client.close();
        }
        tracing::info!(parent: &ctx.span, event = "govee_node_stopped", host = %self.config.host,
            frames_sent = self.frames_sent, frames_dropped = self.frames_dropped);
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

register_node!(NodeType::new(
    "GoveeLightNode",
    NodeKind::Sink,
    GoveeLightNode::build,
    GoveeLightNode::schema
)
.with_aliases(&["GoveeLight"]));

#[cfg(test)]
mod tests;
