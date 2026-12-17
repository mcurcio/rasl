//! `HueStats`: a hue table's measurements, each on its own output. A port of
//! `nodes/color/hue_stats.py`.

use std::sync::Arc;

use ndarray::Array2;
use rasl_graph::{
    register_node, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError, NodeError,
    NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext,
};
use rasl_signal::{MatrixPayload, MATRIX};

use super::PlainConfig;
use crate::support::{node_accessors, parse, schema, MakeFrame, NodeBase};
use rasl_color::hue_table::{self as ht, DARK_PEAK, HUE_ROWS, HUE_TABLE, ROWS, TABLE_LAYOUT};

/// A 1 x 1 output of `MATRIX`.
fn scalar(description: &'static str) -> OutputPortSpec {
    OutputPortSpec::new(&MATRIX)
        .components(1)
        .count(CountSpec::Fixed(1))
        .describe(description)
}

/// `values` clipped to 0..`top` (no top: only 0), NaN kept, as a float32 column.
#[allow(clippy::cast_possible_truncation)]
fn column(values: &[f64], top: Option<f64>) -> MatrixPayload {
    let clipped = values.iter().map(|&v| {
        if v.is_nan() {
            return f32::NAN;
        }
        let v = v.max(0.0);
        (match top {
            Some(t) => v.min(t),
            None => v,
        }) as f32
    });
    MatrixPayload::new(
        Array2::from_shape_vec((values.len(), 1), clipped.collect()).expect("n values fit (n, 1)"),
    )
}

/// A hue table's 1 x 1 readings, in this node's output order, each with the top of its
/// range (`None`: no top).
pub fn readings(table: &MatrixPayload) -> [(&'static str, f64, Option<f64>); 6] {
    [
        ("brightness", ht::brightness(table), Some(1.0)),
        ("dark", ht::dark(table), Some(1.0)),
        ("neutral", ht::neutral(table), Some(1.0)),
        ("coloured", ht::coloured(table), Some(1.0)),
        ("dark_depth", ht::dark_depth(table), Some(DARK_PEAK)),
        ("saturation", ht::saturation(table), None),
    ]
}

/// Reads a hue table's measurements (`rasl_color::hue_table`): no formula of its own.
/// Every output is written on every pull once a table has come, stamped with its timestamp.
pub struct HueStatsNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    topic: Arc<str>,
}

impl HueStatsNode {
    /// A node with these settings.
    pub fn new(config: &PlainConfig) -> Self {
        Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([(
                "input",
                InputPortSpec::new(&HUE_TABLE)
                    .count(CountSpec::Fixed(ROWS))
                    .describe(format!(
                        "Hue table ({}). Reads n of every row, peak of rows 0-361, chroma and satw of rows 0-359",
                        TABLE_LAYOUT
                    )),
            )]),
            outputs: PortSpecs::new([
                ("brightness", scalar("1 x 1, 0..1: the lit cells' mean largest sRGB channel")),
                ("dark", scalar("1 x 1, 0..1: the dark part")),
                ("neutral", scalar("1 x 1, 0..1: the lit neutral part")),
                ("coloured", scalar("1 x 1, 0..1: the coloured part")),
                ("dark_depth", scalar("1 x 1, 0..0.11: the dark cells' mean largest sRGB channel")),
                (
                    "saturation",
                    scalar("1 x 1, >= 0 (no upper limit): the coloured cells' chroma-weighted mean chroma over lightness"),
                ),
                (
                    "hues",
                    OutputPortSpec::new(&MATRIX)
                        .components(1)
                        .count(CountSpec::Fixed(HUE_ROWS))
                        .describe("360 x 1, each 0..1: the coloured cells' chroma share per 1/360 turn of hue, summing to coloured"),
                ),
            ]),
            topic: format!("hue_stats.{}", config.base.id).into(),
        }
    }

    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&parse(config)?)))
    }
}

#[async_trait::async_trait]
impl Node for HueStatsNode {
    node_accessors!();

    /// Pure: Statistics of this tick's input.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::Pure
    }

    /// Write every measurement of the input's table; nothing before a table has come.
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read("input")? else {
            return Ok(());
        };
        let table = crate::support::matrix_of(frame, self.base.id())?.clone();
        let stamp = frame.timestamp();
        for (port, value, top) in readings(&table) {
            io.write(
                port,
                self.base.frame(&self.topic, stamp, column(&[value], top)),
            )?;
        }
        let hues = ht::hues(&table);
        io.write(
            "hues",
            self.base.frame(
                &self.topic,
                stamp,
                column(hues.as_slice().expect("contiguous"), Some(1.0)),
            ),
        )
    }
}

register_node!(NodeType::new(
    "HueStatsNode",
    NodeKind::Transform,
    HueStatsNode::build,
    schema::<PlainConfig>
)
.with_aliases(&["HueStats"]));
