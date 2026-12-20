//! SeededRandom: a fixed set of random values, one per channel. A port of
//! `nodes/effects/seeded_random.py`.

use std::sync::Arc;

use ndarray::Array2;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError,
    NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext,
};
use rasl_signal::rng::Generator;
use rasl_signal::MATRIX;
use serde::Deserialize;

use crate::support::{check, header, node_accessors, parse, schema, stamp, NodeBase};

/// The distribution of the values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "lowercase")]
pub enum OutputType {
    /// 0..1.
    Phase,
    /// `min_speed`..`max_speed`.
    Speed,
    /// `min_value`..`max_value`.
    #[default]
    Uniform,
    /// 1 with probability `density`, else 0.
    Binary,
}

/// Settings of a SeededRandom node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeededRandomConfig {
    /// The source settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Output frame rate, or `None` to follow the engine's tick.
    #[serde(default)]
    #[schemars(description = "Output frame rate (e.g. '30', '30hz')")]
    pub fps: Option<rasl_graph::Fps>,
    /// Random seed.
    #[serde(default = "SeededRandomConfig::default_seed")]
    pub seed: u64,
    /// Number of output channels, 1 to 65536.
    #[serde(default = "SeededRandomConfig::default_channels")]
    pub output_channels: i64,
    /// `phase` (0..1), `speed` (min..max), `uniform` (0..1), `binary` (0/1).
    #[serde(default)]
    pub output_type: OutputType,
    /// Minimum value (for `uniform`), 0 to 1.
    #[serde(default)]
    pub min_value: f64,
    /// Maximum value (for `uniform`), 0 to 1.
    #[serde(default = "SeededRandomConfig::one")]
    pub max_value: f64,
    /// Minimum speed (for `speed`), at least 0.
    #[serde(default = "SeededRandomConfig::one")]
    pub min_speed: f64,
    /// Maximum speed (for `speed`), at least 0.
    #[serde(default = "SeededRandomConfig::three")]
    pub max_speed: f64,
    /// Probability of 1 (for `binary`), 0 to 1.
    #[serde(default = "SeededRandomConfig::tenth")]
    pub density: f64,
    /// Topic override.
    #[serde(default)]
    pub topic: Option<String>,
}

crate::support::with_base!(SeededRandomConfig);

impl SeededRandomConfig {
    fn default_seed() -> u64 {
        42
    }
    fn default_channels() -> i64 {
        512
    }
    fn one() -> f64 {
        1.0
    }
    fn three() -> f64 {
        3.0
    }
    fn tenth() -> f64 {
        0.1
    }

    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a setting out of its range.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::range("output_channels", c.output_channels as f64, 1.0, 65536.0)?;
        check::range("min_value", c.min_value, 0.0, 1.0)?;
        check::range("max_value", c.max_value, 0.0, 1.0)?;
        check::ge("min_speed", c.min_speed, 0.0)?;
        check::ge("max_speed", c.max_speed, 0.0)?;
        check::range("density", c.density, 0.0, 1.0)?;
        Ok(c)
    }
}

/// The values a SeededRandom node with these settings writes: numpy's
/// `Generator(PCG64(seed)).random(n, dtype=float32)`, scaled in float32 as numpy does.
pub fn seeded_values(config: &SeededRandomConfig) -> Vec<f32> {
    let n = config.output_channels as usize;
    let mut rng = Generator::new(u128::from(config.seed));
    let draws = rng.random_f32_n(n);
    let scaled = |lo: f64, hi: f64| -> Vec<f32> {
        let (lo, hi) = if hi < lo { (hi, lo) } else { (lo, hi) };
        // float32 array times a Python float: the float is cast to float32 first
        let span = (hi - lo) as f32;
        let lo = lo as f32;
        draws.iter().map(|&v| v * span + lo).collect()
    };
    match config.output_type {
        OutputType::Phase => draws,
        OutputType::Uniform => scaled(config.min_value, config.max_value),
        OutputType::Speed => scaled(config.min_speed, config.max_speed),
        OutputType::Binary => {
            let density = config.density as f32;
            draws
                .iter()
                .map(|&v| if v < density { 1.0 } else { 0.0 })
                .collect()
        }
    }
}

/// Source node that emits a fixed set of random values, one per channel: drawn from the
/// seed once, at construction, and written unchanged on every pull as a (channels, 1) matrix.
pub struct SeededRandomNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    /// The header of every frame it commits, kept so a pull allocates nothing.
    header: rasl_graph::FrameHeader,
    values: Arc<Array2<f32>>,
}

impl SeededRandomNode {
    /// A node with these settings.
    pub fn new(config: &SeededRandomConfig) -> Self {
        let n = config.output_channels as usize;
        let base = &config.base;
        let values = Array2::from_shape_vec((n, 1), seeded_values(config)).expect("n x 1");
        // The header shares this base's metadata, so the first pull frees nothing
        let node_base = NodeBase::new(base);
        let header = header(
            &node_base,
            &config
                .topic
                .clone()
                .unwrap_or_else(|| format!("seeded_random.{}", base.id))
                .into(),
            0.0,
            &MATRIX,
        );
        Self {
            base: node_base,
            inputs: PortSpecs::empty(),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&MATRIX)
                    .count(CountSpec::Fixed(n))
                    .components(1),
            )]),
            header,
            values: Arc::new(values),
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&SeededRandomConfig::parse(value)?)))
    }

    /// The values written on every pull.
    pub fn values(&self) -> &Array2<f32> {
        &self.values
    }
}

