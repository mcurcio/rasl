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

impl GoveeLightNode {
    /// A node from its base and own settings (as [`GoveeLightConfig::parse`] gives them).
    pub fn new((base, config): (BaseNodeConfig, GoveeLightConfig)) -> Self {
        let port = InputPortSpec::new(TypeRef::from("color"))
            .count(CountSpec::Fixed(1))
            .describe("one colour of any model, converted to rgb: the whole light's colour");
        Self {
            base: NodeBase::new(&base),
            inputs: PortSpecs::new([(config.input_port.clone(), port)]),
            outputs: PortSpecs::default(),
            config,
            outbox: None,
            span: tracing::Span::none(),
            stats: Arc::default(),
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
    pub(crate) events: Arc<Events>,
}

impl RgbRow {
    pub(crate) fn new(span: tracing::Span, events: Arc<Events>) -> Self {
        Self {
            span,
            bad_row_count: None,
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
                tracing::error!(parent: &self.span, event = "govee_convert_failed", error = %e,
                    source_model = ?rasl_color::payloads::model_of(payload));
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

    /// Start the sending task. It looks the host up and opens the UDP socket itself
    /// ([`Resolver`]): a host that does not resolve or has no route never fails the start,
    /// so one dark light never stops the show (Python logged a failed discovery and went on).
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        self.span = ctx.span.clone();
        let client = GoveeLightClient::new(&self.config.host, self.config.port as u16);
        self.outbox = Some(spawn_outlet(
            ctx,
            RawMatrix::with_capacity(RAW_CAPACITY),
            &self.stats,
            GoveeOutlet {
                resolver: Resolver::new(&self.config.host, self.config.port as u16),
                client,
                host: self.config.host.clone(),
                port: self.config.port,
                failing: false,
                rgb: RgbRow::new(self.span.clone(), Arc::clone(&self.events)),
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
            self.stats.reject();
            return Ok(());
        };
        // One row is all a Govee light sends; the outlet checks the count it had
        outbox.put(|slot| slot.fill_rows(matrix, 1));
        self.stats.handed();
        Ok(())
    }

    /// Drop the mailbox; the runtime cancels the sending task, which closes the socket.
    async fn stop(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        self.outbox = None;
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
        let Some(payload) = raw.payload() else {
            tracing::error!(parent: &self.span, event = "govee_invalid_payload", reason = "unsupported_type");
            return;
        };
        let Some([r, g, b]) = self.rgb.rgb_row(&payload, raw.rows_seen()) else {
            return;
        };
        let lookup = self.resolver.lookup().await;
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
            return;
        };
        if lookup.changed || !self.client.is_started() {
            if let Err(e) = self.client.start_at(addr) {
                // drop the old socket too, so the next send reopens to the new address
                self.client.close();
                tracing::error!(parent: &self.span, event = "govee_socket_error", host = %self.host,
                    port = self.port, error = %e);
                return;
            }
        }
        let sent = match self
            .client
            .send_color(i64::from(r), i64::from(g), i64::from(b))
        {
            Ok(sent) => sent,
            Err(e) => {
                tracing::error!(parent: &self.span, event = "govee_send_failed", host = %self.host,
                    port = self.port, error = %e);
                return;
            }
        };
        let error = self.client.take_error();
        if error.is_some() || !sent {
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
