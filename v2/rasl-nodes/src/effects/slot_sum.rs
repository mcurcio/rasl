//! SlotSum: a binned table's rows summed over slots. A port of `nodes/effects/slot_sum.py`.

use std::collections::BTreeMap;
use std::sync::Arc;

use ndarray::Array2;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputCountError, InputPortSpec, InputSize, Node,
    NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, OutputSize, PortIo, PortSpecs,
    TickContext,
};
use rasl_signal::bins::{slot_sums_into, Binning, SLOTS_LAYOUT, SLOT_COLUMNS};
use rasl_signal::MATRIX;
use serde::Deserialize;

use crate::support::{check, header, matrix_of, node_accessors, parse, schema, stamp, NodeBase};

fn yes() -> bool {
    true
}

/// Settings of a SlotSum node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SlotSumConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Rows after the bins that are extra rows (picked one by one); 0 or more.
    #[serde(default)]
    pub extras: i64,
    /// Whether position 1 wraps to 0 (an angle, such as hue).
    #[serde(default = "yes")]
    pub circular: bool,
}

crate::support::with_base!(SlotSumConfig);

impl SlotSumConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a negative `extras`.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::ge("extras", c.extras as f64, 0.0)?;
        Ok(c)
    }
}

/// Sums a binned table's rows over k slots, column by column (`bins::slot_sums`). No state.
/// `sums` row j is the sum of the table rows slot j names; zeros for an empty or malformed slot.
pub struct SlotSumNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    extras: i64,
    circular: bool,
    /// The sums in float64, then written as float32; reused.
    sums: Array2<f64>,
    /// The table rows of one slot; reused.
    rows: Vec<usize>,
    /// The header of every commit (a plain matrix), kept so a pull allocates nothing.
    header: rasl_graph::FrameHeader,
}

impl SlotSumNode {
    /// A node with these settings.
    pub fn new(config: &SlotSumConfig) -> Self {
        let base = NodeBase::new(&config.base);
        let topic: Arc<str> = format!("slot_sum.{}", config.base.id).into();
        let header = header(&base, &topic, 0.0, &MATRIX);
        Self {
            base,
            sums: Array2::zeros((0, 0)),
            rows: Vec::new(),
            header,
            inputs: PortSpecs::new([
                (
                    "table",
                    InputPortSpec::new(&MATRIX).describe(
                        "R x C binned table: rows 0..R - extras - 1 are bins over 0..1, the rest extra rows",
                    ),
                ),
                (
                    "slots",
                    InputPortSpec::new(&MATRIX)
                        .components(SLOT_COLUMNS)
                        .describe(format!("The slots ({SLOTS_LAYOUT})")),
                ),
            ]),
            outputs: PortSpecs::new([(
                "sums",
                OutputPortSpec::new(&MATRIX).describe(
                    "k x C: each slot's table rows summed column by column (zeros for none)",
                ),
            )]),
            extras: config.extras,
            circular: config.circular,
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&SlotSumConfig::parse(value)?)))
    }
}

#[async_trait::async_trait]
impl Node for SlotSumNode {
    node_accessors!();

