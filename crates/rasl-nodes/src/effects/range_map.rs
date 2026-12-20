//! RangeMap: rescales each channel from a configured range to 0..1. A port of
//! `nodes/effects/range_map.py`.

use ndarray::Array2;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputPortSpec, Node, NodeConfigError, NodeError,
    NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext,
};
use rasl_signal::MATRIX;
use serde::Deserialize;

use crate::support::{
    check, clone_payload_like, keeps_type, like, matrix_of, node_accessors, np_maximum, np_minimum,
    parse, schema, NodeBase,
};

fn yes() -> bool {
    true
}

/// Settings of a RangeMap node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RangeMapConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Per-channel `[min, max]` source ranges.
    pub ranges: Vec<Vec<f64>>,
    /// Clamp inputs to the configured range before remapping.
    #[serde(default = "yes")]
    pub clamp: bool,
}

crate::support::with_base!(RangeMapConfig);

impl RangeMapConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for no ranges, a range that is not a pair, or one whose max is
    /// not above its min, with Python's messages.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::min_length("ranges", c.ranges.len(), 1)?;
        for (idx, pair) in c.ranges.iter().enumerate() {
            if pair.len() != 2 {
                return Err(NodeConfigError::field(
                    "ranges",
                    format!("Value error, ranges[{idx}] must contain exactly two values"),
                ));
            }
            let (low, high) = (pair[0], pair[1]);
            if high <= low {
                return Err(NodeConfigError::field(
                    "ranges",
                    format!("Value error, ranges[{idx}] max ({high:?}) must be greater than min ({low:?})"),
                ));
            }
        }
        Ok(c)
    }
}

/// Rescales component `c` from `[min[c], max[c]]` to 0..1, clamped first when `clamp` is
/// set. A payload of another width is regrouped into one column per range. The output
/// keeps the input's payload type.
pub struct RangeMapNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    mins: Vec<f32>,
    maxs: Vec<f32>,
    spans: Vec<f32>,
    clamp: bool,
    /// The header of the frame each pull commits, kept so a pull allocates nothing.
    header: rasl_graph::FrameHeader,
}

impl RangeMapNode {
    /// A node with these settings.
    pub fn new(config: &RangeMapConfig) -> Self {
        let mins: Vec<f32> = config.ranges.iter().map(|p| p[0] as f32).collect();
        let maxs: Vec<f32> = config.ranges.iter().map(|p| p[1] as f32).collect();
        let spans = maxs.iter().zip(&mins).map(|(h, l)| h - l).collect();
        Self {
            header: crate::support::blank_header(
                &NodeBase::new(&config.base),
                &rasl_signal::MATRIX,
            ),
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([("input", InputPortSpec::new(&MATRIX))]),
            outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX).same_as(&["input"]))]),
            mins,
            maxs,
            spans,
            clamp: config.clamp,
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&RangeMapConfig::parse(value)?)))
    }
}

#[async_trait::async_trait]
impl Node for RangeMapNode {
    node_accessors!();

    /// Pure: Maps this tick's input by fixed ranges.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::Pure
    }

    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read("input")?.cloned() else {
            return Ok(());
        };
        let payload = matrix_of(&frame, self.base.id())?;
        let k = self.mins.len();
        let data = payload.data();
        if data.ncols() == k && keeps_type(payload, k) {
            // Into the output's buffer: the payload's own type and shape
            like(&mut self.header, &frame, payload);
            let mut out = io.acquire_with("out", data.nrows(), Some(k))?.buf;
            for (mut row, src) in out.rows_mut().into_iter().zip(data.rows()) {
                for (c, (v, &x)) in row.iter_mut().zip(src.iter()).enumerate() {
                    let mut x = x;
                    if self.clamp {
                        x = np_minimum(np_maximum(x, self.mins[c]), self.maxs[c]);
                    }
                    *v = (x - self.mins[c]) / self.spans[c];
                }
            }
            return io.commit("out", &self.header);
        }
        let mut arr: Array2<f32> = if data.ncols() == k {
            data.clone()
        } else {
            if data.len() % k != 0 {
                return Err(NodeError::new(format!(
                    "Configured {k} ranges but payload has {} channels (total values {})",
                    data.ncols(),
                    data.len()
                )));
            }
            Array2::from_shape_vec((data.len() / k, k), data.iter().copied().collect())
                .expect("a multiple")
        };
        for mut row in arr.rows_mut() {
            for (c, v) in row.iter_mut().enumerate() {
                let mut x = *v;
                if self.clamp {
                    x = np_minimum(np_maximum(x, self.mins[c]), self.maxs[c]);
                }
                *v = (x - self.mins[c]) / self.spans[c];
            }
        }
        io.write("out", frame.with_payload(clone_payload_like(payload, arr)))
    }
}

register_node!(NodeType::new(
    "RangeMapNode",
    NodeKind::Transform,
    RangeMapNode::build,
    schema::<RangeMapConfig>
)
.with_aliases(&["RangeMap"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use rasl_graph::testing::TestIo;
    use serde_json::json;

    fn run(
        ranges: serde_json::Value,
        input: rasl_signal::MatrixPayload,
    ) -> Result<rasl_signal::Frame, NodeError> {
        let mut node = RangeMapNode::new(
            &RangeMapConfig::parse(&with_id("rm", json!({ "ranges": ranges, "clamp": true })))
                .unwrap(),
        );
        let mut io = TestIo::for_node(&node);
        io.set("input", frame(0.0, input));
        rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.0), &mut io)?;
        Ok(io.last("out").unwrap().clone())
    }

    #[test]
    fn test_range_map_remaps_each_channel() {
        let out = run(
            json!([[0.0, 1.0], [0.5, 1.5]]),
            m(&[&[0.0, 0.5], &[1.5, 2.0]]),
        )
        .unwrap();
        assert_eq!(*data(&out), ndarray::arr2(&[[0.0, 0.0], [1.0, 1.0]]));
        assert_eq!(out.payload().payload_type(), &MATRIX);
    }

    #[test]
    fn test_range_map_channel_mismatch_raises() {
        let e = run(json!([[0.0, 1.0], [0.0, 1.0]]), m(&[&[0.1, 0.2, 0.3]])).unwrap_err();
        assert!(e.message.contains("payload has 3 channels"), "{e}");
    }

    #[test]
    fn test_range_map_vector_data_grouped() {
        let input = col(&[0.5, 1.0, 2.0, 0.25, 0.5, 1.0]);
        let out = run(json!([[0.0, 1.0], [0.0, 2.0], [0.0, 4.0]]), input).unwrap();
        assert_eq!(
            *data(&out),
            ndarray::arr2(&[[0.5, 0.5, 0.5], [0.25, 0.25, 0.25]])
        );
    }

    #[test]
    fn a_range_must_rise() {
        let e = RangeMapConfig::parse(&with_id("rm", json!({"ranges": [[1.0, 1.0]]}))).unwrap_err();
        assert!(
            e.message
                .contains("ranges[0] max (1.0) must be greater than min (1.0)"),
            "{}",
            e.message
        );
    }
}
