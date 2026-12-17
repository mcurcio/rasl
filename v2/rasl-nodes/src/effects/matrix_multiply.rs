//! MatrixMultiply: applies a fixed square matrix to every row. A port of
//! `nodes/effects/matrix_multiply.py`.

use ndarray::Array2;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputPortSpec, Node, NodeConfigError, NodeError,
    NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext,
};
use rasl_signal::MATRIX;
use serde::Deserialize;

use crate::support::{
    check, clone_payload_like, keeps_type, like, matrix_of, node_accessors, parse, schema, NodeBase,
};

/// Settings of a MatrixMultiply node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MatrixMultiplyConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Square transformation matrix (rows must match columns).
    pub matrix: Vec<Vec<f64>>,
}

crate::support::with_base!(MatrixMultiplyConfig);

impl MatrixMultiplyConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for an empty or non-square matrix, with Python's message.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::min_length("matrix", c.matrix.len(), 1)?;
        let size = c.matrix.len();
        for (idx, row) in c.matrix.iter().enumerate() {
            if row.len() != size {
                return Err(NodeConfigError::field(
                    "matrix",
                    format!(
                        "Value error, matrix row {idx} has {} columns, expected {size} (square matrix required)",
                        row.len()
                    ),
                ));
            }
        }
        Ok(c)
    }
}

/// Multiplies each row of the input by the matrix (`data @ matrix`, rows as row vectors) and
/// keeps the input's payload type.
pub struct MatrixMultiplyNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    matrix: Array2<f32>,
    /// The header of the frame each pull commits, kept so a pull allocates nothing.
    header: rasl_graph::FrameHeader,
}

impl MatrixMultiplyNode {
    /// A node with these settings.
    pub fn new(config: &MatrixMultiplyConfig) -> Self {
        let n = config.matrix.len();
        let flat: Vec<f32> = config.matrix.iter().flatten().map(|&v| v as f32).collect();
        Self {
            header: crate::support::blank_header(
                &NodeBase::new(&config.base),
                &rasl_signal::MATRIX,
            ),
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([("input", InputPortSpec::new(&MATRIX))]),
            outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX).same_as(&["input"]))]),
            matrix: Array2::from_shape_vec((n, n), flat).expect("square"),
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&MatrixMultiplyConfig::parse(value)?)))
    }
}

/// `data @ matrix` in float32, each sum accumulated in order with a separate multiply and
/// add, as OpenBLAS's plain SSE3 sgemm kernel does (the goldens pin `OPENBLAS_CORETYPE=Prescott`;
/// the FMA kernels a newer CPU picks round differently).
fn matmul(data: &Array2<f32>, matrix: &Array2<f32>) -> Array2<f32> {
    let (rows, n) = data.dim();
    let k = matrix.ncols();
    Array2::from_shape_fn((rows, k), |(r, j)| {
        (0..n).fold(0.0f32, |acc, i| acc + data[[r, i]] * matrix[[i, j]])
    })
}

#[async_trait::async_trait]
impl Node for MatrixMultiplyNode {
    node_accessors!();

    /// Pure: This tick's input times a fixed matrix.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::Pure
    }

    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read("input")?.cloned() else {
            return Ok(());
        };
        let payload = matrix_of(&frame, self.base.id())?;
        if payload.channels() != self.matrix.nrows() {
            return Err(NodeError::new(format!(
                "Configured matrix size {} but payload has {} channels",
                self.matrix.nrows(),
                payload.channels()
            )));
        }
        let k = self.matrix.ncols();
        if keeps_type(payload, k) {
            // Into the output's buffer: matmul's sums, in the same order
            like(&mut self.header, &frame, payload);
            let data = payload.data();
            let (rows, n) = data.dim();
            let mut out = io.acquire_with("out", rows, Some(k))?.buf;
            for r in 0..rows {
                for j in 0..k {
                    out[[r, j]] =
                        (0..n).fold(0.0f32, |acc, i| acc + data[[r, i]] * self.matrix[[i, j]]);
                }
            }
            return io.commit("out", &self.header);
        }
        let out = matmul(payload.data(), &self.matrix);
        io.write("out", frame.with_payload(clone_payload_like(payload, out)))
    }
}

register_node!(NodeType::new(
    "MatrixMultiplyNode",
    NodeKind::Transform,
    MatrixMultiplyNode::build,
    schema::<MatrixMultiplyConfig>
)
.with_aliases(&["MatrixMultiply"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use rasl_graph::testing::TestIo;
    use serde_json::json;

    fn run(
        matrix: serde_json::Value,
        input: rasl_signal::MatrixPayload,
    ) -> Result<rasl_signal::Frame, NodeError> {
        let mut node = MatrixMultiplyNode::new(
            &MatrixMultiplyConfig::parse(&with_id("mm", json!({ "matrix": matrix }))).unwrap(),
        );
        let mut io = TestIo::for_node(&node);
        io.set("input", frame(0.0, input));
        rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.0), &mut io)?;
        Ok(io.last("out").unwrap().clone())
    }

    #[test]
    fn test_matrix_multiply_applies_matrix() {
        let matrix = [
            [0.96409927, 0.02731212, 0.00858861],
            [0.00451189, 1.01313961, -0.01765150],
            [0.00899431, 0.01377757, 0.97722811],
        ];
        let out = run(json!(matrix), m(&[&[0.5, 0.2, 0.1]])).unwrap();
        for (j, got) in flat(&out).iter().enumerate() {
            let expected: f32 = [0.5f32, 0.2, 0.1]
                .iter()
                .enumerate()
                .map(|(i, v)| v * matrix[i][j] as f32)
                .sum();
            assert!((got - expected).abs() <= 1e-6, "{got} != {expected}");
        }
        assert_eq!(out.payload().payload_type(), &MATRIX);
    }

    #[test]
    fn test_matrix_multiply_channel_mismatch_raises() {
        let e = run(json!([[1.0, 0.0], [0.0, 1.0]]), m(&[&[0.1, 0.2, 0.3]])).unwrap_err();
        assert!(e.message.contains("payload has 3 channels"), "{e}");
    }

    #[test]
    fn a_matrix_must_be_square() {
        let e = MatrixMultiplyConfig::parse(&with_id("mm", json!({"matrix": [[1.0, 0.0]]})))
            .unwrap_err();
        assert!(
            e.message.contains("matrix row 0 has 2 columns, expected 1"),
            "{}",
            e.message
        );
        assert!(MatrixMultiplyConfig::parse(&with_id("mm", json!({"matrix": []}))).is_err());
    }
}