    /// Pure: Sums this tick's input per slot.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::Pure
    }

    fn output_counts(
        &self,
        inputs: &BTreeMap<String, InputSize>,
    ) -> Result<BTreeMap<String, OutputSize>, InputCountError> {
        let table = inputs.get("table").copied();
        let slots = inputs.get("slots").copied();
        if let Some(rows) = table.and_then(|t| t.count) {
            if (rows as i64) - self.extras < 1 {
                return Err(InputCountError {
                    port: "table".to_string(),
                    message: format!(
                        "SlotSum {}: a table of {rows} rows with extras {} leaves no bin",
                        self.base.id(),
                        self.extras
                    ),
                });
            }
        }
        Ok(BTreeMap::from([(
            "sums".to_string(),
            OutputSize {
                count: slots.and_then(|s| s.count),
                components: table.and_then(|t| t.components),
            },
        )]))
    }

    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let (Some(table), Some(slots)) = (io.read("table")?.cloned(), io.read("slots")?.cloned())
        else {
            return Ok(());
        };
        let values = matrix_of(&table, self.base.id())?.data();
        let slot_rows = matrix_of(&slots, self.base.id())?.data();
        let fail = |e: rasl_signal::bins::BinsError| {
            NodeError::new(format!("SlotSum {}: {}", self.base.id(), e.0))
        };
        let binning =
            Binning::from_rows(values.nrows() as i64, self.extras, self.circular).map_err(fail)?;
        let shape = (slot_rows.nrows(), values.ncols());
        if self.sums.dim() != shape {
            self.sums = Array2::zeros(shape);
        }
        slot_sums_into(
            slot_rows.dim(),
            |j, c| f64::from(slot_rows[[j, c]]),
            values.dim(),
            |r, c| f64::from(values[[r, c]]),
            &binning,
            self.sums.view_mut(),
            &mut self.rows,
        )
        .map_err(fail)?;
        stamp(
            &mut self.header,
            &self.base,
            table.timestamp().max(slots.timestamp()),
        );
        let mut out = io.acquire_with("sums", shape.0, Some(shape.1))?.buf;
        out.zip_mut_with(&self.sums, |o, &v| *o = v as f32);
        io.commit("sums", &self.header)
    }
}

