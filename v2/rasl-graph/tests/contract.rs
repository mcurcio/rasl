//! The node contract end to end, on a small node written the way every ported node is:
//! a serde config with the Python field names, ports declared once, a sync `pull`, and
//! registration by the Python type name.

use std::any::Any;

use ndarray::Array2;
use rasl_graph::testing::{test_context, TestIo};
use rasl_graph::{
    get_node_type, register_node, BaseNodeConfig, ConfigValue, InputPortSpec, Node,
    NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext,
    UpdateOutcome, Wiring,
};
use rasl_signal::{Frame, MatrixPayload, Metadata, MATRIX};
use serde::Deserialize;

/// Multiplies every value by `gain`.
struct Gain {
    id: String,
    gain: f32,
    metadata: Metadata,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
}

#[derive(Deserialize)]
struct GainConfig {
    #[serde(flatten)]
    base: BaseNodeConfig,
    #[serde(default = "one")]
    gain: f32,
}

fn one() -> f32 {
    1.0
}

impl Gain {
    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        let config: GainConfig = rasl_graph::node::config::parse_config(config)?;
        Ok(Box::new(Gain {
            id: config.base.id,
            gain: config.gain,
            metadata: Metadata::new(),
            inputs: PortSpecs::new([("data", InputPortSpec::new(&MATRIX))]),
            outputs: PortSpecs::new([("data", OutputPortSpec::new(&MATRIX).same_as(&["data"]))]),
        }))
    }
}

#[async_trait::async_trait]
impl Node for Gain {
    fn id(&self) -> &str {
        &self.id
    }
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }
    fn metadata(&self) -> &Metadata {
        &self.metadata
    }
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read("data")?.cloned() else {
            return Ok(());
        };
        let matrix = frame
            .payload()
            .as_matrix()
            .ok_or_else(|| NodeError::new("not a matrix"))?;
        let mut out = matrix.clone();
        out.data_mut().mapv_inplace(|v| v * self.gain);
        io.write("data", frame.with_payload(out))
    }
    fn update_config(&mut self, config: &ConfigValue) -> UpdateOutcome {
        match rasl_graph::node::config::parse_config::<GainConfig>(config) {
            Ok(c) => {
                self.gain = c.gain;
                UpdateOutcome::Applied
            }
            Err(e) => UpdateOutcome::Invalid(e),
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

register_node!(NodeType::new(
    "TestGain",
    NodeKind::Transform,
    Gain::build,
    || serde_json::json!({"type": "object"})
)
.with_aliases(&["test_gain"]));

#[tokio::test]
async fn a_node_builds_from_the_registry_and_pulls() {
    let ty = get_node_type("test_gain").expect("registered by alias");
    assert_eq!(ty.name, "TestGain");
    let mut node = (ty.build)(&serde_json::json!({"id": "g", "gain": 2.0})).unwrap();
    assert_eq!(node.id(), "g");

    let ctx = test_context("g", Wiring::default());
    node.start(&ctx).await.unwrap();

    let mut io = TestIo::for_node(node.as_ref());
    let input = MatrixPayload::new(Array2::from_shape_vec((2, 1), vec![1.0, 0.25]).unwrap());
    io.set("data", Frame::new("t", 0.0, input));
    let tick = TickContext {
        tick: 0,
        t: 0.0,
        dt: 0.0,
        wall_time: 0.0,
    };
    node.pull(&tick, &mut io).unwrap();
    let out = io.last("data").unwrap().payload().as_matrix().unwrap();
    assert_eq!(out.flatten(), vec![2.0, 0.5]);

    assert!(matches!(
        node.update_config(&serde_json::json!({"id": "g", "gain": 3.0})),
        UpdateOutcome::Applied
    ));
    node.stop(&ctx).await.unwrap();
}

#[test]
fn a_bad_config_names_the_problem() {
    let ty = get_node_type("TestGain").unwrap();
    let error = (ty.build)(&serde_json::json!({"gain": 2.0})).err().unwrap();
    assert!(
        error.message.contains("missing field `id`"),
        "{}",
        error.message
    );
}

#[test]
fn reading_a_port_the_node_lacks_is_an_error_not_silence() {
    let ty = get_node_type("TestGain").unwrap();
    let node = (ty.build)(&serde_json::json!({"id": "g"})).unwrap();
    let mut io = TestIo::for_node(node.as_ref());
    assert!(io.read("dtaa").is_err());
    assert!(io
        .write(
            "nope",
            Frame::new("t", 0.0, MatrixPayload::new(Array2::zeros((1, 1))))
        )
        .is_err());
}

#[test]
fn an_output_carries_what_the_plan_says_and_nothing_by_default() {
    let ty = get_node_type("TestGain").unwrap();
    let node = (ty.build)(&serde_json::json!({"id": "g"})).unwrap();
    let mut io = TestIo::for_node(node.as_ref());
    assert!(io.carries("data").is_none());
    io.set_carries("data", &rasl_signal::LEVELS);
    assert!(std::ptr::eq(
        io.carries("data").unwrap(),
        &rasl_signal::LEVELS
    ));
}
