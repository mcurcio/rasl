//! `HueHistogram`: one picture in, its hue table out. A port of
//! `nodes/color/hue_histogram.py`.

use std::sync::Arc;

use ndarray::Array2;
use rasl_graph::{
    register_node, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError, NodeError,
    NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext,
};

use super::accent::MinSaturationConfig;
use crate::support::{header, node_accessors, schema, NodeBase};
use rasl_color::hue_table::{
    measure_into, read_cells_of, CellScratch, Cells, COLUMNS, HUE_TABLE, ROWS, TABLE_LAYOUT,
};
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
    last_stamp: Option<f64>,
    /// Whether a table has been measured (one is written every pull from then on).
    measured: bool,
    /// The last table measured.
    table: Array2<f32>,
    cells: Cells,
    scratch: CellScratch,
    sums: Array2<f64>,
    /// The header of every commit (stamped with the input the table was measured from),
    /// kept so a pull allocates nothing.
    header: rasl_graph::FrameHeader,
}

impl HueHistogramNode {
    /// A node with these settings.
    pub fn new(config: &MinSaturationConfig) -> Self {
        let base = NodeBase::new(&config.base);
        let topic: Arc<str> = format!("hue_histogram.{}", config.base.id).into();
        let header = header(&base, &topic, 0.0, &HUE_TABLE);
        Self {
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
            last_stamp: None,
            measured: false,
            table: Array2::zeros((ROWS, COLUMNS)),
            cells: Cells::default(),
            scratch: CellScratch::default(),
            sums: Array2::zeros((ROWS, COLUMNS)),
            header,
            base,
        }
    }

    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&MinSaturationConfig::parse(config)?)))
    }
}

#[async_trait::async_trait]
impl Node for HueHistogramNode {
    node_accessors!();

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        let c = update
            .downcast::<MinSaturationConfig>()
            .expect("the reload check gives a MinSaturationConfig");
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
                read_cells_of(frame.payload(), &mut self.cells, &mut self.scratch)
                    .map_err(NodeError::from_error)?;
                if !self.cells.peak.is_empty() {
                    measure_into(
                        &self.cells,
                        self.min_saturation,
                        &mut self.sums,
                        self.table.view_mut(),
                    )
                    .map_err(NodeError::from_error)?;
                    self.measured = true;
                    self.header.timestamp = frame.timestamp();
                }
            }
        }
        if self.measured {
            io.acquire_with("out", ROWS, Some(COLUMNS))?
                .buf
                .assign(&self.table);
            io.commit("out", &self.header)?;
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
.with_aliases(&["HueHistogram"])
.with_update(crate::color::accent::update));