register_node!(NodeType::new(
    "SlotSumNode",
    NodeKind::Transform,
    SlotSumNode::build,
    schema::<SlotSumConfig>
)
.with_aliases(&["SlotSum"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use rasl_graph::testing::TestIo;
    use rasl_signal::MatrixPayload;
    use serde_json::json;

    const NAN: f32 = f32::NAN;

    fn sum(
        table: Array2<f32>,
        slots: &[&[f32]],
        settings: serde_json::Value,
    ) -> Result<rasl_signal::Frame, NodeError> {
        let mut config = json!({"extras": 2});
        config
            .as_object_mut()
            .unwrap()
            .extend(settings.as_object().unwrap().clone());
        let mut node = SlotSumNode::new(&SlotSumConfig::parse(&with_id("sums", config)).unwrap());
        let mut io = TestIo::for_node(&node);
        io.set("table", frame(1.0, MatrixPayload::new(table)));
        io.set("slots", frame(0.5, m(slots)));
        rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.025), &mut io)?;
        Ok(io.last("sums").unwrap().clone())
    }

    #[test]
    fn test_overlapping_slots_count_a_row_in_each() {
        let out = sum(
            Array2::ones((10, 2)),
            &[&[1.0, 2.5 / 8.0, 3.0 / 8.0], &[1.0, 3.5 / 8.0, 3.0 / 8.0]],
            json!({}),
        )
        .unwrap();
        assert_eq!(data(&out).column(0).to_vec(), [3.0, 3.0]);
        assert_eq!(out.timestamp(), 1.0);
    }

    #[test]
    fn test_linear_and_extras_settings_read_any_binned_table() {
        let table = Array2::from_shape_vec((9, 1), (0..9).map(|v| v as f32).collect()).unwrap();
        let out = sum(
            table.clone(),
            &[
                &[1.0, 0.5 / 8.0, 3.0 / 8.0],
                &[2.0, 0.0, NAN],
                &[2.0, 1.0, NAN],
            ],
            json!({"extras": 1, "circular": false}),
        )
        .unwrap();
        assert_eq!(flat(&out), [1.0, 8.0, 0.0]);
        let out = sum(
            table,
            &[&[1.0, 0.5 / 9.0, 3.0 / 9.0]],
            json!({"extras": 0, "circular": true}),
        )
        .unwrap();
        assert_eq!(flat(&out), [9.0]);
    }

    #[test]
    fn test_the_sums_are_k_by_the_tables_width_when_the_plan_is_built() {
        let node = SlotSumNode::new(
            &SlotSumConfig::parse(&with_id("sums", json!({"extras": 2}))).unwrap(),
        );
        let sizes = |t: (Option<usize>, Option<usize>), s: Option<usize>| {
            BTreeMap::from([
                (
                    "table".to_string(),
                    InputSize {
                        count: t.0,
                        components: t.1,
                    },
                ),
                (
                    "slots".to_string(),
                    InputSize {
                        count: s,
                        components: Some(3),
                    },
                ),
            ])
        };
        assert_eq!(
            node.output_counts(&sizes((Some(362), Some(7)), Some(4)))
                .unwrap()["sums"],
            InputSize {
                count: Some(4),
                components: Some(7)
            }
        );
        assert_eq!(
            node.output_counts(&sizes((None, None), None)).unwrap()["sums"],
            InputSize::default()
        );
    }

    #[test]
    fn test_a_table_with_no_bin_is_a_load_error_on_its_connection() {
        let node = SlotSumNode::new(
            &SlotSumConfig::parse(&with_id("sums", json!({"extras": 2}))).unwrap(),
        );
        let e = node
            .output_counts(&BTreeMap::from([
                (
                    "table".to_string(),
                    InputSize {
                        count: Some(2),
                        components: Some(7),
                    },
                ),
                (
                    "slots".to_string(),
                    InputSize {
                        count: Some(1),
                        components: Some(3),
                    },
                ),
            ]))
            .unwrap_err();
        assert_eq!(e.port, "table");
        assert!(e.message.contains("leaves no bin"));
    }

    #[test]
    fn test_slot_sum_shapes_the_plan_could_not_check_raise_at_run_time() {
        let e = sum(Array2::ones((10, 1)), &[&[1.0], &[1.0], &[1.0]], json!({})).unwrap_err();
        assert!(e.message.contains("SlotSum sums: slots are k x 3"), "{e}");
        let e = sum(Array2::ones((2, 1)), &[&[2.0, 0.0, NAN]], json!({})).unwrap_err();
        assert!(
            e.message.starts_with("SlotSum sums: ") && e.message.contains("leaves no bin"),
            "{e}"
        );
    }

    #[test]
    fn test_settings_have_their_ranges_and_no_update_config() {
        let c = SlotSumConfig::parse(&with_id("s", json!({}))).unwrap();
        assert_eq!((c.extras, c.circular), (0, true));
        assert!(SlotSumConfig::parse(&with_id("s", json!({"extras": -1}))).is_err());
    }

    /// The hue table of a plain N x 3 sRGB picture, read as the nodes read it.
    fn measure(picture: &[[f32; 3]]) -> MatrixPayload {
        use rasl_color::hue_table::{measure, read_cells};
        let rows = Array2::from_shape_vec((picture.len(), 3), picture.concat()).unwrap();
        let cells = read_cells(&rasl_signal::Payload::Matrix(MatrixPayload::new(rows))).unwrap();
        measure(&cells, 0.07).unwrap()
    }

    /// Each colour repeated its number of cells.
    fn cells(parts: &[([f32; 3], usize)]) -> Vec<[f32; 3]> {
        parts
            .iter()
            .flat_map(|&(c, n)| std::iter::repeat_n(c, n))
            .collect()
    }

    /// sRGB rows (clipped) of OKLCH colours at one lightness and chroma, one per hue in degrees.
    fn lch(lightness: f64, chroma: f64, hues: impl Iterator<Item = f64>) -> Vec<[f32; 3]> {
        let lab: Vec<f32> = hues
            .flat_map(|h| {
                let h = h.to_radians();
                [
                    lightness as f32,
                    (chroma * h.cos()) as f32,
                    (chroma * h.sin()) as f32,
                ]
            })
            .collect();
        let lab = Array2::from_shape_vec((lab.len() / 3, 3), lab).unwrap();
        let srgb = rasl_color::convert(
            lab.view(),
            rasl_color::Model::Oklab,
            rasl_color::Model::Srgb,
        )
        .unwrap();
        srgb.rows()
            .into_iter()
            .map(|r| {
                [
                    r[0].clamp(0.0, 1.0),
                    r[1].clamp(0.0, 1.0),
                    r[2].clamp(0.0, 1.0),
                ]
            })
            .collect()
    }

    #[test]
    fn test_each_slot_sums_its_window_or_its_extra_row_and_an_empty_or_malformed_slot_sums_zeros() {
        let mut picture = lch(0.75, 0.12, (0..360).map(|d| f64::from(d) + 0.5));
        picture.extend(cells(&[([0.5, 0.5, 0.5], 40), ([0.0, 0.0, 0.0], 20)]));
        let table = measure(&picture);
        let values = table.data().mapv(f64::from);
        let mut node = SlotSumNode::new(
            &SlotSumConfig::parse(&with_id("sums", json!({"extras": 2}))).unwrap(),
        );
        let mut io = TestIo::for_node(&node);
        io.set("table", frame(1.0, table.clone()));
        io.set(
            "slots",
            frame(
                0.5,
                m(&[
                    &[1.0, 100.5 / 360.0, 22.0 / 360.0],
                    &[2.0, 0.0, NAN],
                    &[2.0, 1.0, NAN],
                    &[0.0, NAN, NAN],
                    &[1.0, 29.0, 40.0],
                ]),
            ),
        );
        rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.025), &mut io).unwrap();
        let out = io.last("sums").unwrap();
        let p = out.payload().as_matrix().unwrap();
        assert!(std::ptr::eq(p.payload_type(), &MATRIX)); // a plain matrix: sums are no table
        let sums = p.data().mapv(f64::from);
        assert_eq!(sums.dim(), (5, 7));
        let close = |row: usize, want: ndarray::Array1<f64>| {
            for (g, w) in sums.row(row).iter().zip(want.iter()) {
                assert!(
                    (g - w).abs() <= 1e-6 * w.abs() + 1e-12,
                    "row {row}: {g} vs {w}"
                );
            }
        };
        close(
            0,
            values
                .slice(ndarray::s![89..111, ..])
                .sum_axis(ndarray::Axis(0)),
        ); // 22 bins round bin 100
        close(1, values.row(360).to_owned()); // the neutral row
        close(2, values.row(361).to_owned()); // the dark row
        assert!(sums.slice(ndarray::s![3.., ..]).iter().all(|&v| v == 0.0)); // empty, and an old degree literal
    }

    #[test]
    fn test_written_on_every_pull_once_both_have_a_frame_stamped_with_the_newer_and_recomputed() {
        const RED: [f32; 3] = [1.0, 0.0, 0.0];
        let mut node = SlotSumNode::new(
            &SlotSumConfig::parse(&with_id("sums", json!({"extras": 2}))).unwrap(),
        );
        let mut io = TestIo::for_node(&node);
        io.set("table", frame(2.0, measure(&cells(&[(RED, 10)]))));
        rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.025), &mut io).unwrap();
        assert!(io.last("sums").is_none()); // no slots yet
        io.set(
            "slots",
            frame(5.0, m(&[&[1.0, 29.5 / 360.0, 22.0 / 360.0]])),
        );
        for n in 1..4 {
            rasl_graph::testing::pull(&mut node, &tick(n, n as f64, 0.025), &mut io).unwrap();
            assert_eq!(io.last("sums").unwrap().timestamp(), 5.0); // the newer of the two
        }
        assert_eq!(io.written("sums").len(), 3); // written on every pull
        io.set(
            "table",
            frame(7.0, measure(&cells(&[(RED, 5), ([0.0, 0.0, 0.0], 5)]))),
        );
        rasl_graph::testing::pull(&mut node, &tick(4, 4.0, 0.025), &mut io).unwrap();
        let out = io.last("sums").unwrap();
        assert_eq!(out.timestamp(), 7.0);
        assert!((data(out)[[0, 0]] - 0.5).abs() <= 1e-6);
    }
}
