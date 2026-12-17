//! RandomMap: scatters the input's rows over the output at random, the same way on every
//! frame. A port of `nodes/effects/random_map.py`.

use ndarray::Axis;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputPortSpec, Node, NodeConfigError, NodeError,
    NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext,
};
use rasl_signal::rng::Generator;
use rasl_signal::MATRIX;
use serde::Deserialize;

use crate::support::{
    check, clone_payload_like, entropy_seed, keeps_type, like, matrix_of, node_accessors, parse,
    schema, NodeBase,
};

/// Settings of a RandomMap node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RandomMapConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Number of output rows, at least 1; defaults to the input's count.
    #[serde(default)]
    pub channel_count: Option<i64>,
    /// Random seed for a mapping that repeats from run to run.
    #[serde(default)]
    pub seed: Option<u64>,
}

crate::support::with_base!(RandomMapConfig);

impl RandomMapConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a `channel_count` below 1.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        if let Some(n) = c.channel_count {
            check::ge("channel_count", n as f64, 1.0)?;
        }
        Ok(c)
    }
}

/// Scatters the input's rows over the output at random, drawn once on the first frame and
/// kept: a permutation (each input row at most once) when the output has at most as many
/// rows as the input, else a draw with replacement.
pub struct RandomMapNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    channel_override: Option<usize>,
    input_count: Option<usize>,
    mapping: Option<Vec<usize>>,
    rng: Generator,
    seeded: bool,
    /// The header of the frame each pull commits, kept so a pull allocates nothing.
    header: rasl_graph::FrameHeader,
}

impl RandomMapNode {
    /// A node with these settings.
    pub fn new(config: &RandomMapConfig) -> Self {
        Self {
            header: crate::support::blank_header(
                &NodeBase::new(&config.base),
                &rasl_signal::MATRIX,
            ),
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([("input", InputPortSpec::new(&MATRIX))]),
            outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX).same_as(&["input"]))]),
            channel_override: config.channel_count.map(|n| n as usize),
            input_count: None,
            mapping: None,
            rng: Generator::new(config.seed.map_or_else(entropy_seed, u128::from)),
            seeded: config.seed.is_some(),
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&RandomMapConfig::parse(value)?)))
    }

    /// The input row each output row takes, once drawn.
    pub fn mapping(&self) -> Option<&[usize]> {
        self.mapping.as_deref()
    }

    fn ensure_mapping(&mut self, input_count: usize) -> Result<(), NodeError> {
        if self.mapping.is_some() {
            return Ok(());
        }
        let output_count = self.channel_override.unwrap_or(input_count);
        self.mapping = Some(if output_count <= input_count {
            self.rng
                .permutation(input_count)
                .into_iter()
                .take(output_count)
                .map(|i| i as usize)
                .collect()
        } else {
            self.rng
                .integers(0, input_count as i64, output_count)
                .map_err(|e| NodeError::new(format!("RandomMap {}: {}", self.base.id(), e.0)))?
                .into_iter()
                .map(|i| i as usize)
                .collect()
        });
        Ok(())
    }
}

#[async_trait::async_trait]
impl Node for RandomMapNode {
    node_accessors!();

    /// Pure with a `seed`: the mapping is drawn from it at the first pull. Without one it is
    /// drawn from entropy, so a fresh node draws another: Stateful.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        if self.seeded {
            rasl_graph::TimeModel::Pure
        } else {
            rasl_graph::TimeModel::Stateful
        }
    }

    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read("input")?.cloned() else {
            return Ok(());
        };
        let payload = matrix_of(&frame, self.base.id())?;
        let input_count = payload.count();
        if input_count == 0 {
            return Err(NodeError::new(
                "RandomMap requires payloads with at least one element",
            ));
        }
        match self.input_count {
            None => self.input_count = Some(input_count),
            Some(n) if n != input_count => {
                return Err(NodeError::new(format!(
                    "RandomMap input channel count changed from {n} to {input_count}"
                )))
            }
            Some(_) => {}
        }
        self.ensure_mapping(input_count)?;
        let mapping = self.mapping.as_ref().expect("drawn above");
        let data = payload.data();
        if keeps_type(payload, data.ncols()) {
            // data.select(Axis(0), mapping), into the output's buffer
            like(&mut self.header, &frame, payload);
            let mut out = io
                .acquire_with("out", mapping.len(), Some(data.ncols()))?
                .buf;
            for (mut row, &i) in out.rows_mut().into_iter().zip(mapping) {
                row.assign(&data.row(i));
            }
            return io.commit("out", &self.header);
        }
        let mapped = data.select(Axis(0), mapping);
        io.write(
            "out",
            frame.with_payload(clone_payload_like(payload, mapped)),
        )
    }
}

