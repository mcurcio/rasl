//! `ConsoleSink`: logs the frames it reads. A port of `nodes/debug/console_sink.py`.

use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputPortSpec, Node, NodeConfigError, NodeContext,
    NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, Wiring,
};
use rasl_signal::{Payload, MATRIX};
use rasl_units::Frequency;
use serde::Deserialize;

use crate::support::{check, node_accessors, schema, NodeBase};

/// A `ConsoleSink` node's settings (Python's `ConsoleSinkNode.Config`).
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConsoleSinkConfig {
    /// The settings every node has (read by [`crate::support::parse`]).
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// The input port's name.
    #[serde(default = "default_input_port")]
    #[schemars(description = "Input port name")]
    pub input_port: String,
    /// Channels to display, 1..512 (kept for the config's sake: Python never reads it).
    #[serde(default = "default_max_channels")]
    #[schemars(description = "Max channels to display", range(min = 1, max = 512))]
    pub max_channels: i64,
    /// Display as 0-255 bytes (kept for the config's sake: Python never reads it).
    #[serde(default = "yes")]
    #[schemars(description = "Display as 0-255 bytes instead of 0.0-1.0")]
    pub as_bytes: bool,
    /// The rate the sink drives the scheduler at, 1hz..120hz.
    #[serde(default = "default_fps")]
    #[schemars(description = "Frame rate to drive scheduler (e.g. '30', '30hz')")]
    pub fps: Frequency,
    /// Include the frame's metadata in the log.
    #[serde(default = "yes")]
    #[schemars(description = "Include frame metadata in log")]
    pub include_metadata: bool,
    /// A label for the log lines; the node's id when not given.
    #[serde(default)]
    #[schemars(description = "Optional label for log output")]
    pub label: Option<String>,
}

crate::support::with_base!(ConsoleSinkConfig);

fn default_input_port() -> String {
    "dmx".to_string()
}
fn default_max_channels() -> i64 {
    16
}
fn yes() -> bool {
    true
}
fn default_fps() -> Frequency {
    Frequency::from_hz(30.0).expect("30hz is a frequency")
}

impl ConsoleSinkConfig {
    /// Python's field checks.
    ///
    /// # Errors
    /// [`NodeConfigError`] on the first field out of range.
    pub fn validate(&self) -> Result<(), NodeConfigError> {
        check::range("max_channels", self.max_channels as f64, 1.0, 512.0)?;
        if !(1.0..=120.0).contains(&self.fps.hz()) {
            return Err(NodeConfigError::field(
                "fps",
                format!("fps must be between 1hz and 120hz (got {})", self.fps),
            ));
        }
        Ok(())
    }
}

/// Logs each frame its one input reads, at `fps`, which it drives the scheduler at.
#[derive(Debug)]
pub struct ConsoleSinkNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    input_port: String,
    fps: f64,
    include_metadata: bool,
    label: String,
    counter: u64,
    span: Option<tracing::Span>,
}

impl ConsoleSinkNode {
    /// A node from its settings.
    ///
    /// # Errors
    /// As [`ConsoleSinkConfig::validate`].
    pub fn new(config: &ConsoleSinkConfig) -> Result<Self, NodeConfigError> {
        config.validate()?;
        Ok(Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([(config.input_port.clone(), InputPortSpec::new(&MATRIX))]),
            outputs: PortSpecs::empty(),
            input_port: config.input_port.clone(),
            fps: config.fps.hz(),
            include_metadata: config.include_metadata,
            label: config
                .label
                .clone()
                .unwrap_or_else(|| config.base.id.clone()),
            counter: 0,
            span: None,
        })
    }

    /// Frames logged since start.
    pub fn frame_count(&self) -> u64 {
        self.counter
    }

    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        let config: ConsoleSinkConfig = crate::support::parse(config)?;
        Ok(Box::new(Self::new(&config)?))
    }
}

/// A payload as the log shows it.
fn shown(payload: &Payload) -> String {
    match payload {
        Payload::Matrix(m) => m.repr(),
        Payload::Counter(c) => format!("{c:?}"),
    }
}

#[async_trait::async_trait]
impl Node for ConsoleSinkNode {
    node_accessors!();

    fn pull_rate(&self, _wiring: &Wiring) -> Option<f64> {
        Some(self.fps)
    }

    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        let span = ctx.span.clone();
        tracing::info!(
            parent: &span,
            event = "console_sink_started",
            label = %self.label,
            input_port = %self.input_port,
            fps = self.fps,
        );
        self.span = Some(span);
        Ok(())
    }

    /// Log the input's frame; nothing before start or while the input has none.
    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(span) = &self.span else {
            return Ok(());
        };
        let Some(frame) = io.read(&self.input_port)? else {
            return Ok(());
        };
        self.counter += 1;
        let t = (tick.t * 1000.0).round() / 1000.0;
        let metadata = (self.include_metadata && !frame.metadata().is_empty())
            .then(|| format!("{:?}", frame.metadata()));
        tracing::info!(
            parent: span,
            event = "console_sink_frame",
            label = %self.label,
            frame_count = self.counter,
            tick = tick.tick,
            t,
            data = %shown(frame.payload()),
            metadata = metadata.as_deref(),
        );
        Ok(())
    }

    async fn stop(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        tracing::info!(
            parent: &ctx.span,
            event = "console_sink_stopped",
            label = %self.label,
            total_frames = self.counter,
        );
        Ok(())
    }
}

register_node!(NodeType::new(
    "ConsoleSinkNode",
    NodeKind::Sink,
    ConsoleSinkNode::build,
    schema::<ConsoleSinkConfig>
)
.with_aliases(&["ConsoleSink"]));
