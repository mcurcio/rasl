//! [`LifxSinkNode`] (`LifxSink`): streams colours to LIFX bulbs by address. A port of
//! `rasl/devices/lifx/node.py`.

use std::any::Any;
use std::sync::Arc;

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
use super::version;
use crate::check::{self, CheckMode, Gates};

/// The source id the capability check's GetVersion carries ("rasl").
const CHECK_SOURCE: u32 = 0x6c73_6172;
use crate::common::{
    check_ge, check_range, flag_input, is_true, spawn_outlet, Events, Outbox, Outlet, RawMatrix,
    SinkStats,
};

/// The input that says whether the sink sends.
const ENABLED: &str = "enabled";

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
    /// Ask each target its product at start and check it shows one colour (Rust only): one
    /// GetVersion per target from a second socket at each start and restart (a reload
    /// included), one try with a 2 s timeout, so a lost packet only warns
    /// (`device_check_no_answer`).
    #[serde(default)]
    #[schemars(
        description = "Capability check at start (Rust only): warn (default), refuse (stop sending to a target that fails) or off"
    )]
    pub check: crate::check::CheckMode,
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
///
/// The optional `enabled` input hands the bulbs to another controller: while it is
/// connected and false, or has no frame yet, a pull sends nothing and counts nothing, and
/// the bulbs keep the colour they have. Unconnected, the sink always sends. A change takes
/// effect at the next pull; a frame an earlier pull handed over is still sent.
///
/// At start a background task runs the capability check ([`crate::check`], `check`
/// setting): each target is asked its product ([`super::version`]), and a white-only,
/// multizone or matrix product is logged, or under `refuse` no longer sent to.
pub struct LifxSinkNode {
    base: NodeBase,
    config: LifxSinkConfig,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    endpoints: Vec<LifxEndpoint>,
    /// The sending task's mailbox: the input as it came.
    outbox: Option<Outbox<LifxOutlet>>,
    targets: usize,
    span: tracing::Span,
    node_id: Arc<str>,
    stats: Arc<SinkStats>,
    last_unresolved_log: f64,
    pub(crate) events: Arc<Events>,
}

/// The problems the sink counts, by their log events' names.
const PROBLEMS: [&str; 11] = [
    "lifx_client_start_failed",
    "lifx_target_unresolved",
    "lifx_invalid_payload",
    "lifx_hsbk_convert_failed",
    "lifx_channel_mismatch",
    "lifx_payload_light_mismatch",
    "lifx_send_failed",
    check::UNKNOWN,
    check::NO_ANSWER,
    check::FAILED,
    check::REFUSED,
];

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
            inputs: PortSpecs::new([
                ("color", InputPortSpec::new(TypeRef::from("color"))),
                (
                    ENABLED,
                    flag_input(
                        "Whether to send: while false, or before its first frame, nothing is \
                         sent and the bulbs are left as they are. Not connected: always send",
                    ),
                ),
            ])
            .with_default("color"),
            outputs: PortSpecs::default(),
            config,
            endpoints,
            outbox: None,
            targets: 0,
            span: tracing::Span::none(),
            node_id: Arc::from(""),
            stats: SinkStats::new(&PROBLEMS),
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
        (self.stats.sent(), self.stats.dropped())
    }

    /// The node's counters, readable while it runs.
    pub fn sink_stats(&self) -> Arc<SinkStats> {
        Arc::clone(&self.stats)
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
}

#[async_trait::async_trait]
impl Node for LifxSinkNode {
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

