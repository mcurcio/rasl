//! [`LifxSinkNode`] (`LifxSink`): streams colours to LIFX bulbs by address. A port of
//! `rasl/devices/lifx/node.py`.

use std::any::Any;
use std::sync::Arc;

use rasl_graph::mailbox::Mailbox;

use rasl_graph::node::config::{node_config_schema, parse_node_config};
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputPortSpec, Node, NodeBase, NodeConfigError,
    NodeContext, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext,
    TypeRef, Wiring,
};
use rasl_signal::{monotonic, MatrixPayload};
use rasl_units::Frequency;
use serde::Deserialize;

use super::client::{parse_target_list, LifxEndpoint, LifxLanClient, SetColor};
use crate::common::{check_ge, check_range, spawn_outlet, Events, Outlet};

const UINT16_MAX: f32 = 65535.0;
const MIN_KELVIN: f32 = 1500.0;
const MAX_KELVIN: f32 = 9000.0;
const KELVIN_RANGE: f32 = MAX_KELVIN - MIN_KELVIN;

/// `LifxSink`'s own settings (Python's `LifxSinkNode.Config` less the base settings). The
/// schema's descriptions are Python's.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct LifxSinkConfig {
    /// Comma-separated targets, each `ip`, `ip:port` or `mac@ip:port`.
    #[schemars(description = "Comma separated LIFX IP targets (optionally 'mac@ip:port')")]
    pub target: String,
    /// Pulls a second.
    #[serde(default = "default_fps")]
    #[schemars(description = "Pull rate (e.g. '30', '30hz', '30fps')")]
    pub fps: Frequency,
    /// Fade per command, milliseconds, 0..60000.
    #[serde(default)]
    #[schemars(
        range(min = 0, max = 60000),
        description = "Per-command fade duration in milliseconds"
    )]
    pub duration_ms: f64,
    /// The rapid flag (sent as no acknowledgement either way, as Python sends it).
    #[serde(default)]
    #[schemars(description = "Set rapid flag to bypass reliability/ack overhead")]
    pub rapid: bool,
    /// Seconds between unresolved-target warnings (and send-error logs), at least 0.5.
    #[serde(default = "default_log_interval")]
    #[schemars(
        range(min = 0.5),
        description = "Throttle interval for unresolved-target warnings"
    )]
    pub log_unresolved_interval_s: f64,
}

fn default_fps() -> Frequency {
    Frequency::from_hz(30.0).expect("30 Hz")
}

fn default_log_interval() -> f64 {
    5.0
}

impl LifxSinkConfig {
    /// The base settings and these from a config, checked.
    ///
    /// # Errors
    /// [`NodeConfigError`] for an unknown setting, a missing target, a fade outside 0..60000 ms, or an
    /// interval below 0.5 s.
    pub fn parse(value: &ConfigValue) -> Result<(BaseNodeConfig, Self), NodeConfigError> {
        let (base, config): (BaseNodeConfig, Self) = parse_node_config(value)?;
        check_range("duration_ms", config.duration_ms, 0.0, 60000.0)?;
        check_ge(
            "log_unresolved_interval_s",
            config.log_unresolved_interval_s,
            0.5,
        )?;
        Ok((base, config))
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
    base: NodeBase,
    config: LifxSinkConfig,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    endpoints: Vec<LifxEndpoint>,
    /// The sending task's mailbox: one command per started target, `None` to skip it.
    outbox: Option<Mailbox<Vec<Option<SetColor>>>>,
    targets: usize,
    span: tracing::Span,
    frames_sent: u64,
    frames_dropped: u64,
    last_unresolved_log: f64,
    pub(crate) events: Arc<Events>,
}

impl LifxSinkNode {
    /// A node from its base and own settings (as [`LifxSinkConfig::parse`] gives them).
    ///
    /// # Errors
    /// [`NodeConfigError`] when `target` names no address or a target does not parse.
    pub fn new((base, config): (BaseNodeConfig, LifxSinkConfig)) -> Result<Self, NodeConfigError> {
        let endpoints = parse_target_list(&config.target).map_err(NodeConfigError::node)?;
        if endpoints.is_empty() {
            return Err(NodeConfigError::node(
                "target must include at least one IP address",
            ));
        }
        Ok(Self {
            base: NodeBase::new(&base),
            inputs: PortSpecs::new([("color", InputPortSpec::new(TypeRef::from("color")))]),
            outputs: PortSpecs::default(),
            config,
            endpoints,
            outbox: None,
            targets: 0,
            span: tracing::Span::none(),
            frames_sent: 0,
            frames_dropped: 0,
            last_unresolved_log: f64::NEG_INFINITY,
            events: Arc::default(),
        })
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(LifxSinkConfig::parse(value)?)?))
    }

    fn schema() -> serde_json::Value {
        node_config_schema::<LifxSinkConfig>()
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
        let c: [f32; 4] = std::array::from_fn(|i| row[i].clamp(0.0, 1.0));
        let hue = ((c[0] * UINT16_MAX).round_ties_even() as u32 % 65536) as u16;
        let sat = (c[1] * UINT16_MAX).round_ties_even() as u16;
        let bri = (c[2] * UINT16_MAX).round_ties_even() as u16;
        let kelvin = (c[3] * KELVIN_RANGE + MIN_KELVIN)
            .round_ties_even()
            .clamp(MIN_KELVIN, MAX_KELVIN) as u16;
        Some([hue, sat, bri, kelvin])
    }

    fn hsbk_of(&mut self, payload: &MatrixPayload) -> Option<MatrixPayload> {
        match rasl_color::coerce_color(&payload.clone().into())
            .and_then(|c| rasl_color::to_model(&c, &rasl_color::HSBK))
        {
            Ok(hsbk) => Some(hsbk),
            Err(e) => {
                tracing::error!(parent: &self.span, event = "lifx_hsbk_convert_failed",
                    source_model = ?rasl_color::payloads::model_of(payload), payload_shape = ?payload.data().dim(), error = %e);
                self.events.note("lifx_hsbk_convert_failed", &e);
                None
            }
        }
    }
}

