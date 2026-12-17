//! SlotSum: a binned table's rows summed over slots. A port of `nodes/effects/slot_sum.py`.

use std::collections::BTreeMap;
use std::sync::Arc;

use ndarray::Array2;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputCountError, InputPortSpec, InputSize, Node,
    NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, OutputSize, PortIo, PortSpecs,
    TickContext,
};
use rasl_signal::bins::{slot_sums, Binning, SLOTS_LAYOUT, SLOT_COLUMNS};
use rasl_signal::{MatrixPayload, MATRIX};
use serde::Deserialize;

use crate::support::{check, matrix_of, node_accessors, parse, schema, NodeBase};

fn yes() -> bool {
    true
}

/// Settings of a SlotSum node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct SlotSumConfig {
    /// The base settings.
    #[serde(flatten)]
    pub base: BaseNodeConfig,
    /// Rows after the bins that are extra rows (picked one by one); 0 or more.
    #[serde(default)]
    pub extras: i64,
    /// Whether position 1 wraps to 0 (an angle, such as hue).
    #[serde(default = "yes")]
    pub circular: bool,
}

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
    topic: Arc<str>,
    extras: i64,
    circular: bool,
}

impl SlotSumNode {
    /// A node with these settings.
    pub fn new(config: &SlotSumConfig) -> Self {
        Self {
            base: NodeBase::new(&config.base),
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
            topic: format!("slot_sum.{}", config.base.id).into(),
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
                        self.base.id, self.extras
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
        let values = matrix_of(&table, &self.base.id)?.data().mapv(f64::from);
        let slot_rows = matrix_of(&slots, &self.base.id)?.data().mapv(f64::from);
        let fail = |e: rasl_signal::bins::BinsError| {
            NodeError::new(format!("SlotSum {}: {}", self.base.id, e.0))
        };
        let binning =
            Binning::from_rows(values.nrows() as i64, self.extras, self.circular).map_err(fail)?;
        let sums = slot_sums(values.view(), slot_rows.view(), &binning).map_err(fail)?;
        let stamp = table.timestamp().max(slots.timestamp());
        let out: Array2<f32> = sums.mapv(|v| v as f32);
        io.write(
            "sums",
            self.base.frame(&self.topic, stamp, MatrixPayload::new(out)),
        )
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
        node.pull(&tick(0, 0.0, 0.025), &mut io)?;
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
    fn test_shapes_the_plan_could_not_check_raise_at_run_time() {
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
}
