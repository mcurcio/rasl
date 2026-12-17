//! [`LifxSinkNode`] (`LifxSink`): streams colours to LIFX bulbs by address. A port of
//! `rasl/devices/lifx/node.py`.

use std::any::Any;

use rasl_graph::node::config::parse_config;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputPortSpec, Node, NodeConfigError, NodeContext,
    NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, TypeRef, Wiring,
};
use rasl_signal::{MatrixPayload, Metadata};
use rasl_units::Frequency;
use serde::Deserialize;
use serde_json::json;

use super::client::{parse_target_list, LifxEndpoint, LifxLanClient, SetColor};
use crate::color;
use crate::common::{check_ge, check_range, frame_metadata, monotonic, node_schema, Events};

const UINT16_MAX: f32 = 65535.0;
const MIN_KELVIN: f32 = 1500.0;
const MAX_KELVIN: f32 = 9000.0;
const KELVIN_RANGE: f32 = MAX_KELVIN - MIN_KELVIN;

/// `LifxSink`'s settings (Python's `LifxSinkNode.Config`).
#[derive(Debug, Clone, Deserialize)]
pub struct LifxSinkConfig {
    /// The settings every node has.
    #[serde(flatten)]
    pub base: BaseNodeConfig,
    /// Comma-separated targets, each `ip`, `ip:port` or `mac@ip:port`.
    pub target: String,
    /// Pulls a second.
    #[serde(default = "default_fps")]
    pub fps: Frequency,
    /// Fade per command, milliseconds, 0..60000.
    #[serde(default)]
    pub duration_ms: f64,
    /// The rapid flag (sent as no acknowledgement either way, as Python sends it).
    #[serde(default)]
    pub rapid: bool,
    /// Seconds between unresolved-target warnings, at least 0.5.
    #[serde(default = "default_log_interval")]
    pub log_unresolved_interval_s: f64,
}

fn default_fps() -> Frequency {
    Frequency::from_hz(30.0).expect("30 Hz")
}

fn default_log_interval() -> f64 {
    5.0
}

impl LifxSinkConfig {
    /// The settings from a config, checked.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a missing target, a fade outside 0..60000 ms, or an
    /// interval below 0.5 s.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let config: Self = parse_config(value)?;
        check_range("duration_ms", config.duration_ms, 0.0, 60000.0)?;
        check_ge(
            "log_unresolved_interval_s",
            config.log_unresolved_interval_s,
            0.5,
        )?;
        Ok(config)
    }
}

/// A pull-driven sink that sends HSBK colours to LIFX bulbs by address.
///
/// Each pull converts the input to HSBK (a plain matrix is read as rgb) and scales each row
/// to LIFX units: hue, saturation and brightness from 0..1 to 0..65535, kelvin from 0..1 to
/// 1500..9000. Rows go to targets one to one when the counts match; one row goes to every
/// target; one target gets the first row. Any other combination drops the frame. A frame
/// counts as sent when at least one target was sent a packet.
pub struct LifxSinkNode {
    config: LifxSinkConfig,
    metadata: Metadata,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    endpoints: Vec<LifxEndpoint>,
    clients: Vec<LifxLanClient>,
    span: tracing::Span,
    frames_sent: u64,
    frames_dropped: u64,
    last_unresolved_log: f64,
    pub(crate) events: Events,
}

