//! The node contract end to end, on a small node written the way every ported node is:
//! a serde config with the Python field names, ports declared once, a sync `pull`, and
//! registration by the Python type name.

use std::any::Any;

use ndarray::Array2;
use rasl_graph::testing::{test_context, TestIo};
use rasl_graph::{
    commit_update, get_node_type, parse_node_config, prepare_update, register_node, ConfigValue,
    InputPortSpec, Node, NodeBase, NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec,
    PortIo, PortSpecs, PreparedUpdate, TickContext, UpdatePlan, Wiring,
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
#[serde(deny_unknown_fields)]
struct GainConfig {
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
        let (base, config): (_, GainConfig) = parse_node_config(config)?;
        Ok(Box::new(Gain {
            base: NodeBase::new(&base),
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
    fn prepare_update(&self, config: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
        let (_, new): (_, GainConfig) = parse_node_config(config)?;
        // compared after parsing, as Python's restart_on_change
        if new.width != self.width {
            return Ok(UpdatePlan::Restart);
        }
        Ok(UpdatePlan::InPlace(Box::new(new)))
    }
    fn apply_update(&mut self, update: Box<dyn Any + Send>) {
        let new = update
            .downcast::<GainConfig>()
            .expect("prepared by this node");
        self.gain = new.gain;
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

    reload(node.as_mut(), serde_json::json!({"id": "g", "gain": 3.0}));
    node.pull(&tick, &mut io).unwrap();
    assert_eq!(
        io.last("data")
            .unwrap()
            .payload()
            .as_matrix()
            .unwrap()
            .flatten(),
        vec![3.0, 0.75]
    );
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
    let out = io.last("data").unwrap();
    assert_eq!(
        out.metadata().get("room"),
        Some(&MetaValue::Str("den".into()))
    );

    reload(node.as_mut(), serde_json::json!({"id": "g", "gain": 2.0}));
    assert_eq!(node.max_consecutive_errors(), None);
    assert!(node.metadata().is_empty());
}

#[test]
fn a_setting_that_cannot_change_in_place_restarts_and_nothing_changes_before_commit() {
    let ty = get_node_type("TestGain").unwrap();
    let node = (ty.build)(&serde_json::json!({"id": "g", "max_consecutive_errors": 3})).unwrap();
    let restart = serde_json::json!({"id": "g", "width": 4, "max_consecutive_errors": 1});
    assert!(matches!(
        prepare_update(node.as_ref(), ty, &restart),
        Ok(PreparedUpdate::Restart(_))
    ));
    let in_place = serde_json::json!({"id": "g", "gain": 5.0, "max_consecutive_errors": 1});
    assert!(matches!(
        prepare_update(node.as_ref(), ty, &in_place),
        Ok(PreparedUpdate::InPlace { .. })
    ));
    assert_eq!(node.max_consecutive_errors(), Some(3));

    let bad = serde_json::json!({"id": "g", "max_consecutive_errors": -1});
    let error = prepare_update(node.as_ref(), ty, &bad).unwrap_err();
    assert_eq!(error.field.as_deref(), Some("max_consecutive_errors"));
    let typo = serde_json::json!({"id": "g", "gian": 2.0});
    let error = prepare_update(node.as_ref(), ty, &typo).unwrap_err();
    assert_eq!(error.field.as_deref(), Some("gian"), "{error:?}");
    assert!((ty.build)(&typo).is_err());
}

/// A reload as the runtime does it: prepare, then commit.
fn reload(node: &mut dyn Node, config: ConfigValue) {
    let ty = get_node_type("TestGain").unwrap();
    match prepare_update(node, ty, &config).unwrap() {
        PreparedUpdate::InPlace { base, own } => commit_update(node, &base, own),
        PreparedUpdate::Restart(_) => panic!("expected an in-place update"),
    }
}

#[test]
fn a_restart_is_built_while_preparing_so_its_refusal_comes_before_any_commit() {
    let ty = get_node_type("TestGain").unwrap();
    let node = (ty.build)(&serde_json::json!({"id": "g"})).unwrap();
    // a new id restarts without asking the node; the type still reads the settings
    let renamed = serde_json::json!({"id": "h", "gian": 2.0});
    assert_eq!(
        prepare_update(node.as_ref(), ty, &renamed)
            .unwrap_err()
            .field
            .as_deref(),
        Some("gian")
    );
    let renamed = serde_json::json!({"id": "h", "gain": 2.0});
    match prepare_update(node.as_ref(), ty, &renamed).unwrap() {
        PreparedUpdate::Restart(new) => assert_eq!(new.id(), "h"),
        other => panic!("{other:?}"),
    }
}
