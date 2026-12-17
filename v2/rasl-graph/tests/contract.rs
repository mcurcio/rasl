//! The node contract end to end, on a small node written the way every ported node is:
//! a serde config with the Python field names, ports declared once, a sync `pull`, and
//! registration by the Python type name.

use std::any::Any;

use ndarray::Array2;
use rasl_graph::testing::{test_context, TestIo};
use rasl_graph::{
    get_node_type, register_node, update_node, BaseNodeConfig, ConfigValue, InputPortSpec, Node,
    NodeBase, NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs,
    TickContext, UpdateOutcome, Wiring,
};
use std::sync::Arc;

use rasl_signal::{Frame, MatrixPayload, MetaValue, MATRIX};
use serde::Deserialize;

/// Multiplies every value by `gain`.
struct Gain {
    base: NodeBase,
    gain: f32,
    // Fixed when the graph is built (Python's `restart_on_change`): a change restarts the node.
    width: usize,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
}

#[derive(Deserialize)]
struct GainConfig {
    #[serde(flatten)]
    base: BaseNodeConfig,
    #[serde(default = "one")]
    gain: f32,
    #[serde(default)]
    width: usize,
}

fn one() -> f32 {
    1.0
}

impl Gain {
    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        let config: GainConfig = rasl_graph::node::config::parse_config(config)?;
        Ok(Box::new(Gain {
            base: NodeBase::new(&config.base),
            gain: config.gain,
            width: config.width,
            inputs: PortSpecs::new([("data", InputPortSpec::new(&MATRIX))]),
            outputs: PortSpecs::new([("data", OutputPortSpec::new(&MATRIX).same_as(&["data"]))]),
        }))
    }
}

#[async_trait::async_trait]
impl Node for Gain {
    fn base(&self) -> &NodeBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut NodeBase {
        &mut self.base
    }
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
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
        let out = Frame::with_all(
            frame.topic(),
            frame.timestamp(),
            out,
            Arc::clone(self.base.metadata_arc()),
        );
        io.write("data", out)
    }
    fn update_config(&mut self, config: &ConfigValue) -> UpdateOutcome {
        match rasl_graph::node::config::parse_config::<GainConfig>(config) {
            // compared after parsing, as Python's restart_on_change
            Ok(c) if c.width != self.width => UpdateOutcome::Unsupported,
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
        update_node(node.as_mut(), &serde_json::json!({"id": "g", "gain": 3.0})),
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

#[test]
fn the_base_settings_reach_the_node_and_its_frames_and_a_reload_reapplies_them() {
    let ty = get_node_type("TestGain").unwrap();
    let config =
        serde_json::json!({"id": "g", "metadata": {"room": "den"}, "max_consecutive_errors": 3});
    let mut node = (ty.build)(&config).unwrap();
    assert_eq!(node.id(), "g");
    assert_eq!(node.max_consecutive_errors(), Some(3));
    assert_eq!(
        node.metadata().get("room"),
        Some(&MetaValue::Str("den".into()))
    );

    let mut io = TestIo::for_node(node.as_ref());
    io.set(
        "data",
        Frame::new("t", 0.0, MatrixPayload::new(Array2::zeros((1, 1)))),
    );
    let tick = TickContext {
        tick: 0,
        t: 0.0,
        dt: 0.0,
        wall_time: 0.0,
    };
    node.pull(&tick, &mut io).unwrap();
    assert_eq!(
        io.last("data").unwrap().metadata().get("room"),
        Some(&MetaValue::Str("den".into()))
    );

    let reload = serde_json::json!({"id": "g", "gain": 2.0});
    assert!(matches!(
        update_node(node.as_mut(), &reload),
        UpdateOutcome::Applied
    ));
    assert_eq!(node.max_consecutive_errors(), None);
    assert!(node.metadata().is_empty());
}

#[test]
fn a_setting_that_cannot_change_in_place_restarts_and_keeps_the_old_base() {
    let ty = get_node_type("TestGain").unwrap();
    let mut node =
        (ty.build)(&serde_json::json!({"id": "g", "max_consecutive_errors": 3})).unwrap();
    let reload = serde_json::json!({"id": "g", "width": 4});
    assert!(matches!(
        update_node(node.as_mut(), &reload),
        UpdateOutcome::Unsupported
    ));
    assert_eq!(node.max_consecutive_errors(), Some(3));
    let bad = serde_json::json!({"id": "g", "max_consecutive_errors": -1});
    assert!(matches!(
        update_node(node.as_mut(), &bad),
        UpdateOutcome::Invalid(_)
    ));
}
