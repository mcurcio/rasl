//! SelectColumns: chosen columns of a matrix, as a plain matrix. A port of
//! `nodes/effects/select_columns.py`.

use std::collections::BTreeMap;

use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputCountError, InputPortSpec, InputSize, Node,
    NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, OutputSize, PortIo, PortSpecs,
    TickContext,
};
use rasl_signal::MATRIX;
use serde::Deserialize;

use crate::support::{check, matrix_of, node_accessors, parse, plain, schema, NodeBase};

const OUT: &str = "R x len(columns): the chosen columns";

/// Settings of a SelectColumns node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SelectColumnsConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Column indices to take, in output order (0 is the first); at least one, each >= 0.
    pub columns: Vec<i64>,
}

crate::support::with_base!(SelectColumnsConfig);

impl SelectColumnsConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for no columns or a negative one.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::min_length("columns", c.columns.len(), 1)?;
        for (i, &col) in c.columns.iter().enumerate() {
            check::ge(&format!("columns.{i}"), col as f64, 0.0)?;
        }
        Ok(c)
    }
}

/// Takes chosen columns of every row, in the order given (numpy `take(axis=1)`). No state.
/// `out` is a plain matrix, R x len(`columns`).
pub struct SelectColumnsNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    columns: Vec<usize>,
    /// The header of the frame each pull commits, kept so a pull allocates nothing.
    header: rasl_graph::FrameHeader,
}

impl SelectColumnsNode {
    /// A node with these settings.
    pub fn new(config: &SelectColumnsConfig) -> Self {
        let columns: Vec<usize> = config.columns.iter().map(|&c| c as usize).collect();
        Self {
            header: crate::support::blank_header(
                &NodeBase::new(&config.base),
                &rasl_signal::MATRIX,
            ),
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([(
                "input",
                InputPortSpec::new(&MATRIX).describe("R x C matrix of any type"),
            )]),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&MATRIX)
                    .count_of("input")
                    .components(columns.len())
                    .describe(OUT),
            )]),
            columns,
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&SelectColumnsConfig::parse(value)?)))
    }

    fn max_column(&self) -> usize {
        self.columns.iter().copied().max().unwrap_or(0)
    }

    fn why(&self, width: usize) -> String {
        let list: Vec<String> = self.columns.iter().map(usize::to_string).collect();
        format!(
            "columns [{}] reach past the input's {width} columns (0..{})",
            list.join(", "),
            width as i64 - 1
        )
    }
}

#[async_trait::async_trait]
impl Node for SelectColumnsNode {
    node_accessors!();

    /// Pure: Picks columns of this tick's input.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::Pure
    }

    fn output_counts(
        &self,
        inputs: &BTreeMap<String, InputSize>,
    ) -> Result<BTreeMap<String, OutputSize>, InputCountError> {
        let size = inputs.get("input").copied();
        if let Some(width) = size.and_then(|s| s.components) {
            if self.max_column() >= width {
                return Err(InputCountError {
                    port: "input".to_string(),
                    message: format!("SelectColumns {}: {}", self.base.id(), self.why(width)),
                });
            }
        }
        Ok(BTreeMap::from([(
            "out".to_string(),
            OutputSize {
                count: size.and_then(|s| s.count),
                components: Some(self.columns.len()),
            },
        )]))
    }

    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read("input")?.cloned() else {
            return Ok(());
        };
        let data = matrix_of(&frame, self.base.id())?.data();
        if self.max_column() >= data.ncols() {
            return Err(NodeError::new(format!(
                "SelectColumns {}: {}",
                self.base.id(),
                self.why(data.ncols())
            )));
        }
        // data.select(Axis(1), columns), into the output's buffer: a plain matrix
        plain(&mut self.header, &frame);
        let mut out = io
            .acquire_with("out", data.nrows(), Some(self.columns.len()))?
            .buf;
        for (j, &c) in self.columns.iter().enumerate() {
            out.column_mut(j).assign(&data.column(c));
        }
        io.commit("out", &self.header)
    }
}

register_node!(NodeType::new(
    "SelectColumnsNode",
    NodeKind::Transform,
    SelectColumnsNode::build,
    schema::<SelectColumnsConfig>
)
.with_aliases(&["SelectColumns"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use ndarray::{Array2, Axis};
    use rasl_graph::testing::TestIo;
    use rasl_signal::MatrixPayload;
    use serde_json::json;

    fn node(columns: &[i64]) -> SelectColumnsNode {
        SelectColumnsNode::new(
            &SelectColumnsConfig::parse(&with_id("pick", json!({ "columns": columns }))).unwrap(),
        )
    }

    fn select(payload: MatrixPayload, columns: &[i64]) -> Result<rasl_signal::Frame, NodeError> {
        let mut node = node(columns);
        let mut io = TestIo::for_node(&node);
        io.set("input", frame(3.0, payload));
        rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.0), &mut io)?;
        Ok(io.last("out").unwrap().clone())
    }

    #[test]
    fn test_the_chosen_columns_in_order_repeats_allowed() {
        let data = Array2::from_shape_vec((3, 4), (0..12).map(|v| v as f32).collect()).unwrap();
        let out = select(MatrixPayload::new(data.clone()), &[3, 0, 0]).unwrap();
        assert_eq!(
            *crate::support::testing::data(&out),
            data.select(Axis(1), &[3, 0, 0])
        );
        assert_eq!(out.timestamp(), 3.0);
    }

    #[test]
    fn test_the_output_is_len_columns_wide_when_the_plan_is_built() {
        let node = node(&[0, 5]);
        let out = node.outputs().get("out").unwrap();
        assert_eq!(out.components, Some(2));
        assert!(out.same_as.is_empty());
        let counts = node
            .output_counts(&BTreeMap::from([(
                "input".to_string(),
                InputSize {
                    count: Some(362),
                    components: Some(7),
                },
            )]))
            .unwrap();
        assert_eq!(
            counts["out"],
            InputSize {
                count: Some(362),
                components: Some(2)
            }
        );
    }

    #[test]
    fn test_a_column_past_the_inputs_width_is_a_load_error_on_its_connection() {
        let e = node(&[0, 7])
            .output_counts(&BTreeMap::from([(
                "input".to_string(),
                InputSize {
                    count: Some(362),
                    components: Some(7),
                },
            )]))
            .unwrap_err();
        assert_eq!(e.port, "input");
        let e = node(&[3])
            .output_counts(&BTreeMap::from([(
                "input".to_string(),
                InputSize {
                    count: Some(1),
                    components: Some(3),
                },
            )]))
            .unwrap_err();
        assert!(
            e.message
                .contains("columns [3] reach past the input's 3 columns"),
            "{}",
            e.message
        );
    }

    #[test]
    fn test_a_column_past_a_width_known_only_at_run_time_raises() {
        let e = select(MatrixPayload::new(Array2::zeros((2, 2))), &[0, 3]).unwrap_err();
        assert!(
            e.message
                .contains("SelectColumns pick: columns [0, 3] reach past the input's 2 columns"),
            "{e}"
        );
    }

    #[test]
    fn test_columns_are_required_and_at_least_zero() {
        for bad in [json!({}), json!({"columns": []}), json!({"columns": [-1]})] {
            assert!(SelectColumnsConfig::parse(&with_id("pick", bad)).is_err());
        }
        assert!(matches!(
            reload(
                "SelectColumnsNode",
                &mut node(&[0]),
                &with_id("pick", json!({"columns": [0]})),
                &with_id("pick", json!({"columns": [1]}))
            ),
            Reloaded::Restart
        ));
    }
}
