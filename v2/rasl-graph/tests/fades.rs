//! [`testing::assert_fades`]: the conformance check for [`Node::fading`]. A node that eases
//! and says so passes; one that eases and forgets `fading()`, and one listed as taking its
//! setting at once that eases, each fail it.

use std::any::Any;

use ndarray::Array2;
use rasl_graph::testing::{assert_fades, SettingEase};
use rasl_graph::{
    parse_node_config, ConfigValue, InputPortSpec, Node, NodeBase, NodeConfigError, NodeError,
    NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, UpdatePlan,
};
use rasl_signal::{Frame, MatrixPayload, MATRIX};
use serde_json::json;

/// A source of one value, `level`, which a reload eases linearly from the value showing
/// over the transition, from its next pull. `"honest": false` never reports `fading()`.
struct Level {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    honest: bool,
    shown: f64,
    from: f64,
    to: f64,
    start: Option<f64>,
    seconds: f64,
    easing: bool,
}

fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    let (base, _) = parse_node_config::<serde::de::IgnoredAny>(config)?;
    let level = config["level"].as_f64().unwrap_or(0.0);
    Ok(Box::new(Level {
        base: NodeBase::new(&base),
        inputs: PortSpecs::new(Vec::<(&str, InputPortSpec)>::new()),
        outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX))]),
        honest: config["honest"].as_bool().unwrap_or(true),
        shown: level,
        from: level,
        to: level,
        start: None,
        seconds: 0.0,
        easing: false,
    }))
}

fn in_place(_old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    Ok(UpdatePlan::InPlace(Box::new(
        new["level"].as_f64().unwrap_or(0.0),
    )))
}

static LEVEL: NodeType = NodeType::new("Level", NodeKind::Source, build, || json!({}))
    .with_update(in_place)
    .with_continuous(&["level"]);

#[async_trait::async_trait]
impl Node for Level {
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
    fn apply_update(&mut self, update: Box<dyn Any + Send>) {
        self.apply_update_eased(update, 0.0);
    }
    fn apply_update_eased(&mut self, update: Box<dyn Any + Send>, seconds: f64) {
        let to = *update.downcast::<f64>().expect("a level");
        self.from = self.shown;
        self.to = to;
        self.start = None;
        self.seconds = seconds;
        self.easing = seconds > 0.0;
        if !self.easing {
            self.shown = to;
        }
    }
    fn fading(&self) -> bool {
        self.honest && self.easing
    }
    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        if self.easing {
            let start = *self.start.get_or_insert(tick.t);
            let x = (tick.t - start) / self.seconds;
            if x >= 1.0 {
                self.easing = false;
                self.shown = self.to;
            } else {
                self.shown = self.from + (self.to - self.from) * x;
            }
        }
        io.write(
            "out",
            Frame::new(
                "p",
                tick.wall_time,
                MatrixPayload::new(Array2::from_elem((1, 1), self.shown as f32)),
            ),
        )
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn check(honest: bool, expect: SettingEase) {
    assert_fades(
        &LEVEL,
        &json!({"id": "level", "level": 0.0, "honest": honest}),
        "level",
        json!(1.0),
        expect,
        2.0,
        |_| {},
        |_, _| {},
    );
}

#[test]
fn a_node_that_eases_and_says_so_passes() {
    check(true, SettingEase::Eased);
}

#[test]
#[should_panic(expected = "not fading() right after an eased update")]
fn a_node_that_eases_and_forgets_fading_fails() {
    check(false, SettingEase::Eased);
}

#[test]
#[should_panic(expected = "listed as taken at once, but at t = 1.25")]
fn a_node_listed_as_taking_its_setting_at_once_that_eases_fails() {
    check(false, SettingEase::AtOnce);
}

#[test]
#[should_panic(expected = "is not one of its continuous settings")]
fn a_setting_that_is_not_continuous_is_refused() {
    assert_fades(
        &LEVEL,
        &json!({"id": "level", "level": 0.0, "honest": true}),
        "honest",
        json!(false),
        SettingEase::Eased,
        2.0,
        |_| {},
        |_, _| {},
    );
}
