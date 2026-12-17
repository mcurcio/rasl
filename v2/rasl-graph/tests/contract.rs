//! The node contract end to end, on a small node written the way every ported node is:
//! a serde config with the Python field names, ports declared once, a sync `pull` that fills
//! its output in place (acquire, commit) and allocates nothing once running, a reload check
//! on the settings alone, and registration by the Python type name.

use std::any::Any;

use ndarray::Array2;
use rasl_graph::testing::alloc::{allocations, CountingAllocator};
use rasl_graph::testing::{pull, test_context, TestIo};
use rasl_graph::{
    check_update, commit_update, get_node_type, parse_node_config, prepare_update, register_node,
    ConfigValue, FrameHeader, InputPortSpec, Node, NodeBase, NodeConfigError, NodeError, NodeKind,
    NodeType, OutputPortSpec, PortIo, PortSpecs, PreparedUpdate, TickContext, UpdatePlan, Wiring,
};
use std::sync::Arc;

use rasl_signal::{Frame, MatrixPayload, MetaValue, Tags, MATRIX};
use serde::Deserialize;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Multiplies every value by `gain`.
struct Gain {
    base: NodeBase,
    gain: f32,
    // Built once and reused: each commit clones its `Arc`s, which allocates nothing.
    header: FrameHeader,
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
    /// The reload check, on the settings alone (it runs on the control side, never on the
    /// show thread): `width` is fixed when the graph is built, so a change restarts the node
    /// (Python's `restart_on_change`, compared after parsing); `gain` changes in place.
    fn update(old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
        let (_, old): (_, GainConfig) = parse_node_config(old)?;
        let (_, new): (_, GainConfig) = parse_node_config(new)?;
        if new.width != old.width {
            return Ok(UpdatePlan::Restart);
        }
        Ok(UpdatePlan::InPlace(Box::new(new)))
    }

    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        let (base, config): (_, GainConfig) = parse_node_config(config)?;
        let base = NodeBase::new(&base);
        Ok(Box::new(Gain {
            header: FrameHeader {
                topic: "".into(),
                timestamp: 0.0,
                payload_type: &MATRIX,
                tags: Tags::default(),
                metadata: Arc::clone(base.metadata_arc()),
            },
            base,
            gain: config.gain,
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
        // A clone of the input frame shares its data, and frees the ports for the acquire.
        let Some(frame) = io.read("data")?.cloned() else {
            return Ok(());
        };
        let matrix = frame
            .payload()
            .as_matrix()
            .ok_or_else(|| NodeError::new("not a matrix"))?;
        let data = matrix.data();
        let mut acquired = io.acquire_with("data", data.nrows(), Some(data.ncols()))?;
        // Write every value: the buffer holds an older frame (NaN in debug builds).
        acquired
            .buf
            .zip_mut_with(data, |out, v| *out = v * self.gain);
        if !Arc::ptr_eq(&self.header.topic, frame.topic_arc()) {
            self.header.topic = Arc::clone(frame.topic_arc());
        }
        // A reload may have changed the base metadata: refresh it (pointer check, no alloc).
        if !Arc::ptr_eq(&self.header.metadata, self.base.metadata_arc()) {
            self.header.metadata = Arc::clone(self.base.metadata_arc());
        }
        self.header.timestamp = frame.timestamp();
        // Compare before cloning: a colour source may hand fresh tag Arcs each frame, and
        // replacing equal tags would free the old ones here, on the show thread.
        if self.header.tags != *matrix.tags() {
            self.header.tags.clone_from(matrix.tags());
        }
        io.commit("data", &self.header)
    }
    fn check_update(&self, update: &(dyn Any + Send)) -> Result<(), NodeConfigError> {
        // State only the running node knows (here: a gain of 0 once running is refused).
        let new = update
            .downcast_ref::<GainConfig>()
            .expect("prepared by this type");
        if new.gain == 0.0 && self.gain != 0.0 {
            return Err(NodeConfigError {
                field: Some("gain".into()),
                message: "a running gain cannot drop to 0".into(),
            });
        }
        Ok(())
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
.with_aliases(&["test_gain"])
.with_update(Gain::update));

#[tokio::test]
async fn a_node_builds_from_the_registry_and_pulls() {
    let ty = get_node_type("test_gain").expect("registered by alias");
    assert_eq!(ty.name, "TestGain");
    let config = serde_json::json!({"id": "g", "gain": 2.0});
    let mut node = (ty.build)(&config).unwrap();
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
    pull(node.as_mut(), &tick, &mut io).unwrap();
    let out = io.last("data").unwrap().payload().as_matrix().unwrap();
    assert_eq!(out.flatten(), vec![2.0, 0.5]);

    reload(
        node.as_mut(),
        &config,
        serde_json::json!({"id": "g", "gain": 3.0}),
    );
    pull(node.as_mut(), &tick, &mut io).unwrap();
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
    pull(node.as_mut(), &tick, &mut io).unwrap();
    let out = io.last("data").unwrap();
    assert_eq!(
        out.metadata().get("room"),
        Some(&MetaValue::Str("den".into()))
    );

    reload(
        node.as_mut(),
        &config,
        serde_json::json!({"id": "g", "gain": 2.0}),
    );
    assert_eq!(node.max_consecutive_errors(), None);
    assert!(node.metadata().is_empty());
}

#[test]
fn a_setting_that_cannot_change_in_place_restarts_and_nothing_changes_before_commit() {
    let ty = get_node_type("TestGain").unwrap();
    let config = serde_json::json!({"id": "g", "max_consecutive_errors": 3});
    let node = (ty.build)(&config).unwrap();
    let restart = serde_json::json!({"id": "g", "width": 4, "max_consecutive_errors": 1});
    assert!(matches!(
        prepare_update(ty, &config, ty, &restart),
        Ok(PreparedUpdate::Restart(_))
    ));
    let in_place = serde_json::json!({"id": "g", "gain": 5.0, "max_consecutive_errors": 1});
    assert!(matches!(
        prepare_update(ty, &config, ty, &in_place),
        Ok(PreparedUpdate::InPlace { .. })
    ));
    assert_eq!(node.max_consecutive_errors(), Some(3));

    let bad = serde_json::json!({"id": "g", "max_consecutive_errors": -1});
    let error = prepare_update(ty, &config, ty, &bad).unwrap_err();
    assert_eq!(error.field.as_deref(), Some("max_consecutive_errors"));
    let typo = serde_json::json!({"id": "g", "gian": 2.0});
    let error = prepare_update(ty, &config, ty, &typo).unwrap_err();
    assert_eq!(error.field.as_deref(), Some("gian"), "{error:?}");
    assert!((ty.build)(&typo).is_err());
}

/// A reload as the runtime does it: prepare from the settings the node runs with (on the
/// control side), then commit (on the show thread).
fn reload(node: &mut dyn Node, old: &ConfigValue, config: ConfigValue) {
    let ty = get_node_type("TestGain").unwrap();
    let prepared = prepare_update(ty, old, ty, &config).unwrap();
    check_update(node, &prepared).unwrap();
    match prepared {
        PreparedUpdate::InPlace { base, own } => commit_update(node, &base, own, 0.0),
        PreparedUpdate::Restart(_) => panic!("expected an in-place update"),
    }
}

#[test]
fn a_restart_is_built_while_preparing_so_its_refusal_comes_before_any_commit() {
    let ty = get_node_type("TestGain").unwrap();
    let config = serde_json::json!({"id": "g"});
    // a new id restarts without asking the node; the type still reads the settings
    let renamed = serde_json::json!({"id": "h", "gian": 2.0});
    assert_eq!(
        prepare_update(ty, &config, ty, &renamed)
            .unwrap_err()
            .field
            .as_deref(),
        Some("gian")
    );
    let renamed = serde_json::json!({"id": "h", "gain": 2.0});
    match prepare_update(ty, &config, ty, &renamed).unwrap() {
        PreparedUpdate::Restart(new) => assert_eq!(new.id(), "h"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_running_pull_allocates_and_frees_nothing() {
    let ty = get_node_type("TestGain").unwrap();
    let mut node = (ty.build)(&serde_json::json!({"id": "g", "gain": 2.0})).unwrap();
    let mut io = TestIo::for_node(node.as_ref());
    let input = MatrixPayload::new(Array2::from_elem((170, 3), 0.5));
    io.set("data", Frame::new("t", 0.0, input));
    let tick = TickContext {
        tick: 0,
        t: 0.0,
        dt: 0.0,
        wall_time: 0.0,
    };
    // TestIo keeps every published frame; publish as a runtime does, keeping only the latest
    let mut published = None;
    let mut run = |n: usize, io: &mut TestIo| {
        for _ in 0..n {
            node.pull(&tick, io).unwrap();
            published = io.buffers_mut("data").unwrap().publish();
        }
    };
    run(2, &mut io); // the first commits allocate the two buffers
    let calls = allocations(|| run(50, &mut io));
    assert_eq!(calls, 0);
    assert_eq!(io.buffers("data").unwrap().fallbacks(), 0);
}

#[test]
fn a_state_check_refuses_on_the_show_side_before_any_commit() {
    let ty = get_node_type("TestGain").unwrap();
    let config = serde_json::json!({"id": "g", "gain": 2.0});
    let node = (ty.build)(&config).unwrap();
    let prepared = prepare_update(
        ty,
        &config,
        ty,
        &serde_json::json!({"id": "g", "gain": 0.0}),
    )
    .unwrap();
    let error = check_update(node.as_ref(), &prepared).unwrap_err();
    assert_eq!(error.field.as_deref(), Some("gain"));
}