impl LifxSinkNode {
    /// A node from its settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] when `target` names no address or a target does not parse.
    pub fn new(config: LifxSinkConfig) -> Result<Self, NodeConfigError> {
        let endpoints = parse_target_list(&config.target).map_err(NodeConfigError::node)?;
        if endpoints.is_empty() {
            return Err(NodeConfigError::node(
                "target must include at least one IP address",
            ));
        }
        Ok(Self {
            metadata: frame_metadata(&config.base),
            inputs: PortSpecs::new([("color", InputPortSpec::new(TypeRef::from("color")))]),
            outputs: PortSpecs::default(),
            config,
            endpoints,
            clients: Vec::new(),
            span: tracing::Span::none(),
            frames_sent: 0,
            frames_dropped: 0,
            last_unresolved_log: f64::NEG_INFINITY,
            events: Events::default(),
        })
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(LifxSinkConfig::parse(value)?)?))
    }

    fn schema() -> serde_json::Value {
        node_schema(
            "Config",
            "sink",
            json!({
                "target": {"type": "string", "description": "Comma separated LIFX IP targets (optionally 'mac@ip:port')"},
                "fps": {"default": "30hz", "description": "Pull rate (e.g. '30', '30hz', '30fps')"},
                "duration_ms": {"type": "number", "minimum": 0.0, "maximum": 60000.0, "default": 0.0,
                                "description": "Per-command fade duration in milliseconds"},
                "rapid": {"type": "boolean", "default": false, "description": "Set rapid flag to bypass reliability/ack overhead"},
                "log_unresolved_interval_s": {"type": "number", "minimum": 0.5, "default": 5.0,
                                              "description": "Throttle interval for unresolved-target warnings"},
            }),
            &["target"],
        )
    }

    /// Frames sent and frames dropped since the node was made.
    pub fn stats(&self) -> (u64, u64) {
        (self.frames_sent, self.frames_dropped)
    }

    /// One HSBK row (0..1 each) in LIFX units: clipped, scaled in float32 and rounded half
    /// to even, as numpy and Python's `round` do; kelvin kept in 1500..9000.
    pub fn row_to_lifx_color(row: &[f32]) -> Option<[u16; 4]> {
        if row.len() < 4 {
            return None;
        }
        let c: Vec<f32> = row[..4].iter().map(|v| v.clamp(0.0, 1.0)).collect();
        let hue = ((c[0] * UINT16_MAX).round_ties_even() as u32 % 65536) as u16;
        let sat = (c[1] * UINT16_MAX).round_ties_even() as u16;
        let bri = (c[2] * UINT16_MAX).round_ties_even() as u16;
        let kelvin = (c[3] * KELVIN_RANGE + MIN_KELVIN)
            .round_ties_even()
            .clamp(MIN_KELVIN, MAX_KELVIN) as u16;
        Some([hue, sat, bri, kelvin])
    }

    fn hsbk_of(&mut self, payload: &MatrixPayload) -> Option<MatrixPayload> {
        match color::to_model(payload, color::HSBK) {
            Ok(hsbk) => Some(hsbk),
            Err(e) => {
                tracing::error!(parent: &self.span, event = "lifx_hsbk_convert_failed",
                    source_model = ?color::model_of(payload), payload_shape = ?payload.data().dim(), error = %e);
                self.events.note("lifx_hsbk_convert_failed", &e);
                None
            }
        }
    }
}

#[async_trait::async_trait]
impl Node for LifxSinkNode {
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