#[async_trait::async_trait]
impl Node for SeededRandomNode {
    node_accessors!();

    /// Pure: Values drawn once from a fixed seed.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::Pure
    }

    /// Copies the drawn values into the output's buffer (Python's `acquire`/`commit`).
    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let mut out = io.acquire("out", self.values.nrows())?.buf;
        out.assign(&*self.values);
        stamp(&mut self.header, &self.base, tick.wall_time);
        io.commit("out", &self.header)
    }
}

register_node!(NodeType::new(
    "SeededRandomNode",
    NodeKind::Source,
    SeededRandomNode::build,
    schema::<SeededRandomConfig>
)
.with_aliases(&["SeededRandom"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use serde_json::json;

    fn node(settings: serde_json::Value) -> SeededRandomNode {
        SeededRandomNode::new(&SeededRandomConfig::parse(&with_id("rand", settings)).unwrap())
    }

    fn values(settings: serde_json::Value) -> Vec<f32> {
        node(settings).values().iter().copied().collect()
    }

    #[test]
    fn test_same_seed_same_values() {
        let s = json!({"seed": 12345, "output_channels": 100, "output_type": "phase"});
        assert_eq!(values(s.clone()), values(s));
    }

    #[test]
    fn test_seeded_random_different_seed_different_values() {
        let a = values(json!({"seed": 12345, "output_channels": 100, "output_type": "phase"}));
        let b = values(json!({"seed": 54321, "output_channels": 100, "output_type": "phase"}));
        assert_ne!(a, b);
    }

    #[test]
    fn test_phase_output_range() {
        let v = values(json!({"seed": 11337, "output_channels": 1000, "output_type": "phase"}));
        assert!(v.iter().all(|&x| (0.0..=1.0).contains(&x)));
    }

    #[test]
    fn test_speed_output_range() {
        let v = values(
            json!({"seed": 11337, "output_channels": 1000, "output_type": "speed",
            "min_speed": 1.0, "max_speed": 3.0}),
        );
        assert!(v.iter().all(|&x| (1.0..=3.0).contains(&x)));
    }

    #[test]
    fn test_binary_output_values() {
        let v = values(
            json!({"seed": 11337, "output_channels": 1000, "output_type": "binary", "density": 0.5}),
        );
        assert!(v.iter().all(|&x| x == 0.0 || x == 1.0));
    }

    #[test]
    fn test_binary_density_approximate() {
        let v = values(
            json!({"seed": 11337, "output_channels": 10000, "output_type": "binary", "density": 0.6}),
        );
        let mean = v.iter().sum::<f32>() / v.len() as f32;
        assert!((mean - 0.6).abs() <= 0.05);
    }

    #[test]
    fn test_uniform_output_range() {
        let v = values(
            json!({"seed": 11337, "output_channels": 1000, "output_type": "uniform",
            "min_value": 0.2, "max_value": 0.8}),
        );
        assert!(v.iter().all(|&x| (0.2..=0.8).contains(&x)));
    }

    /// The values numpy draws for these settings (recorded from Python by
    /// fixtures/recorded.py, as float32 bits).
    #[test]
    fn matches_numpy_bit_for_bit() {
        let cases = [
            (
                json!({"output_type": "phase"}),
                [
                    0x3f32ffc1u32,
                    0x3e68cac4,
                    0x3f49e4c4,
                    0x3ea22e26,
                    0x3e5113bc,
                    0x3f4c2024,
                ],
            ),
            (
                json!({"output_type": "uniform", "min_value": 0.2, "max_value": 0.8}),
                [
                    0x3f1e9974, 0x3eac3cd4, 0x3f2c5610, 0x3ec7b54a, 0x3ea51f86, 0x3f2dace3,
                ],
            ),
            (
                json!({"output_type": "speed"}),
                [
                    0x40197fe0, 0x3fba32b1, 0x4024f262, 0x3fd11713, 0x3fb444ef, 0x40261012,
                ],
            ),
            (
                json!({"output_type": "binary", "density": 0.3}),
                [0x0, 0x3f800000, 0x0, 0x0, 0x3f800000, 0x0],
            ),
        ];
        for (mut settings, bits) in cases {
            settings.as_object_mut().unwrap().extend([
                ("seed".to_string(), json!(12345)),
                ("output_channels".to_string(), json!(6)),
            ]);
            let got: Vec<u32> = values(settings.clone())
                .iter()
                .map(|v| v.to_bits())
                .collect();
            assert_eq!(got, bits, "{settings}");
        }
    }

    #[test]
    fn writes_the_values_every_pull() {
        let mut n = node(json!({"output_channels": 3}));
        let mut io = rasl_graph::testing::TestIo::for_node(&n);
        rasl_graph::testing::pull(&mut n, &tick(0, 1.5, 0.0), &mut io).unwrap();
        let out = io.last("out").unwrap();
        assert_eq!(data(out).dim(), (3, 1));
        assert_eq!(out.topic(), "seeded_random.rand");
        assert_eq!(out.timestamp(), 1.5);
    }
}
