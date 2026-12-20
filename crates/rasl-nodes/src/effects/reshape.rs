//! Reshape: regroups a matrix's values into rows of a set width. A port of
//! `nodes/effects/reshape.py`.

use std::collections::BTreeMap;

use ndarray::Array2;
use rasl_graph::ports::spec::Keeps;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputCountError, InputPortSpec, InputSize, Node,
    NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, OutputSize, PortIo, PortSpecs,
    TickContext,
};
use rasl_signal::{MatrixPayload, PayloadType, MATRIX};
use serde::Deserialize;

use crate::support::{
    blank_header, check, like, matrix_of, node_accessors, parse, plain, schema, NodeBase,
};

/// Settings of a Reshape node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReshapeConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Values per output row; at least 1.
    pub components: i64,
}

crate::support::with_base!(ReshapeConfig);

impl ReshapeConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a missing `components` or one below 1.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::ge("components", c.components as f64, 1.0)?;
        Ok(c)
    }
}

/// Whether a carried type is a colour of a fixed model (Python: `carried.model_name is not None`).
fn is_model_colour(ty: &'static PayloadType) -> bool {
    ty.domain == "color" && ty.components.is_some()
}

/// Regroups a matrix's values row-major into rows of `components` values: nothing is
/// reordered, only regrouped. The output keeps the input's colour model when its width is
/// already `components`, else it is a plain matrix.
pub struct ReshapeNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    components: usize,
    /// The header of each commit, kept so a pull allocates nothing.
    header: rasl_graph::FrameHeader,
}

impl ReshapeNode {
    /// A node with these settings.
    pub fn new(config: &ReshapeConfig) -> Self {
        let components = config.components as usize;
        let mut input = InputPortSpec::new(&MATRIX);
        input.values_multiple_of = Some(components);
        let mut output = OutputPortSpec::new(&MATRIX)
            .same_as(&["input"])
            .components(components);
        output.keeps = Some(Keeps::Family("color".into()));
        let base = NodeBase::new(&config.base);
        Self {
            header: blank_header(&base, &MATRIX),
            base,
            inputs: PortSpecs::new([("input", input)]),
            outputs: PortSpecs::new([("output", output)]),
            components,
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&ReshapeConfig::parse(value)?)))
    }
}

#[async_trait::async_trait]
impl Node for ReshapeNode {
    node_accessors!();

    /// Pure: Reshapes this tick's input.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::Pure
    }

    fn output_counts(
        &self,
        inputs: &BTreeMap<String, InputSize>,
    ) -> Result<BTreeMap<String, OutputSize>, InputCountError> {
        let size = inputs.get("input").copied().unwrap_or_default();
        let Some(count) = size.count else {
            return Ok(BTreeMap::from([(
                "output".to_string(),
                OutputSize::default(),
            )]));
        };
        let Some(width) = size.components else {
            return Err(InputCountError {
                port: "input".to_string(),
                message: format!(
                    "Reshape needs the width of its input to count its output: {count} elements \
                     of an unknown number of values each"
                ),
            });
        };
        Ok(BTreeMap::from([(
            "output".to_string(),
            OutputSize {
                count: Some(count * width / self.components),
                components: Some(self.components),
            },
        )]))
    }

    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read("input")?.cloned() else {
            return Ok(());
        };
        let payload = matrix_of(&frame, self.base.id())?;
        let len = payload.data().len();
        if !len.is_multiple_of(self.components) {
            return Err(NodeError::new(format!(
                "Reshape {}: {} values is not a multiple of {} components",
                self.base.id(),
                len,
                self.components
            )));
        }
        let rows = len / self.components;
        // The plan's carried type; where the runtime does not know it, what same_as would carry
        let carried = io.carries("output").or_else(|| {
            let ty = payload.payload_type();
            (payload.channels() == self.components).then_some(ty)
        });
        let colour = carried.filter(|ty| is_model_colour(ty));
        if colour.is_some_and(|ty| ty.validate.is_some()) {
            // A type that checks its values: built whole, as Python does
            let values: Vec<f32> = payload.data().iter().copied().collect();
            let regrouped =
                Array2::from_shape_vec((rows, self.components), values).expect("a multiple");
            let out = MatrixPayload::of_type(
                colour.expect("checked"),
                regrouped,
                payload.tags().clone(),
            )?;
            return io.write("output", frame.with_payload(out));
        }
        // Regrouped row-major into the output's buffer
        match colour {
            Some(ty) => {
                like(&mut self.header, &frame, payload);
                self.header.payload_type = ty;
            }
            None => plain(&mut self.header, &frame),
        }
        let mut out = io.acquire_with("output", rows, Some(self.components))?.buf;
        for (slot, &v) in out.iter_mut().zip(payload.data().iter()) {
            *slot = v;
        }
        io.commit("output", &self.header)
    }
}