    /// Open one UDP socket per target. A target whose socket fails to open is logged and
    /// skipped; the node still starts.
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        self.span = ctx.span.clone();
        self.clients.clear();
        let mut failures = 0;
        for endpoint in &self.endpoints {
            let mut client = LifxLanClient::new(endpoint.clone(), None);
            if let Err(e) = client.start().await {
                failures += 1;
                tracing::error!(parent: &self.span, event = "lifx_client_start_failed", target = %endpoint.ip,
                    port = endpoint.port, error = %e);
                continue;
            }
            self.clients.push(client);
        }
        tracing::info!(parent: &self.span, event = "lifx_sink_started", targets = self.clients.len(),
            failed = failures, fps = self.config.fps.hz());
        Ok(())
    }

    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read("color")?.cloned() else {
            return Ok(());
        };
        let Some(matrix) = frame.payload().as_matrix() else {
            tracing::error!(parent: &self.span, event = "lifx_invalid_payload", reason = "unsupported_type");
            self.frames_dropped += 1;
            return Ok(());
        };
        let Some(hsbk) = self.hsbk_of(matrix) else {
            self.frames_dropped += 1;
            return Ok(());
        };
        let data = hsbk.data();
        if data.ncols() != 4 {
            self.frames_dropped += 1;
            tracing::error!(parent: &self.span, event = "lifx_channel_mismatch", shape = ?data.dim());
            return Ok(());
        }
        if self.clients.is_empty() {
            self.frames_dropped += 1;
            let now = monotonic();
            if now - self.last_unresolved_log >= self.config.log_unresolved_interval_s {
                self.last_unresolved_log = now;
                tracing::warn!(parent: &self.span, event = "lifx_target_unresolved",
                    configured = self.endpoints.len(), active = 0);
                self.events.note("lifx_target_unresolved", "");
            }
            return Ok(());
        }
        let rows = data.nrows();
        let count = self.clients.len();
        // (client, row) pairs: one to one, one row to all, or one target the first row
        let assignments: Vec<(usize, usize)> = if rows == 0 {
            Vec::new()
        } else if rows == count {
            (0..count).map(|i| (i, i)).collect()
        } else if rows == 1 {
            (0..count).map(|i| (i, 0)).collect()
        } else if count == 1 {
            vec![(0, 0)]
        } else {
            tracing::warn!(parent: &self.span, event = "lifx_payload_light_mismatch", rows, targets = count);
            self.events
                .note("lifx_payload_light_mismatch", format!("{rows} {count}"));
            Vec::new()
        };
        if assignments.is_empty() {
            self.frames_dropped += 1;
            return Ok(());
        }
        let duration_ms = self.config.duration_ms.round_ties_even() as u32;
        let span = self.span.clone();
        let mut sent_any = false;
        for (client_index, row_index) in assignments {
            let row: Vec<f32> = data.row(row_index).to_vec();
            // Python's int(round(nan)) raises, failing the pull
            if row.iter().take(4).any(|v| v.is_nan()) {
                return Err(NodeError::new("cannot convert float NaN to integer"));
            }
            let Some([hue, saturation, brightness, kelvin]) = Self::row_to_lifx_color(&row) else {
                continue;
            };
            let client = &mut self.clients[client_index];
            let result = client.send_set_color(SetColor {
                hue,
                saturation,
                brightness,
                kelvin,
                duration_ms,
            });
            // Python's datagram transport hands a send error to error_received (a no-op) and
            // the frame counts as sent. Here the error is logged, at most once per
            // log_unresolved_interval_s per target, with the count since the last log: a
            // connected socket to a closed port fails every other send, so a streak flag flaps.
            sent_any = true;
            if let Err(e) = result {
                client.errors_since_log += 1;
                let now = monotonic();
                let due = client
                    .last_error_log
                    .is_none_or(|last| now - last >= self.config.log_unresolved_interval_s);
                if due {
                    tracing::error!(parent: &span, event = "lifx_send_failed", client = %client.describe(),
                        error = %e, errors = client.errors_since_log);
                    self.events.note("lifx_send_failed", &e);
                    client.last_error_log = Some(now);
                    client.errors_since_log = 0;
                }
            }
        }
        if sent_any {
            self.frames_sent += 1;
        } else {
            self.frames_dropped += 1;
        }
        Ok(())
    }

    /// Close every socket and log the sent and dropped frame counts.
    async fn stop(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        for client in &mut self.clients {
            client.stop();
        }
        self.clients.clear();
        tracing::info!(parent: &ctx.span, event = "lifx_sink_stopped", frames_sent = self.frames_sent,
            frames_dropped = self.frames_dropped);
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

register_node!(NodeType::new(
    "LifxSinkNode",
    NodeKind::Sink,
    LifxSinkNode::build,
    LifxSinkNode::schema
)
.with_aliases(&["LifxSink"]));

#[cfg(test)]
mod tests;
