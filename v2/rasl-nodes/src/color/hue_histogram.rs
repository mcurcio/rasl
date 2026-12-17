//! `HueHistogram`: one picture in, its hue table out. A port of
//! `nodes/color/hue_histogram.py`.

use std::sync::Arc;

use rasl_graph::{
    register_node, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError, NodeError,
    NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, UpdatePlan,
};
use rasl_signal::MatrixPayload;

use super::accent::MinSaturationConfig;
use crate::support::{node_accessors, schema, MakeFrame, NodeBase};
use rasl_color::hue_table::{measure, read_cells, HUE_TABLE, ROWS, TABLE_LAYOUT};
use rasl_color::COLOR;

/// Sums a picture's cells by hue into a hue table (`hue_table.measure`).
///
/// A new picture is one whose timestamp differs from the last seen. `out` is written on
/// every pull once a picture has come, stamped with that picture's timestamp; an empty
/// picture writes nothing new (the last table holds). A reload takes a new
/// `min_saturation` from the next picture on.
pub struct HueHistogramNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    min_saturation: f64,
    topic: Arc<str>,
    last_stamp: Option<f64>,
    table: Option<MatrixPayload>,
    stamp: f64,
}

impl HueHistogramNode {
    /// A node with these settings.
    pub fn new(config: &MinSaturationConfig) -> Self {
        Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([(
                "input",
                InputPortSpec::new(&COLOR).describe(
                    "The picture's cells, N x 3 of any model; a plain N x 3 matrix is taken as sRGB",
                ),
            )]),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&HUE_TABLE)
                    .count(CountSpec::Fixed(ROWS))
                    .describe(format!("The picture's hue table ({})", TABLE_LAYOUT)),
            )]),
            min_saturation: config.min_saturation,
            topic: format!("hue_histogram.{}", config.base.id).into(),
            last_stamp: None,
            table: None,
            stamp: 0.0,
        }
    }

    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&MinSaturationConfig::parse(config)?)))
    }
}

#[async_trait::async_trait]
impl Node for HueHistogramNode {
    node_accessors!();

    /// Taken in place: the table measured so far is kept.
    fn prepare_update(&self, config: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
        Ok(UpdatePlan::InPlace(Box::new(MinSaturationConfig::parse(
            config,
        )?)))
    }

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        let c = update
            .downcast::<MinSaturationConfig>()
            .expect("prepare_update gives a MinSaturationConfig");
        self.min_saturation = c.min_saturation;
    }

    /// On a new picture, measure it; then write its table.
    ///
    /// # Errors
    /// A plain matrix that is not N x 3.
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        if let Some(frame) = io.read("input")? {
            if Some(frame.timestamp()) != self.last_stamp {
                self.last_stamp = Some(frame.timestamp());
                let cells = read_cells(frame.payload()).map_err(NodeError::from_error)?;
                if !cells.peak.is_empty() {
                    self.table =
                        Some(measure(&cells, self.min_saturation).map_err(NodeError::from_error)?);
                    self.stamp = frame.timestamp();
                }
            }
        }
        if let Some(table) = &self.table {
            io.write(
                "out",
                self.base.frame(&self.topic, self.stamp, table.clone()),
            )?;
        }
        Ok(())
    }
}

/// Its settings' schema: Accent's, with HueHistogram's own description of `min_saturation`
/// (Python gives each node its own text).
fn settings_schema() -> serde_json::Value {
    let mut out = schema::<MinSaturationConfig>();
    out["properties"]["min_saturation"]["description"] = "OKLCH chroma over lightness under which a lit cell counts as neutral (grey, white, a faint tint); at least 0.02, above 8-bit grey noise".into();
    out
}

register_node!(NodeType::new(
    "HueHistogramNode",
    NodeKind::Transform,
    HueHistogramNode::build,
    settings_schema
)
.with_aliases(&["HueHistogram"]));