register_node!(NodeType::new(
    "ReshapeNode",
    NodeKind::Transform,
    ReshapeNode::build,
    schema::<ReshapeConfig>
)
.with_aliases(&["Reshape"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use rasl_graph::testing::TestIo;
    use rasl_signal::BOOL;
    use serde_json::json;

    fn node(components: i64) -> ReshapeNode {
        ReshapeNode::new(
            &ReshapeConfig::parse(&with_id("r", json!({ "components": components }))).unwrap(),
        )
    }

    fn pull(node: &mut ReshapeNode, input: MatrixPayload) -> Result<rasl_signal::Frame, NodeError> {
        let mut io = TestIo::for_node(node);
        io.set("input", frame(0.0, input));
        rasl_graph::testing::pull(&mut *node, &tick(0, 0.0, 0.0), &mut io)?;
        Ok(io.last("output").unwrap().clone())
    }

    #[test]
    fn test_the_ports_follow_components() {
        let node = node(3);
        assert_eq!(
            node.inputs().get("input").unwrap().values_multiple_of,
            Some(3)
        );
        assert_eq!(node.outputs().get("output").unwrap().components, Some(3));
    }

    #[test]
    fn test_six_values_into_three_components_are_two_rows() {
        let out = pull(&mut node(3), col(&[0.0, 1.0, 2.0, 3.0, 4.0, 5.0])).unwrap();
        assert_eq!(
            *data(&out),
            ndarray::arr2(&[[0.0, 1.0, 2.0], [3.0, 4.0, 5.0]])
        );
    }

    #[test]
    fn test_rows_are_read_row_major() {
        let out = pull(&mut node(1), m(&[&[1.0, 2.0, 3.0], &[4.0, 5.0, 6.0]])).unwrap();
        assert_eq!(flat(&out), vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    }

    #[test]
    fn test_seven_values_fail_at_pull() {
        let e = pull(&mut node(3), MatrixPayload::new(Array2::zeros((7, 1)))).unwrap_err();
        assert!(e.message.contains("7 values is not a multiple of 3"), "{e}");
    }

    #[test]
    fn test_reshape_no_frame_writes_nothing() {
        let mut node = node(3);
        let mut io = TestIo::for_node(&node);
        rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.0), &mut io).unwrap();
        assert!(io.last("output").is_none());
    }

    #[test]
    fn test_the_output_count_is_the_values_over_components() {
        let counts = node(3)
            .output_counts(&BTreeMap::from([(
                "input".to_string(),
                InputSize {
                    count: Some(12),
                    components: Some(1),
                },
            )]))
            .unwrap();
        assert_eq!(counts["output"].count, Some(4));
    }

    #[test]
    fn test_components_0_is_a_located_config_error() {
        let e = ReshapeConfig::parse(&with_id("rgb", json!({"components": 0}))).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("components"));
        assert_eq!(e.message, "Input should be greater than or equal to 1");
    }

    #[test]
    fn test_a_mask_reshaped_to_its_own_width_is_a_plain_matrix() {
        let mask = MatrixPayload::of_type(
            &BOOL,
            ndarray::arr2(&[[1.0, 0.0, 1.0], [0.0, 1.0, 0.0]]),
            Default::default(),
        )
        .unwrap();
        let out = pull(&mut node(3), mask).unwrap();
        assert_eq!(out.payload().payload_type(), &MATRIX);
    }
}
