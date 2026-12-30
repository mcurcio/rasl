//! [`GoveeLightNode`] (`GoveeLight`): sets a Govee light's colour each pull. A port of
//! `rasl/devices/govee/node.py` (PR 32).

use std::any::Any;
use std::sync::Arc;

use rasl_graph::node::config::{node_config_schema, parse_node_config};
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputPortSpec, Node, NodeBase,
    NodeConfigError, NodeContext, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs,
    TickContext, TypeRef, Wiring,
};
use rasl_signal::MatrixPayload;
use rasl_units::Frequency;
use serde::Deserialize;

use super::client::{GoveeLightClient, DEFAULT_GOVEE_PORT};
use super::razer::{self, MAX_SEGMENTS};
use super::scan;
use crate::check::{self, CheckMode, Gates};
use crate::common::{
    check_range, rounded_byte, spawn_outlet, Events, Outbox, Outlet, RawMatrix, Resolver, SinkStats,
};

/// `GoveeLight`'s own settings (Python's `GoveeLightNode.Config` less the base settings).
/// The schema's descriptions are Python's.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct GoveeLightConfig {
    /// The device's IPv4 address or host name.
    #[schemars(description = "Target Govee device IPv4/hostname")]
    pub host: String,
    /// The device's LAN control port.
    #[serde(default = "default_port")]
    #[schemars(
        range(min = 1, max = 65535),
        description = "Govee LAN UDP control port (default 4003)"
    )]
    pub port: i64,
    /// Pulls a second.
    #[serde(default = "default_fps")]
    #[schemars(description = "Pull rate (e.g. '30', '30hz', '30fps')")]
    pub fps: Frequency,
    /// The input port's name.
    #[serde(default = "default_input_port")]
    #[schemars(description = "Input ColorPayload port name")]
    pub input_port: String,
    /// Stream one colour per segment (Rust only, untested on hardware): the most rows the
    /// input may have, 1 to 255. Unset sends one colour for the whole light.
    #[serde(default)]
    #[schemars(
        range(min = 1, max = 255),
        description = "Per-segment colours (Rust only, untested on hardware): the most input rows, 1 to 255; row i lights zone i. Unset sends one colour for the whole light"
    )]
    pub segments: Option<i64>,
    /// With `segments`: ask the device to blend between the colours.
    #[serde(default)]
    #[schemars(description = "With segments: blend between the colours along the string")]
    pub gradient: bool,
    /// Ask the device its model at start (Rust only).
    #[serde(default)]
    #[schemars(
        description = "Capability check at start (Rust only): warn (default), refuse (stop sending if it fails) or off"
    )]
    pub check: CheckMode,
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
    /// The base settings and these from a config, checked.
    ///
    /// # Errors
    /// [`NodeConfigError`] for an unknown setting, a missing `host` or a `port` outside 1..65535.
    pub fn parse(value: &ConfigValue) -> Result<(BaseNodeConfig, Self), NodeConfigError> {
        let (base, config): (BaseNodeConfig, Self) = parse_node_config(value)?;
        check_range("port", config.port, 1, 65535)?;
        if let Some(n) = config.segments {
            check_range("segments", n, 1, MAX_SEGMENTS as i64)?;
        }
        if config.gradient && config.segments.is_none() {
            return Err(NodeConfigError::field(
                "gradient",
                "gradient needs segments (per-segment streaming)",
            ));
        }
        Ok((base, config))
    }
}