#[async_trait::async_trait]
impl Node for LifxSinkNode {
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

    /// Open one UDP socket per target. A target whose socket fails to open is logged and
    /// skipped; the node still starts.
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        self.span = ctx.span.clone();
        let mut clients = Vec::new();
        let mut failures = 0;
        for endpoint in &self.endpoints {
            let mut client = LifxLanClient::new(endpoint.clone(), None);
            if let Err(e) = client.start().await {
                failures += 1;
                tracing::error!(parent: &self.span, event = "lifx_client_start_failed", target = %endpoint.ip,
                    port = endpoint.port, error = %e);
                continue;
            }
            clients.push(client);
        }
        tracing::info!(parent: &self.span, event = "lifx_sink_started", targets = clients.len(),
            failed = failures, fps = self.config.fps.hz());
        self.targets = clients.len();
        self.outbox = (!clients.is_empty()).then(|| {
            spawn_outlet(
                ctx,
                vec![None; clients.len()],
                LifxOutlet {
                    clients,
                    log_interval_s: self.config.log_unresolved_interval_s,
                    span: self.span.clone(),
                    events: Arc::clone(&self.events),
                },
            )
        });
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
        let Some(outbox) = self.outbox.as_mut() else {
            self.frames_dropped += 1;
            let now = monotonic();
            if now - self.last_unresolved_log >= self.config.log_unresolved_interval_s {
                self.last_unresolved_log = now;
                tracing::warn!(parent: &self.span, event = "lifx_target_unresolved",
                    configured = self.endpoints.len(), active = 0);
                self.events.note("lifx_target_unresolved", "");
            }
            return Ok(());
        };
        let rows = data.nrows();
        let count = self.targets;
        // Which row each target gets: one to one, one row to all, or one target the first
        // row
        let row_of = |target: usize| -> Option<usize> {
            if rows == count {
                Some(target)
            } else if rows == 1 || (count == 1 && target == 0) {
                Some(0)
            } else {
                None
            }
        };
        if rows == 0 || !(rows == count || rows == 1 || count == 1) {
            if rows != 0 {
                tracing::warn!(parent: &self.span, event = "lifx_payload_light_mismatch", rows, targets = count);
                self.events
                    .note("lifx_payload_light_mismatch", format!("{rows} {count}"));
            }
            self.frames_dropped += 1;
            return Ok(());
        }
        let duration_ms = self.config.duration_ms.round_ties_even() as u32;
        let mut sent_any = false;
        let mut nan = false;
        outbox.put(|slot| {
            for (target, command) in slot.iter_mut().enumerate() {
                *command = None;
                let Some(row_index) = row_of(target).filter(|_| !nan) else {
                    continue;
                };
                let row = data.row(row_index);
                // Python's int(round(nan)) raises, failing the pull after the targets before
                // it were sent
                if row.iter().take(4).any(|v| v.is_nan()) {
                    nan = true;
                    continue;
                }
                let Some(row) = row.as_slice() else {
                    continue;
                };
                let Some([hue, saturation, brightness, kelvin]) = Self::row_to_lifx_color(row)
                else {
                    continue;
                };
                // Python's datagram transport hands a send error to error_received (a
                // no-op), so the frame counts as sent whatever the send does
                sent_any = true;
                *command = Some(SetColor {
                    hue,
                    saturation,
                    brightness,
                    kelvin,
                    duration_ms,
                });
            }
        });
        if sent_any {
            self.frames_sent += 1;
        } else if !nan {
            self.frames_dropped += 1;
        }
        if nan {
            return Err(NodeError::new("cannot convert float NaN to integer"));
        }
        Ok(())
    }

    async fn stop(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        // The runtime cancels the sending task, which closes the sockets
        self.outbox = None;
        tracing::info!(parent: &ctx.span, event = "lifx_sink_stopped", frames_sent = self.frames_sent,
            frames_dropped = self.frames_dropped);
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The sending task's side of a [`LifxSinkNode`]: its started clients.
struct LifxOutlet {
    clients: Vec<LifxLanClient>,
    log_interval_s: f64,
    span: tracing::Span,
    events: Arc<Events>,
}

#[async_trait::async_trait]
impl Outlet for LifxOutlet {
    type Item = Vec<Option<SetColor>>;

    /// Send each target its command. A send error is logged at most once per
    /// `log_unresolved_interval_s` per target, with the count since the last log: a
    /// connected socket to a closed port fails every other send, so a streak flag flaps.
    async fn send(&mut self, commands: &Vec<Option<SetColor>>) {
        let Self {
            clients,
            log_interval_s,
            span,
            events,
        } = self;
        for (client, command) in clients.iter_mut().zip(commands) {
            let Some(command) = *command else {
                continue;
            };
            if let Err(e) = client.send_set_color(command) {
                client.errors_since_log += 1;
                let now = monotonic();
                let due = client
                    .last_error_log
                    .is_none_or(|last| now - last >= *log_interval_s);
                if due {
                    tracing::error!(parent: &*span, event = "lifx_send_failed", client = %client.describe(),
                        error = %e, errors = client.errors_since_log);
                    events.note("lifx_send_failed", &e);
                    client.last_error_log = Some(now);
                    client.errors_since_log = 0;
                }
            }
        }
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