    /// Open one UDP socket per target. A target whose socket fails to open is logged and
    /// skipped; the node still starts.
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        self.span = ctx.span.clone();
        self.node_id = Arc::clone(&ctx.node_id);
        self.stats.report(ctx);
        let mut clients = Vec::new();
        let mut failures = 0;
        for endpoint in &self.endpoints {
            let mut client = LifxLanClient::new(endpoint.clone(), None);
            if let Err(e) = client.start().await {
                failures += 1;
                self.stats.met("lifx_client_start_failed");
                tracing::error!(parent: &self.span, event = "lifx_client_start_failed", target = %endpoint.ip,
                    port = endpoint.port, error = %e);
                continue;
            }
            clients.push(client);
        }
        tracing::info!(parent: &self.span, event = "lifx_sink_started", targets = clients.len(),
            failed = failures, fps = self.config.fps.hz());
        self.targets = clients.len();
        let gates = Gates::new(clients.len());
        // Never offline: a parity run sends nothing but what Python sent
        if self.config.check != CheckMode::Off && crate::net::offline().is_none() {
            let mode = self.config.check;
            let span = self.span.clone();
            let targets: Vec<LifxEndpoint> = clients.iter().map(|c| c.endpoint().clone()).collect();
            let gates = gates.clone();
            let stats = Arc::clone(&self.stats);
            ctx.start_background(async move {
                for (i, endpoint) in targets.iter().enumerate() {
                    let Ok(port) = u16::try_from(endpoint.port) else {
                        continue;
                    };
                    let Ok(addr) = crate::common::resolve(&endpoint.ip, port).await else {
                        continue;
                    };
                    let verdict = version::check(addr, endpoint.mac.as_deref(), CHECK_SOURCE).await;
                    let what = format!("{}:{}", endpoint.ip, endpoint.port);
                    check::apply(mode, &span, &what, i, &verdict, &gates, &stats);
                }
            });
        }
        self.outbox = (!clients.is_empty()).then(|| {
            spawn_outlet(
                ctx,
                RawMatrix::with_capacity(clients.len() * 4),
                &self.stats,
                LifxOutlet {
                    gates,
                    duration_ms: self.config.duration_ms.round_ties_even() as u32,
                    stats: Arc::clone(&self.stats),
                    clients,
                    log_interval_s: self.config.log_unresolved_interval_s,
                    span: self.span.clone(),
                    events: Arc::clone(&self.events),
                },
            )
        });
        Ok(())
    }

    /// Copy the input's colours into the sending task's mailbox; the task converts them to
    /// HSBK, assigns rows to targets and sends. Python's `int(round(nan))` raised and
    /// failed the pull; a NaN anywhere in the input fails the pull here, before anything is
    /// handed over. While `enabled` is off nothing is read or sent. Allocates nothing in the
    /// steady state.
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        if !enabled(io)? {
            return Ok(());
        }
        let Some(frame) = io.read("color")? else {
            return Ok(());
        };
        let Some(matrix) = frame.payload().as_matrix() else {
            self.stats.reject("lifx_invalid_payload");
            return Ok(());
        };
        let Some(outbox) = self.outbox.as_mut() else {
            self.stats.reject("lifx_target_unresolved");
            let now = monotonic();
            if now - self.last_unresolved_log >= self.config.log_unresolved_interval_s {
                self.last_unresolved_log = now;
                // The node id as a field: the show thread's events are re-emitted elsewhere,
                // outside the node's span
                tracing::warn!(parent: &self.span, event = "lifx_target_unresolved",
                    node = %self.node_id, configured = self.endpoints.len(), active = 0);
                self.events.note("lifx_target_unresolved", "");
            }
            return Ok(());
        };
        self.stats.check_task()?;
        if matrix.data().iter().any(|v| v.is_nan()) {
            return Err(NodeError::new("cannot convert float NaN to integer"));
        }
        // Only the rows the outlet sends: one per target, or the first; it checks the
        // count the input had
        let rows = matrix.data().nrows();
        let keep = if rows == self.targets { rows } else { 1 };
        self.stats
            .hand_over(|| outbox.put(|slot| slot.fill_rows(matrix, keep)));
        Ok(())
    }

    async fn stop(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        // The runtime cancels the sending task, which closes the sockets
        self.outbox = None;
        let (frames_sent, frames_dropped) = self.stats();
        tracing::info!(parent: &ctx.span, event = "lifx_sink_stopped", frames_sent, frames_dropped);
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Whether the `enabled` input lets the sink send: it is not connected, or its frame is true.
fn enabled(io: &dyn PortIo) -> Result<bool, NodeError> {
    if !io.connected(ENABLED) {
        return Ok(true);
    }
    Ok(io
        .read(ENABLED)?
        .and_then(|frame| frame.payload().as_matrix())
        .is_some_and(|flag| is_true(flag.data())))
}

/// The sending task's side of a [`LifxSinkNode`]: its started clients.
struct LifxOutlet {
    clients: Vec<LifxLanClient>,
    /// Targets the capability check refused.
    gates: Gates,
    duration_ms: u32,
    log_interval_s: f64,
    stats: Arc<SinkStats>,
    span: tracing::Span,
    events: Arc<Events>,
}

/// `payload` as an HSBK colour (a plain matrix is read as sRGB).
pub(crate) fn to_hsbk(payload: &MatrixPayload) -> Result<MatrixPayload, rasl_color::ColorError> {
    rasl_color::coerce_color(&payload.clone().into())
        .and_then(|c| rasl_color::to_model(&c, &rasl_color::HSBK))
}

impl LifxOutlet {
    /// The input as HSBK, or `None` (logged) when it does not convert to 4 channels.
    fn hsbk_of(&self, raw: &RawMatrix) -> Option<MatrixPayload> {
        let Some(payload) = raw.payload() else {
            self.stats.met("lifx_invalid_payload");
            return None;
        };
        let hsbk = match to_hsbk(&payload) {
            Ok(hsbk) => hsbk,
            Err(e) => {
                self.stats.met("lifx_hsbk_convert_failed");
                tracing::error!(parent: &self.span, event = "lifx_hsbk_convert_failed",
                    source_model = ?rasl_color::payloads::model_of(&payload), payload_shape = ?payload.data().dim(), error = %e);
                self.events.note("lifx_hsbk_convert_failed", &e);
                return None;
            }
        };
        if hsbk.data().ncols() != 4 {
            self.stats.met("lifx_channel_mismatch");
            tracing::error!(parent: &self.span, event = "lifx_channel_mismatch", shape = ?hsbk.data().dim());
            return None;
        }
        Some(hsbk)
    }
}

#[async_trait::async_trait]
impl Outlet for LifxOutlet {
    type Item = RawMatrix;

    /// Convert to HSBK and send each target its row: one row per target, one row to all,
    /// or the first row to a single target. The frame counts as sent if every target that is
    /// not refused took its row. A send error is counted, and logged at most once per `log_unresolved_interval_s` per target, with the count since the last log: a
    /// connected socket to a closed port fails every other send, so a streak flag flaps.
    async fn send(&mut self, raw: &RawMatrix) {
        let Some(hsbk) = self.hsbk_of(raw) else {
            return;
        };
        let data = hsbk.data();
        let rows = raw.rows_seen();
        let count = self.clients.len();
        let fits = rows == count || rows == 1 || count == 1;
        if rows == 0 || !fits {
            self.stats.met("lifx_payload_light_mismatch");
            if rows != 0 {
                tracing::warn!(parent: &self.span, event = "lifx_payload_light_mismatch", rows, targets = count);
                self.events
                    .note("lifx_payload_light_mismatch", format!("{rows} {count}"));
            }
            return;
        }
        let mut tried = false;
        let mut failed = false;
        let Self {
            clients,
            gates,
            duration_ms,
            log_interval_s,
            span,
            events,
            stats,
            ..
        } = self;
        for (target, client) in clients.iter_mut().enumerate() {
            let row_index = if rows == count {
                target
            } else if rows == 1 || target == 0 {
                0
            } else {
                continue;
            };
            if gates.refused(target) {
                continue;
            }
            let row: Vec<f32> = data.row(row_index).to_vec();
            let Some([hue, saturation, brightness, kelvin]) = LifxSinkNode::row_to_lifx_color(&row)
            else {
                failed = true;
                stats.met("lifx_channel_mismatch");
                continue;
            };
            tried = true;
            let result = client.send_set_color(SetColor {
                hue,
                saturation,
                brightness,
                kelvin,
                duration_ms: *duration_ms,
            });
            if let Err(e) = result {
                failed = true;
                client.errors_since_log += 1;
                stats.met("lifx_send_failed");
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
        if !tried && !failed {
            // Every target is refused
            self.stats.met(check::REFUSED);
        } else if !failed {
            self.stats.sent_one();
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