/// A pull-driven sink that sends one RGB colour per pull to a Govee light as `colorwc`.
///
/// Each pull copies the input's colour into a latest-wins mailbox. The node's sending task
/// converts it to rgb (a plain matrix is read as rgb), rounds each component of its one row
/// to a byte (clipped to 0..1 first) and sends one datagram, off the show thread. A frame
/// that is not exactly one row, does not convert, finds the socket buffer full, or meets a
/// socket error is dropped and counted. An unreachable device never fails the pull: the
/// first failed send logs `govee_send_failed`, the next good one `govee_send_recovered`.
///
/// With `segments` (Rust only, **untested on hardware**) it streams instead: the input
/// takes 1 to `segments` rows, sent with no resampling as one `razer` frame per pull
/// ([`super::razer`]). The device spreads the n colours it gets evenly along the string,
/// so row i lights zone i only when n is the device's own segment count: feed exactly that
/// many rows. Streaming starts with three enables half a second apart and sends one every
/// 10 s after; stop sends the disable. `gradient` asks the device to blend between the colours.
///
/// At start a background task runs the capability check ([`crate::check`], `check`
/// setting): a LAN scan ([`super::scan`]) for the device's SKU. No SKU's segments are
/// known yet ([`scan::any_known`]), so today the check does nothing for Govee.
pub struct GoveeLightNode {
    base: NodeBase,
    config: GoveeLightConfig,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    outbox: Option<Outbox<GoveeOutlet>>,
    span: tracing::Span,
    stats: Arc<SinkStats>,
    pub(crate) events: Arc<Events>,
}

/// The problems the sink counts, by their log events' names.
const PROBLEMS: [&str; 12] = [
    "govee_no_address",
    "govee_invalid_payload",
    "govee_convert_failed",
    "govee_channel_mismatch",
    "govee_row_count",
    "govee_resolve_failed",
    "govee_socket_error",
    "govee_send_failed",
    check::UNKNOWN,
    check::NO_ANSWER,
    check::FAILED,
    check::REFUSED,
];

impl GoveeLightNode {
    /// A node from its base and own settings (as [`GoveeLightConfig::parse`] gives them).
    pub fn new((base, config): (BaseNodeConfig, GoveeLightConfig)) -> Self {
        let port = match config.segments {
            None => InputPortSpec::new(TypeRef::from("color"))
                .count(CountSpec::Fixed(1))
                .describe("one colour of any model, converted to rgb: the whole light's colour"),
            Some(n) => InputPortSpec::new(TypeRef::from("color"))
                .count(CountSpec::Range {
                    min: 1,
                    max: Some(n as usize),
                })
                .describe("colours of any model, converted to rgb: row i lights zone i"),
        };
        Self {
            base: NodeBase::new(&base),
            inputs: PortSpecs::new([(config.input_port.clone(), port)]),
            outputs: PortSpecs::default(),
            config,
            outbox: None,
            span: tracing::Span::none(),
            stats: SinkStats::new(&PROBLEMS),
            events: Arc::default(),
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(GoveeLightConfig::parse(value)?)))
    }

    fn schema() -> serde_json::Value {
        node_config_schema::<GoveeLightConfig>()
    }

    /// Frames sent and frames dropped since the node was made.
    pub fn stats(&self) -> (u64, u64) {
        (self.stats.sent(), self.stats.dropped())
    }

    /// The node's counters, readable while it runs.
    pub fn sink_stats(&self) -> Arc<SinkStats> {
        Arc::clone(&self.stats)
    }
}

/// Converts and checks a Govee frame on the sending task.
pub(crate) struct RgbRow {
    span: tracing::Span,
    bad_row_count: Option<usize>,
    stats: Arc<SinkStats>,
    pub(crate) events: Arc<Events>,
}

impl RgbRow {
    pub(crate) fn new(span: tracing::Span, stats: Arc<SinkStats>, events: Arc<Events>) -> Self {
        Self {
            span,
            bad_row_count: None,
            stats,
            events,
        }
    }

