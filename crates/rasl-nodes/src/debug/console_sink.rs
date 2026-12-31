//! `ConsoleSink`: logs the frames it reads. A port of `nodes/debug/console_sink.py`.

use rasl_graph::mailbox::{queue, Queue};
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, Counter, InputPortSpec, Node, NodeConfigError,
    NodeContext, NodeCount, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs,
    TickContext, Wiring,
};
use rasl_signal::{Frame, Payload, MATRIX};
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
pub struct ConsoleSinkNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    input_port: String,
    max_channels: i64,
    fps: f64,
    include_metadata: bool,
    label: String,
    offered: Counter,
    sent: Counter,
    skipped: Counter,
    log: Option<Queue<Logged>>,
}

impl std::fmt::Debug for ConsoleSinkNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsoleSinkNode")
            .field("id", &self.base.id())
            .field("label", &self.label)
            .field("frames", &self.offered.get())
            .field("dropped", &self.skipped.get())
            .finish_non_exhaustive()
    }
}

/// One frame for the logging task: what `pull` saw, handed over without formatting it.
struct Logged {
    frame: Frame,
    frame_count: u64,
    tick: u64,
    t: f64,
}

/// How many frames may wait for the logging task (several seconds at the 120 Hz limit).
const LOG_QUEUE: usize = 1024;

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
            max_channels: config.max_channels,
            fps: config.fps.hz(),
            include_metadata: config.include_metadata,
            label: config
                .label
                .clone()
                .unwrap_or_else(|| config.base.id.clone()),
            offered: Counter::default(),
            sent: Counter::default(),
            skipped: Counter::default(),
            log: None,
        })
    }

    /// Frames logged since start.
    pub fn frame_count(&self) -> u64 {
        self.offered.get()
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

    /// External: Writes to the console.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::External
    }

    fn pull_rate(&self, _wiring: &Wiring) -> Option<f64> {
        Some(self.fps)
    }

    /// Log the start, and start the I/O task that formats and logs each frame `pull` hands
    /// it, so the show thread neither formats nor writes (the real-time rule).
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        let span = ctx.span.clone();
        tracing::info!(
            parent: &span,
            event = "console_sink_started",
            label = %self.label,
            input_port = %self.input_port,
            max_channels = self.max_channels,
            fps = self.fps,
        );
        ctx.report(NodeCount::FramesOffered, &self.offered);
        ctx.report(NodeCount::FramesSent, &self.sent);
        ctx.report(NodeCount::FramesSkipped, &self.skipped);
        let sent = self.sent.clone();
        let (log, mut reader) = queue::<Logged>(LOG_QUEUE, ctx.bell());
        let label = self.label.clone();
        let include_metadata = self.include_metadata;
        ctx.start_background(async move {
            while let Some(logged) = reader.next().await {
                let frame = &logged.frame;
                let t = (logged.t * 1000.0).round() / 1000.0;
                let metadata = (include_metadata && !frame.metadata().is_empty())
                    .then(|| format!("{:?}", frame.metadata()));
                tracing::info!(
                    parent: &span,
                    event = "console_sink_frame",
                    label = %label,
                    frame_count = logged.frame_count,
                    tick = logged.tick,
                    t,
                    data = %shown(frame.payload()),
                    metadata = metadata.as_deref(),
                );
                sent.inc();
            }
        });
        self.log = Some(log);
        Ok(())
    }

    /// Hand the input's frame to the logging task: a clone of its shared data, no copy and
    /// no formatting. Until the task logs it, the queued frame keeps the upstream node's
    /// buffer, so that node's next acquire may allocate a fresh one (a debug sink's cost). A full queue drops the frame and counts it (`dropped_frames` at stop).
    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(log) = &mut self.log else {
            return Ok(());
        };
        let Some(frame) = io.read(&self.input_port)? else {
            return Ok(());
        };
        self.offered.inc();
        let logged = Logged {
            frame: frame.clone(),
            frame_count: self.offered.get(),
            tick: tick.tick,
            t: tick.t,
        };
        if log.put(logged).is_err() {
            self.skipped.inc();
        }
        Ok(())
    }

    async fn stop(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        tracing::info!(
            parent: &ctx.span,
            event = "console_sink_stopped",
            label = %self.label,
            total_frames = self.offered.get(),
            dropped_frames = self.skipped.get(),
        );
        self.log = None;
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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use rasl_graph::testing::{TestIo, UnsharedResources};
    use rasl_graph::{BackgroundTask, Wiring};
    use rasl_signal::MatrixPayload;

    use super::*;

    /// A context that keeps the node's background task for the test to run.
    fn context(task: &Arc<Mutex<Option<BackgroundTask>>>) -> NodeContext {
        let slot = Arc::clone(task);
        NodeContext::new(
            "sink",
            Arc::new(UnsharedResources::default()),
            Wiring::default(),
            move |t| *slot.lock().unwrap() = Some(t),
            |_| None,
        )
    }

    /// `pull` only hands frames over: past the queue's room it drops and counts them, and
    /// the logging task drains what it was given and ends once the sink stops.
    #[tokio::test]
    async fn pull_hands_frames_to_the_logging_task_and_counts_what_does_not_fit() {
        let config: ConsoleSinkConfig =
            crate::support::parse(&serde_json::json!({"id": "sink"})).unwrap();
        let mut node = ConsoleSinkNode::new(&config).unwrap();
        let task = Arc::new(Mutex::new(None));
        let ctx = context(&task);
        node.start(&ctx).await.unwrap();
        let mut io = TestIo::for_node(&node);
        io.set(
            "dmx",
            Frame::new("t", 0.0, MatrixPayload::new(ndarray::Array2::zeros((4, 1)))),
        );
        let pulls = LOG_QUEUE + 3;
        for tick in 0..pulls as u64 {
            let tick = crate::support::testing::tick(tick, 0.0, 0.0);
            node.pull(&tick, &mut io).unwrap();
        }
        assert_eq!(node.frame_count(), pulls as u64);
        assert_eq!(node.skipped.get(), 3);
        node.stop(&ctx).await.unwrap();
        let background = task
            .lock()
            .unwrap()
            .take()
            .expect("start spawned the logging task");
        tokio::time::timeout(std::time::Duration::from_secs(5), background)
            .await
            .expect("the task ends once the queue is drained and the sink has stopped");
    }
}