register_node!(NodeType::new(
    "RandomMapNode",
    NodeKind::Transform,
    RandomMapNode::build,
    schema::<RandomMapConfig>
)
.with_aliases(&["RandomMap"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use ndarray::Array2;
    use rasl_graph::testing::TestIo;
    use rasl_signal::MatrixPayload;
    use serde_json::json;

    fn node(settings: serde_json::Value) -> RandomMapNode {
        RandomMapNode::new(&RandomMapConfig::parse(&with_id("rm", settings)).unwrap())
    }

    fn run(
        node: &mut RandomMapNode,
        io: &mut TestIo,
        input: MatrixPayload,
    ) -> Result<rasl_signal::Frame, NodeError> {
        io.set("input", frame(0.0, input));
        rasl_graph::testing::pull(&mut *node, &tick(0, 0.0, 0.0), io)?;
        Ok(io.last("out").unwrap().clone())
    }

    fn mapping(input_count: usize, settings: serde_json::Value) -> Vec<usize> {
        let mut n = node(settings);
        let mut io = TestIo::for_node(&n);
        let rows: Vec<f32> = (0..input_count).map(|i| i as f32).collect();
        let out = run(&mut n, &mut io, col(&rows)).unwrap();
        flat(&out).iter().map(|&v| v as usize).collect()
    }

    #[test]
    fn test_random_map_preserves_mapping_between_frames() {
        let mut n = node(json!({"seed": 1234}));
        let mut io = TestIo::for_node(&n);
        run(&mut n, &mut io, col(&[1.0, 2.0, 3.0, 4.0])).unwrap();
        let map = n.mapping().unwrap().to_vec();
        let input2 = col(&[10.0, 20.0, 30.0, 40.0]);
        let out2 = run(&mut n, &mut io, input2.clone()).unwrap();
        assert_eq!(*data(&out2), input2.data().select(Axis(0), &map));
    }

    #[test]
    fn test_random_map_channel_override() {
        let mut n = node(json!({"channel_count": 2, "seed": 5}));
        let mut io = TestIo::for_node(&n);
        let input = m(&[&[0.0, 1.0], &[2.0, 3.0], &[4.0, 5.0], &[6.0, 7.0]]);
        let out = run(&mut n, &mut io, input.clone()).unwrap();
        assert_eq!(data(&out).dim(), (2, 2));
        assert_eq!(
            *data(&out),
            input.data().select(Axis(0), n.mapping().unwrap())
        );
        assert_eq!(n.mapping().unwrap(), [3, 1]); // numpy's draw (fixtures/recorded.py)
    }

    #[test]
    fn test_random_map_detects_input_channel_change() {
        let mut n = node(json!({}));
        let mut io = TestIo::for_node(&n);
        run(&mut n, &mut io, m(&[&[0.0, 1.0]])).unwrap();
        let e = run(&mut n, &mut io, m(&[&[0.0, 1.0], &[2.0, 3.0]])).unwrap_err();
        assert!(e.message.contains("input channel count changed"), "{e}");
    }

    #[test]
    fn test_random_map_shuffles_every_row_once_when_the_counts_match() {
        let picked = mapping(530, json!({"seed": 7}));
        let mut sorted = picked.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..530).collect::<Vec<_>>());
        assert_ne!(picked, (0..530).collect::<Vec<_>>());
        assert_eq!(mapping(530, json!({"seed": 7})), picked);
        assert_eq!(
            mapping(10, json!({"seed": 7})),
            [8, 0, 7, 1, 3, 6, 2, 4, 5, 9]
        ); // numpy's draw (fixtures/recorded.py)
    }

    #[test]
    fn test_random_map_with_fewer_outputs_uses_each_row_at_most_once() {
        for seed in 0..20 {
            let mut picked = mapping(10, json!({"channel_count": 9, "seed": seed}));
            picked.sort_unstable();
            picked.dedup();
            assert_eq!(picked.len(), 9);
        }
    }

    #[test]
    fn test_random_map_with_more_outputs_than_inputs_repeats_rows() {
        let picked = mapping(4, json!({"channel_count": 50, "seed": 3}));
        assert_eq!(picked.len(), 50);
        assert!(picked.iter().all(|&p| p < 4));
        assert_eq!(picked[..12], [3, 0, 0, 0, 0, 3, 3, 2, 0, 0, 1, 1]); // numpy's draw (fixtures/recorded.py)
    }

    #[test]
    fn test_random_map_keeps_band_proportions_exactly() {
        let mut n = node(json!({"seed": 11}));
        let mut io = TestIo::for_node(&n);
        let mut bands = vec![1.0f32; 300];
        bands.extend([2.0f32; 100]);
        let mut seen: Vec<Array2<f32>> = Vec::new();
        for _ in 0..3 {
            let out = run(&mut n, &mut io, col(&bands)).unwrap();
            let values = data(&out).clone();
            assert_eq!(values.iter().filter(|&&v| v == 1.0).count(), 300);
            assert_eq!(values.iter().filter(|&&v| v == 2.0).count(), 100);
            seen.push(values);
        }
        assert!(seen.iter().all(|s| *s == seen[0]));
    }
}
