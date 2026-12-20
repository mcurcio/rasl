//! `SineSource`: a test waveform pushed in the background. A port of
//! `nodes/debug/sine_source.py`.

use std::sync::Arc;

use ndarray::Array2;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError,
    NodeContext, NodeError, NodeKind, NodeType, OutputPortSpec, PortSpecs,
};
use rasl_signal::{Frame, MatrixPayload, MATRIX};
use rasl_units::Frequency;
use serde::Deserialize;

use crate::support::{check, node_accessors, schema, NodeBase};

/// A `SineSource` node's settings (Python's `SineSourceNode.Config`).
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SineSourceConfig {
    /// The settings every node has (read by [`crate::support::parse`]).
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Frames per second, 0.1hz..1000hz; 30 when not given. Python truncates it to whole hertz.
    #[serde(default)]
    #[schemars(description = "Output frame rate (e.g. '30', '30hz')")]
    pub fps: Option<Frequency>,
    /// Output channels, 1..65536.
    #[serde(default = "default_channels")]
    #[schemars(description = "Number of output channels", range(min = 1, max = 65536))]
    pub output_channels: i64,
    /// The sine's frequency in hertz, 0.001..100.
    #[serde(default = "one")]
    #[schemars(description = "Sine frequency in Hz", range(min = 0.001, max = 100.0))]
    pub frequency_hz: f64,
    /// The wave's amplitude, 0..1.
    #[serde(default = "half")]
    #[schemars(description = "Wave amplitude", range(min = 0.0, max = 1.0))]
    pub amplitude: f64,
    /// The wave's offset, 0..1.
    #[serde(default = "half")]
    #[schemars(description = "DC offset", range(min = 0.0, max = 1.0))]
    pub offset: f64,
    /// The frames' topic; `sine.<id>` when not given.
    #[serde(default)]
    #[schemars(description = "Optional topic override")]
    pub topic: Option<String>,
}

crate::support::with_base!(SineSourceConfig);

fn default_channels() -> i64 {
    512
}
fn one() -> f64 {
    1.0
}
fn half() -> f64 {
    0.5
}

impl SineSourceConfig {
    /// Python's field checks.
    ///
    /// # Errors
    /// [`NodeConfigError`] on the first field out of range.
    pub fn validate(&self) -> Result<(), NodeConfigError> {
        if let Some(fps) = self.fps {
            if !(0.1..=1000.0).contains(&fps.hz()) {
                return Err(NodeConfigError::field(
                    "fps",
                    format!("fps must be between 0.1hz and 1000hz (got {fps})"),
                ));
            }
        }
        check::range("output_channels", self.output_channels as f64, 1.0, 65536.0)?;
        check::range("frequency_hz", self.frequency_hz, 0.001, 100.0)?;
        check::range("amplitude", self.amplitude, 0.0, 1.0)?;
        check::range("offset", self.offset, 0.0, 1.0)
    }
}

/// What the background loop needs.
#[derive(Debug, Clone)]
struct Wave {
    channels: usize,
    frequency_hz: f64,
    amplitude: f64,
    offset: f64,
    fps: u32,
    topic: Arc<str>,
}

impl Wave {
    /// The frame at `t` seconds after the loop started, stamped `now`.
    fn frame(&self, t: f64, now: f64, metadata: &Arc<rasl_signal::Metadata>) -> Frame {
        let phase = 2.0 * std::f64::consts::PI * self.frequency_hz * t;
        let value = self.offset + self.amplitude * phase.sin();
        #[allow(clippy::cast_possible_truncation)]
        let level = (value as f32).clamp(0.0, 1.0);
        Frame::with_all(
            Arc::clone(&self.topic),
            now,
            MatrixPayload::new(Array2::from_elem((self.channels, 1), level)),
            Arc::clone(metadata),
        )
    }
}

/// Writes `offset + amplitude * sin(2 pi f t)`, clipped to 0..1, to every one of
/// `output_channels` rows of `dmx`, `fps` times a second, from a background task.
#[derive(Debug)]
pub struct SineSourceNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    wave: Wave,
}

