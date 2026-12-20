//! `HueColor`: summed hue-table rows as OKLab colours, by slot kind. A port of
//! `nodes/color/hue_color.py`.

use std::collections::BTreeMap;
use std::sync::Arc;

use ndarray::Array2;
use rasl_graph::{
    register_node, ConfigValue, InputCountError, InputPortSpec, InputSize, Node, NodeConfigError,
    NodeError, NodeKind, NodeType, OutputPortSpec, OutputSize, PortIo, PortSpecs, TickContext,
};
use rasl_signal::bins::{slot_kind, SlotKind, SLOTS_LAYOUT, SLOT_COLUMNS};
use rasl_signal::MATRIX;

use super::PlainConfig;
use crate::support::{header, matrix_of, node_accessors, parse, schema, stamp, NodeBase};
use rasl_color::hue_table::{slot_colors_into, COLUMNS};
use rasl_color::payloads::{default_encoding, tags};
use rasl_color::{Model, OKLAB};

/// Turns k summed hue-table rows into k OKLab colours, each by its slot's kind
/// (`hue_table.slot_colors`). No state, no settings of its own. Written on every pull once
/// both inputs have a frame, stamped with the newer of their timestamps.
pub struct HueColorNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    /// The sums in float64, the kinds and the colours: reused.
    sums: Array2<f64>,
    kinds: Vec<SlotKind>,
    colors: Array2<f64>,
    /// The header of every commit (OKLab, as `new_color` tags it), kept so a pull
    /// allocates nothing.
    header: rasl_graph::FrameHeader,
}

impl HueColorNode {
    /// A node with these settings.
    pub fn new(config: &PlainConfig) -> Self {
        let base = NodeBase::new(&config.base);
        let topic: Arc<str> = format!("hue_color.{}", config.base.id).into();
        let mut header = header(&base, &topic, 0.0, &OKLAB);
        header.tags = tags(Model::Oklab, default_encoding(&OKLAB));
        Self {
            base,
            sums: Array2::zeros((0, COLUMNS)),
            kinds: Vec::new(),
            colors: Array2::zeros((0, 3)),
            header,
            inputs: PortSpecs::new([
                (
                    "sums",
                    InputPortSpec::new(&MATRIX).components(COLUMNS).describe(
                        "k x 7: each slot's hue-table rows summed (n, peak, L, a, b, chroma, satw)",
                    ),
                ),
                (
                    "slots",
                    InputPortSpec::new(&MATRIX)
                        .components(SLOT_COLUMNS)
                        .describe(format!("The same k slots ({SLOTS_LAYOUT}); kind read only")),
                ),
            ]),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&OKLAB)
                    .count_of("sums")
                    .describe("k x 3 OKLab: each slot's colour"),
            )]),
        }
    }

    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&parse(config)?)))
    }
}

#[async_trait::async_trait]
impl Node for HueColorNode {
    node_accessors!();

    /// Pure: A function of this tick's inputs.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::Pure
    }

    /// `sums` and `slots` have one row count when both are known; `out` follows `sums`.
    fn output_counts(
        &self,
        inputs: &BTreeMap<String, InputSize>,
    ) -> Result<BTreeMap<String, OutputSize>, InputCountError> {
        let count = inputs.get("sums").and_then(|s| s.count);
        if let (Some(count), Some(slots)) = (count, inputs.get("slots").and_then(|s| s.count)) {
            if slots != count {
                return Err(InputCountError {
                    port: "slots".to_string(),
                    message: format!(
                        "HueColor {}: sums has {count} rows and slots {slots}; they are one row per slot",
                        self.base.id()
                    ),
                });
            }
        }
        Ok(BTreeMap::from([(
            "out".to_string(),
            OutputSize {
                count,
                components: Some(3),
            },
        )]))
    }

    /// Write each slot's colour; nothing before both inputs have a frame.
    ///
    /// # Errors
    /// `sums` not k x 7 or `slots` not k x 3 with the same k.
    #[allow(clippy::cast_possible_truncation)]
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let (Some(sums), Some(slots)) = (io.read("sums")?.cloned(), io.read("slots")?.cloned())
        else {
            return Ok(());
        };
        let id = self.base.id();
        let values = matrix_of(&sums, id)?.data();
        let kinds = matrix_of(&slots, id)?.data();
        if kinds.ncols() != SLOT_COLUMNS || kinds.nrows() != values.nrows() {
            return Err(NodeError::new(format!(
                "HueColor {id}: slots are k x {SLOT_COLUMNS} for k x {} sums, got ({}, {}) for ({}, {})",
                COLUMNS,
                kinds.nrows(),
                kinds.ncols(),
                values.nrows(),
                values.ncols()
            )));
        }
        self.kinds.clear();
        self.kinds.extend(
            kinds
                .rows()
                .into_iter()
                .map(|row| slot_kind(&[0, 1, 2].map(|c| f64::from(row[c])))),
        );
        if self.sums.dim() != values.dim() {
            self.sums = Array2::zeros(values.dim());
        }
        self.sums.zip_mut_with(values, |w, &v| *w = f64::from(v));
        if self.colors.nrows() != values.nrows() {
            self.colors = Array2::zeros((values.nrows(), 3));
        }
        slot_colors_into(self.sums.view(), &self.kinds, self.colors.view_mut())
            .map_err(|e| NodeError::wrap(format!("HueColor {id}: {e}"), e))?;
        stamp(
            &mut self.header,
            &self.base,
            sums.timestamp().max(slots.timestamp()),
        );
        let mut out = io.acquire_with("out", values.nrows(), Some(3))?.buf;
        out.zip_mut_with(&self.colors, |o, &v| *o = v as f32);
        io.commit("out", &self.header)
    }
}

register_node!(NodeType::new(
    "HueColorNode",
    NodeKind::Transform,
    HueColorNode::build,
    schema::<PlainConfig>
)
.with_aliases(&["HueColor"]));