    /// The payload's one row as rgb bytes, or `None` (logged) when it cannot be sent: when
    /// it does not convert, or the input had `rows` rows, not one.
    pub(crate) fn rgb_row(&mut self, payload: &MatrixPayload, rows: usize) -> Option<[u8; 3]> {
        let rgb = match rasl_color::coerce_color(&payload.clone().into())
            .and_then(|c| rasl_color::to_model(&c, &rasl_color::RGB))
        {
            Ok(rgb) => rgb,
            Err(e) => {
                self.stats.met("govee_convert_failed");
                tracing::error!(parent: &self.span, event = "govee_convert_failed", error = %e,
                    source_model = ?rasl_color::payloads::model_of(payload));
                self.events.note("govee_convert_failed", &e);
                return None;
            }
        };
        let data = rgb.data();
        if data.ncols() != 3 {
            self.stats.met("govee_channel_mismatch");
            tracing::error!(parent: &self.span, event = "govee_channel_mismatch", observed_shape = ?data.dim());
            self.events.note("govee_channel_mismatch", data.ncols());
            return None;
        }
        if rows != 1 {
            self.stats.met("govee_row_count");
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

    /// Every row of the payload as rgb bytes into `out`, one per segment; `false` (logged)
    /// when it does not convert or the input's `rows` were not all copied.
    pub(crate) fn rgb_rows(
        &mut self,
        payload: &MatrixPayload,
        rows: usize,
        out: &mut Vec<[u8; 3]>,
    ) -> bool {
        let rgb = match rasl_color::coerce_color(&payload.clone().into())
            .and_then(|c| rasl_color::to_model(&c, &rasl_color::RGB))
        {
            Ok(rgb) => rgb,
            Err(e) => {
                self.stats.met("govee_convert_failed");
                tracing::error!(parent: &self.span, event = "govee_convert_failed", error = %e,
                    source_model = ?rasl_color::payloads::model_of(payload));
                self.events.note("govee_convert_failed", &e);
                return false;
            }
        };
        let data = rgb.data();
        if data.ncols() != 3 || data.nrows() != rows || rows == 0 {
            self.stats.met("govee_row_count");
            if Some(rows) != self.bad_row_count {
                tracing::warn!(parent: &self.span, event = "govee_row_count", received = rows,
                    copied = data.nrows());
                self.events.note("govee_row_count", rows);
            }
            self.bad_row_count = Some(rows);
            return false;
        }
        self.bad_row_count = None;
        out.clear();
        out.extend(
            data.rows()
                .into_iter()
                .map(|r| [rounded_byte(r[0]), rounded_byte(r[1]), rounded_byte(r[2])]),
        );
        true
    }
}

#[async_trait::async_trait]
impl Node for GoveeLightNode {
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

    /// With `segments`, an input known at load to have more rows than that is refused
    /// there (too many colours turn the string dark). Without, nothing is checked here: a
    /// frame of more than one row is dropped as it always was.
    fn output_counts(
        &self,
        inputs: &std::collections::BTreeMap<String, rasl_graph::InputSize>,
    ) -> Result<
        std::collections::BTreeMap<String, rasl_graph::OutputSize>,
        rasl_graph::InputCountError,
    > {
        let port = &self.config.input_port;
        match (self.config.segments, inputs.get(port).and_then(|s| s.count)) {
            (Some(segments), Some(n)) if n > segments as usize => {
                Err(rasl_graph::InputCountError {
                    port: port.clone(),
                    message: format!(
                        "GoveeLight streams at most segments={segments} rows, got {n}"
                    ),
                })
            }
            _ => Ok(std::collections::BTreeMap::new()),
        }
    }

    /// Start the sending task. It looks the host up and opens the UDP socket itself
    /// ([`Resolver`]): a host that does not resolve or has no route never fails the start,
    /// so one dark light never stops the show (Python logged a failed discovery and went on).
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        self.span = ctx.span.clone();
        self.stats.report(ctx);
        let client = GoveeLightClient::new(&self.config.host, self.config.port as u16);
        let gates = Gates::new(1);
        // Never offline: a parity run sends nothing but what Python sent
        // Nor while no SKU's segments are known: the scan could only warn "unknown model"
        // (and takes port 4002, which other Govee software on the host listens on)
        if self.config.check == CheckMode::Refuse && !scan::any_known() {
            tracing::info!(
                parent: &self.span,
                "device_check_unavailable: no Govee model's segments are known yet, so `check refuse` checks nothing"
            );
        }
        if self.config.check != CheckMode::Off
            && crate::net::offline().is_none()
            && scan::any_known()
        {
            let (mode, span, gates) = (self.config.check, self.span.clone(), gates.clone());
            let (host, port) = (self.config.host.clone(), self.config.port as u16);
            let segments = self.config.segments.map(|n| n as usize);
            let stats = Arc::clone(&self.stats);
            ctx.start_background(async move {
                if let Ok(addr) = crate::common::resolve(&host, port).await {
                    let verdict = scan::check(addr, segments).await;
                    check::apply(
                        mode,
                        &span,
                        &format!("{host}:{port}"),
                        0,
                        &verdict,
                        &gates,
                        &stats,
                    );
                }
            });
        }
        let rows = self.config.segments.map_or(1, |n| n as usize);
        self.outbox = Some(spawn_outlet(
            ctx,
            RawMatrix::with_capacity(RAW_CAPACITY * rows),
            &self.stats,
            GoveeOutlet {
                gates,
                razer: self.config.segments.map(|_| Razer {
                    gradient: self.config.gradient,
                    enables_sent: 0,
                    next_enable: 0.0,
                    colors: Vec::with_capacity(rows),
                }),
                resolver: Resolver::new(&self.config.host, self.config.port as u16),
                client,
                host: self.config.host.clone(),
                port: self.config.port,
                failing: false,
                rgb: RgbRow::new(
                    self.span.clone(),
                    Arc::clone(&self.stats),
                    Arc::clone(&self.events),
                ),
                stats: Arc::clone(&self.stats),
                span: self.span.clone(),
                events: Arc::clone(&self.events),
            },
        ));
        tracing::info!(parent: &self.span, event = "govee_node_started", host = %self.config.host,
            port = self.config.port, fps = self.config.fps.hz());
        Ok(())
    }

    /// Copy the input's colour into the sending task's mailbox; the task converts, checks
    /// and sends it. Logs nothing and allocates nothing in the steady state; a frame that is
    /// not a matrix is only counted.
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(outbox) = self.outbox.as_mut() else {
            return Ok(());
        };
        self.stats.check_task()?;
        let Some(frame) = io.read(&self.config.input_port)? else {
            return Ok(());
        };
        let Some(matrix) = frame.payload().as_matrix() else {
            self.stats.reject("govee_invalid_payload");
            return Ok(());
        };
        // One row is all a Govee light sends, unless it streams segments; the outlet checks
        // the count it had
        let rows = self.config.segments.map_or(1, |n| n as usize);
        self.stats
            .hand_over(|| outbox.put(|slot| slot.fill_rows(matrix, rows)));
        Ok(())
    }

