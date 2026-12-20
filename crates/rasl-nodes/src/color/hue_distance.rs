//! `HueDistance`: how far apart two hue tables are. A port of `nodes/color/hue_distance.py`.

use std::sync::Arc;

use rasl_graph::{
    register_node, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError, NodeError,
    NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext,
};
use rasl_signal::MATRIX;

use super::PlainConfig;
use crate::support::{
    header, matrix_of, node_accessors, parse, schema, stamp as stamp_header, NodeBase,
};
use rasl_color::hue_table::{distance_with, DistanceScratch, HUE_TABLE, ROWS, TABLE_LAYOUT};

/// The distance between hue tables `a` and `b` (`hue_table.distance`), 1 x 1 and >= 0,
/// written on every pull once `a` has a frame, stamped with the newer of the two; 0 while
/// `b` has no frame (a feedback loop's warm-up).
pub struct HueDistanceNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    scratch: DistanceScratch,
    /// The header of every commit, kept so a pull allocates nothing.
    header: rasl_graph::FrameHeader,
}

impl HueDistanceNode {
    /// A node with these settings.
    pub fn new(config: &PlainConfig) -> Self {
        let table = |description: String| {
            InputPortSpec::new(&HUE_TABLE)
                .count(CountSpec::Fixed(ROWS))
                .describe(description)
        };
        let base = NodeBase::new(&config.base);
        let topic: Arc<str> = format!("hue_distance.{}", config.base.id).into();
        let header = header(&base, &topic, 0.0, &MATRIX);
        Self {
            base,
            scratch: DistanceScratch::default(),
            header,
            inputs: PortSpecs::new([
                (
                    "a",
                    table(format!(
                        "A hue table ({}). Reads n of every row and peak of rows 0-360",
                        TABLE_LAYOUT
                    )),
                ),
                (
                    "b",
                    table(format!(
                        "The other hue table, read as a is; 0 out while it has no frame ({})",
                        TABLE_LAYOUT
                    )),
                ),
            ]),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&MATRIX)
                    .components(1)
                    .count(CountSpec::Fixed(1))
                    .describe("1 x 1, >= 0: the distance; 0 for equal tables"),
            )]),
        }
    }

    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&parse(config)?)))
    }
}

#[async_trait::async_trait]
impl Node for HueDistanceNode {
    node_accessors!();

    /// Pure: A function of this tick's inputs.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::Pure
    }

    #[allow(clippy::cast_possible_truncation)]
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read("a")?.cloned() else {
            return Ok(());
        };
        let mut value = 0.0;
        let mut stamp = frame.timestamp();
        if let Some(other) = io.read("b")? {
            stamp = stamp.max(other.timestamp());
            value = distance_with(
                matrix_of(&frame, self.base.id())?,
                matrix_of(other, self.base.id())?,
                &mut self.scratch,
            );
        }
        stamp_header(&mut self.header, &self.base, stamp);
        io.acquire_with("out", 1, Some(1))?.buf[[0, 0]] = value as f32;
        io.commit("out", &self.header)
    }
}

register_node!(NodeType::new(
    "HueDistanceNode",
    NodeKind::Transform,
    HueDistanceNode::build,
    schema::<PlainConfig>
)
.with_aliases(&["HueDistance"]));