impl SineSourceNode {
    /// A node from its settings.
    ///
    /// # Errors
    /// As [`SineSourceConfig::validate`].
    pub fn new(config: &SineSourceConfig) -> Result<Self, NodeConfigError> {
        config.validate()?;
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let channels = config.output_channels as usize;
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let fps = config.fps.map_or(30, |f| f.hz() as u32);
        Ok(Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::empty(),
            // The element count is fixed by config (rasl-00l)
            outputs: PortSpecs::new([(
                "dmx",
                OutputPortSpec::new(&MATRIX)
                    .count(CountSpec::Fixed(channels))
                    .components(1)
                    .pushed(),
            )]),
            wave: Wave {
                channels,
                frequency_hz: config.frequency_hz,
                amplitude: config.amplitude,
                offset: config.offset,
                fps,
                topic: config
                    .topic
                    .clone()
                    .unwrap_or_else(|| format!("sine.{}", config.base.id))
                    .into(),
            },
        })
    }

    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        let config: SineSourceConfig = crate::support::parse(config)?;
        Ok(Box::new(Self::new(&config)?))
    }
}

#[async_trait::async_trait]
impl Node for SineSourceNode {
    node_accessors!();

    /// External: Pushes from its own clock.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::External
    }

    fn has_pull(&self) -> bool {
        false
    }

    /// Start the I/O task that pushes a frame to `dmx` every `1 / fps` seconds. It builds each
    /// frame off the show thread and hands it over through the [`rasl_graph::Pusher`]
    /// (latest wins), so nothing here runs in the show thread's steady state.
    ///
    /// # Errors
    /// If the runtime gives no pusher for `dmx`, or `fps` truncates to 0 (Python divides by zero).
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        let pusher = ctx
            .pusher("dmx")
            .ok_or_else(|| NodeError::new("no pusher for the pushed output 'dmx'"))?;
        if self.wave.fps == 0 {
            return Err(NodeError::new("float division by zero"));
        }
        let wave = self.wave.clone();
        let metadata = Arc::clone(self.base.metadata_arc());
        ctx.start_background(async move {
            let interval = std::time::Duration::from_secs_f64(1.0 / f64::from(wave.fps));
            // The runtime's clock, as every frame stamp (contract: push sources stamp with
            // rasl_signal::monotonic(), the clock ctx.now() defaults to)
            let t0 = rasl_signal::monotonic();
            loop {
                let now = rasl_signal::monotonic();
                pusher.push(wave.frame(now - t0, now, &metadata));
                tokio::time::sleep(interval).await;
            }
        });
        Ok(())
    }
}

register_node!(NodeType::new(
    "SineSourceNode",
    NodeKind::Source,
    SineSourceNode::build,
    schema::<SineSourceConfig>
)
.with_aliases(&["SineSource"]));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wave_is_offset_plus_amplitude_sine_clipped() {
        let config: SineSourceConfig = crate::support::parse(
            &serde_json::json!({"id": "s", "output_channels": 4, "amplitude": 1.0}),
        )
        .unwrap();
        let node = SineSourceNode::new(&config).unwrap();
        let metadata = Arc::default();
        let at_quarter = node.wave.frame(0.25, 1.0, &metadata);
        let m = at_quarter.payload().as_matrix().unwrap();
        assert_eq!(m.data().dim(), (4, 1));
        assert_eq!(m.flatten(), vec![1.0; 4]); // 0.5 + 1.0 clipped
        assert_eq!(at_quarter.topic(), "sine.s");
        let at_zero = node.wave.frame(0.0, 1.0, &metadata);
        assert_eq!(at_zero.payload().as_matrix().unwrap().flatten()[0], 0.5);
    }

    #[test]
    fn the_schema_lists_base_and_own_settings() {
        let schema = crate::support::schema::<SineSourceConfig>();
        let props = schema["properties"].as_object().unwrap();
        for name in [
            "id",
            "metadata",
            "max_consecutive_errors",
            "fps",
            "output_channels",
            "topic",
        ] {
            assert!(props.contains_key(name), "{name} missing from {schema}");
        }
        assert_eq!(schema["required"], serde_json::json!(["id"]));
    }

    #[test]
    fn settings_out_of_range_are_refused() {
        let config: SineSourceConfig =
            crate::support::parse(&serde_json::json!({"id": "s", "amplitude": 2.0})).unwrap();
        let error = SineSourceNode::new(&config).unwrap_err();
        assert_eq!(error.field.as_deref(), Some("amplitude"));
    }
}