    /// Drop the mailbox; the runtime cancels the sending task, which closes the socket.
    async fn stop(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        self.outbox = None;
        if self.config.segments.is_some() && crate::net::offline().is_none() {
            // Hand the light back to its own effects
            // tokio resolves the host off this task's thread (no blocking lookup here)
            let to = (self.config.host.as_str(), self.config.port as u16);
            if let Ok(socket) = tokio::net::UdpSocket::bind("0.0.0.0:0").await {
                let _ = socket.send_to(&razer::encode_enable(false), to).await;
            }
        }
        let (frames_sent, frames_dropped) = self.stats();
        tracing::info!(parent: &ctx.span, event = "govee_node_stopped", host = %self.config.host,
            frames_sent, frames_dropped);
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The sending task's side of a [`GoveeLightNode`].
struct GoveeOutlet {
    /// Whether the capability check refused the device.
    gates: Gates,
    /// Per-segment streaming, when `segments` is set.
    razer: Option<Razer>,
    resolver: Resolver,
    /// Its socket opens on the first send with an address, and again when the address changes.
    client: GoveeLightClient,
    host: String,
    port: i64,
    failing: bool,
    rgb: RgbRow,
    stats: Arc<SinkStats>,
    span: tracing::Span,
    events: Arc<Events>,
}

/// The streaming state of a node with `segments`.
struct Razer {
    gradient: bool,
    /// Enables sent so far (three, half a second apart: one alone is sometimes ignored
    /// right after power-on), and when the next is due. After those, one every
    /// [`REENABLE_S`]: a device leaves streaming after about a minute without frames, a
    /// reboot or the Govee app taking over, and only an enable brings it back.
    enables_sent: u8,
    next_enable: f64,
    colors: Vec<[u8; 3]>,
}

/// How many enables a stream starts with, and how far apart.
const ENABLES: u8 = 3;
const ENABLE_INTERVAL_S: f64 = 0.5;
/// Seconds between the enables a stream keeps sending once started.
const REENABLE_S: f64 = 10.0;

/// Values a Govee mailbox slot holds without allocating: the one row it copies, of any
/// colour model's width.
const RAW_CAPACITY: usize = 16;

#[async_trait::async_trait]
impl Outlet for GoveeOutlet {
    type Item = RawMatrix;

    /// Convert the frame to one rgb row and send one `colorwc` datagram without waiting: a
    /// full buffer drops it. The first failure of a streak is logged, and the recovery
    /// after it.
    async fn send(&mut self, raw: &RawMatrix) {
        if self.gates.refused(0) {
            self.stats.met(check::REFUSED);
            return;
        }
        let Some(payload) = raw.payload() else {
            self.stats.met("govee_invalid_payload");
            tracing::error!(parent: &self.span, event = "govee_invalid_payload", reason = "unsupported_type");
            return;
        };
        let lookup = self.resolver.lookup().await;
        if lookup.failed {
            self.stats.met("govee_resolve_failed");
        }
        if let Some(e) = &lookup.error {
            // once per outage; the retries after it are quiet until it resolves again
            tracing::warn!(parent: &self.span, event = "govee_resolve_failed", host = %self.host,
                port = self.port, error = %e, have_address = lookup.addr.is_some());
            self.events.note("govee_resolve_failed", e.to_string());
        }
        if let Some(failures) = lookup.recovered_after {
            tracing::info!(parent: &self.span, event = "govee_resolve_recovered", host = %self.host,
                port = self.port, failed_lookups = failures);
        }
        let Some(addr) = lookup.addr else {
            self.stats.met("govee_no_address");
            return;
        };
        if lookup.changed || !self.client.is_started() {
            if let Err(e) = self.client.start_at(addr) {
                // drop the old socket too, so the next send reopens to the new address
                self.client.close();
                self.stats.met("govee_socket_error");
                tracing::error!(parent: &self.span, event = "govee_socket_error", host = %self.host,
                    port = self.port, error = %e);
                return;
            }
            if let Some(razer) = self.razer.as_mut() {
                // A new socket (or address) starts streaming over
                razer.enables_sent = 0;
                razer.next_enable = 0.0;
            }
        }
        let sent = if let Some(razer) = self.razer.as_mut() {
            let now = rasl_signal::monotonic();
            if now >= razer.next_enable {
                let _ = self.client.send_datagram(&razer::encode_enable(true));
                razer.enables_sent = razer.enables_sent.saturating_add(1);
                razer.next_enable = now
                    + if razer.enables_sent < ENABLES {
                        ENABLE_INTERVAL_S
                    } else {
                        REENABLE_S
                    };
            }
            if !self
                .rgb
                .rgb_rows(&payload, raw.rows_seen(), &mut razer.colors)
            {
                return;
            }
            self.client
                .send_datagram(&razer::encode_frame(&razer.colors, razer.gradient))
        } else {
            let Some([r, g, b]) = self.rgb.rgb_row(&payload, raw.rows_seen()) else {
                return;
            };
            self.client
                .send_color(i64::from(r), i64::from(g), i64::from(b))
        };
        let sent = match sent {
            Ok(sent) => sent,
            Err(e) => {
                self.stats.met("govee_send_failed");
                tracing::error!(parent: &self.span, event = "govee_send_failed", host = %self.host,
                    port = self.port, error = %e);
                return;
            }
        };
        let error = self.client.take_error();
        if error.is_some() || !sent {
            self.stats.met("govee_send_failed");
            if error.is_some() {
                self.resolver.send_failed();
            }
            if !self.failing {
                let error = error.map_or_else(|| "send buffer full".to_string(), |e| e.to_string());
                tracing::warn!(parent: &self.span, event = "govee_send_failed", host = %self.host,
                    port = self.port, error = %error);
                self.events.note("govee_send_failed", &error);
            }
            self.failing = true;
            return;
        }
        if self.failing {
            tracing::info!(parent: &self.span, event = "govee_send_recovered", host = %self.host,
                port = self.port);
            self.events.note("govee_send_recovered", "");
        }
        self.failing = false;
        self.stats.sent_one();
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
