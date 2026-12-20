//! Time models and seekability: what the plan works out from each node's
//! [`Node::time_model`] and the edges, what `describe` shows of it, and
//! [`testing::assert_pure`] catching nodes that break the Pure promise.

mod common;

use std::any::Any;
use std::sync::Arc;

use common::*;
use ndarray::Array2;
use rasl_graph::testing::{assert_pure, TestIo};
use rasl_graph::{
    BaseNodeConfig, InputPortSpec, Node, NodeBase, NodeError, OutputPortSpec, PortIo, PortSpecs,
    Seekability, TickContext, TimeModel,
};
use rasl_signal::{Frame, MatrixPayload, MATRIX};

use Seekability::{ForwardOnly, Live, Seekable};
use TimeModel::{External, Pure, Stateful};

fn level(plan: &rasl_graph::ExecutionPlan, node: &str, port: &str) -> Seekability {
    plan.seekability()[&(Arc::from(node), Arc::from(port))]
}

fn node(id: &str, model: TimeModel) -> Mock {
    Mock::counted(id, 2).time(model)
}

/// A chain `a -> b -> c` of these models, built.
fn chain(models: [TimeModel; 3]) -> rasl_graph::ExecutionPlan {
    let mut b = builder(vec![
        node("a", models[0]),
        node("b", models[1]),
        node("c", models[2]),
    ]);
    connect(&mut b, "a", "out", "b", "in").unwrap();
    connect(&mut b, "b", "out", "c", "in").unwrap();
    b.build(false).unwrap()
}

#[test]
fn test_a_chain_of_pure_nodes_is_seekable_throughout() {
    let plan = chain([Pure, Pure, Pure]);
    for id in ["a", "b", "c"] {
        assert_eq!(level(&plan, id, "out"), Seekable, "{id}");
    }
}

#[test]
fn test_a_stateful_node_makes_itself_and_everything_downstream_forward_only() {
    let plan = chain([Pure, Stateful, Pure]);
    assert_eq!(level(&plan, "a", "out"), Seekable);
    assert_eq!(level(&plan, "b", "out"), ForwardOnly);
    assert_eq!(level(&plan, "c", "out"), ForwardOnly);
}

#[test]
fn test_an_external_node_makes_everything_downstream_live_over_a_stateful_one() {
    let plan = chain([External, Stateful, Pure]);
    assert_eq!(level(&plan, "a", "out"), Live);
    assert_eq!(level(&plan, "b", "out"), Live);
    assert_eq!(level(&plan, "c", "out"), Live);
}

#[test]
fn test_the_default_model_is_stateful() {
    let plan = {
        let b = builder(vec![Mock::counted("a", 2)]);
        b.build(false).unwrap()
    };
    assert_eq!(plan.shape("a").unwrap().time_model, Stateful);
    assert_eq!(level(&plan, "a", "out"), ForwardOnly);
}

#[test]
fn test_a_pushed_output_is_live_even_on_a_pure_node_and_so_is_what_it_feeds() {
    let mut b = builder(vec![
        Mock::new(
            "src",
            vec![],
            vec![
                (
                    "pushed",
                    OutputPortSpec::new(&MATRIX).count(fixed(2)).pushed(),
                ),
                ("pulled", OutputPortSpec::new(&MATRIX).count(fixed(2))),
            ],
        )
        .time(Pure),
        node("dst", Pure),
        node("other", Pure),
    ]);
    connect(&mut b, "src", "pushed", "dst", "in").unwrap();
    connect(&mut b, "src", "pulled", "other", "in").unwrap();
    let plan = b.build(false).unwrap();
    assert_eq!(level(&plan, "src", "pushed"), Live);
    assert_eq!(level(&plan, "src", "pulled"), Seekable);
    assert_eq!(level(&plan, "dst", "out"), Live);
    assert_eq!(level(&plan, "other", "out"), Seekable);
}

#[test]
fn test_a_cycle_of_pure_nodes_is_forward_only_all_round() {
    let mut b = builder(vec![node("a", Pure), node("b", Pure), node("c", Pure)]);
    connect(&mut b, "a", "out", "b", "in").unwrap();
    connect(&mut b, "b", "out", "a", "in").unwrap();
    connect(&mut b, "b", "out", "c", "in").unwrap();
    let plan = b.build(true).unwrap();
    assert_eq!(plan.back_edges.len(), 1);
    for id in ["a", "b", "c"] {
        assert_eq!(level(&plan, id, "out"), ForwardOnly, "{id}");
    }
}

#[test]
fn test_an_external_node_reached_only_over_a_back_edge_still_makes_the_cycle_live() {
    // Added in either order, so either edge of the cycle is the back edge
    for x_first in [true, false] {
        let mut nodes = vec![node("x", External), node("y", Pure)];
        if !x_first {
            nodes.reverse();
        }
        let mut b = builder(nodes);
        connect(&mut b, "x", "out", "y", "in").unwrap();
        connect(&mut b, "y", "out", "x", "in").unwrap();
        let plan = b.build(true).unwrap();
        assert_eq!(level(&plan, "x", "out"), Live, "x first: {x_first}");
        assert_eq!(level(&plan, "y", "out"), Live, "x first: {x_first}");
    }
}

/// A node with two inputs, `l` and `r`, and one output, `out`.
fn two_in(id: &str, model: TimeModel) -> Mock {
    Mock::new(
        id,
        vec![
            ("l", InputPortSpec::new(&MATRIX)),
            ("r", InputPortSpec::new(&MATRIX)),
        ],
        vec![("out", OutputPortSpec::new(&MATRIX).count(fixed(2)))],
    )
    .time(model)
}

#[test]
fn test_a_diamond_carries_its_stateful_arm_to_the_join_and_spares_the_other_arm() {
    // a -> b (stateful) -> d, a -> c -> d
    let mut b = builder(vec![
        node("a", Pure),
        node("b", Stateful),
        node("c", Pure),
        two_in("d", Pure),
    ]);
    connect(&mut b, "a", "out", "b", "in").unwrap();
    connect(&mut b, "a", "out", "c", "in").unwrap();
    connect(&mut b, "b", "out", "d", "l").unwrap();
    connect(&mut b, "c", "out", "d", "r").unwrap();
    let plan = b.build(false).unwrap();
    assert_eq!(level(&plan, "a", "out"), Seekable);
    assert_eq!(level(&plan, "b", "out"), ForwardOnly);
    assert_eq!(level(&plan, "c", "out"), Seekable);
    assert_eq!(level(&plan, "d", "out"), ForwardOnly);
}

#[test]
fn test_a_fan_in_takes_the_least_seekable_of_its_sources_whichever_port_it_enters() {
    for (live_port, pure_port) in [("l", "r"), ("r", "l")] {
        let mut b = builder(vec![
            node("x", External),
            node("y", Pure),
            node("w", Stateful),
            two_in("z", Pure),
            two_in("v", Pure),
        ]);
        connect(&mut b, "x", "out", "z", live_port).unwrap();
        connect(&mut b, "y", "out", "z", pure_port).unwrap();
        connect(&mut b, "w", "out", "v", live_port).unwrap();
        connect(&mut b, "y", "out", "v", pure_port).unwrap();
        let plan = b.build(false).unwrap();
        assert_eq!(level(&plan, "y", "out"), Seekable, "{live_port}");
        assert_eq!(level(&plan, "z", "out"), Live, "{live_port}");
        assert_eq!(level(&plan, "v", "out"), ForwardOnly, "{live_port}");
    }
}

#[test]
fn test_what_feeds_a_cycle_keeps_its_own_level_and_what_the_cycle_feeds_takes_the_cycle_s() {
    // u -> a <-> b -> c
    let mut b = builder(vec![
        node("u", Pure),
        two_in("a", Pure),
        node("b", Pure),
        node("c", Pure),
    ]);
    connect(&mut b, "u", "out", "a", "l").unwrap();
    connect(&mut b, "a", "out", "b", "in").unwrap();
    connect(&mut b, "b", "out", "a", "r").unwrap();
    connect(&mut b, "b", "out", "c", "in").unwrap();
    let plan = b.build(true).unwrap();
    assert_eq!(plan.back_edges.len(), 1);
    assert_eq!(level(&plan, "u", "out"), Seekable);
    for id in ["a", "b", "c"] {
        assert_eq!(level(&plan, id, "out"), ForwardOnly, "{id}");
    }
}

#[test]
fn test_describe_shows_each_node_s_model_and_each_output_s_seekability() {
    let plan = chain([Pure, Stateful, External]);
    let time = &plan.describe()["time"];
    assert_eq!(
        time["a"],
        serde_json::json!({"model": "pure", "outputs": {"out": "seekable"}})
    );
    assert_eq!(
        time["b"],
        serde_json::json!({"model": "stateful", "outputs": {"out": "forward_only"}})
    );
    assert_eq!(
        time["c"],
        serde_json::json!({"model": "external", "outputs": {"out": "live"}})
    );
}

#[test]
fn test_python_comparable_removes_only_describe_time_and_clocks() {
    let plan = chain([Pure, Pure, Pure]);
    let dump = plan.plan_dump("x.conf");
    let comparable = rasl_graph::python_comparable(&dump);
    assert!(dump["describe"]["time"].is_object());
    assert!(dump["describe"]["clocks"].is_array());
    assert!(comparable["describe"].get("time").is_none());
    assert!(comparable["describe"].get("clocks").is_none());
    let mut back = comparable.clone();
    back["describe"]["time"] = dump["describe"]["time"].clone();
    back["describe"]["clocks"] = dump["describe"]["clocks"].clone();
    assert_eq!(back, dump);
}

// assert_pure

/// What a test node computes: `f(t, dt, its state, the input)`.
#[derive(Clone, Copy)]
enum Rule {
    /// Reads the wall clock (`tick.t`) where it should read its show clock.
    ReadsWall,
    /// `input * sin(t)`: pure.
    Pure,
    /// Adds `dt` to a running sum: not pure.
    Integrates,
    /// Counts its pulls: not pure.
    Counts,
    /// `sin(t)` on its first pull, then holds it: not pure.
    Holds,
    /// `input * sin(its input's timestamp)`: reads a header, which each pass stamps
    /// differently; not pure.
    ReadsInputHeader,
}

struct Probe {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    rule: Rule,
    model: TimeModel,
    sum: f64,
    held: Option<f32>,
}

impl Probe {
    fn make(rule: Rule, model: TimeModel) -> (Box<dyn Node>, TestIo) {
        let node = Self {
            base: NodeBase::new(&BaseNodeConfig {
                id: "probe".to_string(),
                metadata: Default::default(),
                max_consecutive_errors: None,
            }),
            inputs: PortSpecs::new([("in", InputPortSpec::new(&MATRIX))]),
            outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX))]),
            rule,
            model,
            sum: 0.0,
            held: None,
        };
        let io = TestIo::for_node(&node);
        (Box::new(node), io)
    }
}

#[async_trait::async_trait]
impl Node for Probe {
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
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> TimeModel {
        self.model
    }
    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(input) = io.read("in")?.cloned() else {
            return Ok(());
        };
        let x = input.payload().as_matrix().unwrap().data()[[0, 0]];
        let value = match self.rule {
            Rule::Pure => x * tick.show.t.sin() as f32,
            Rule::ReadsWall => x * tick.t.sin() as f32,
            Rule::Integrates => {
                self.sum += tick.dt;
                self.sum as f32
            }
            Rule::Counts => {
                self.sum += 1.0;
                self.sum as f32
            }
            Rule::Holds => *self.held.get_or_insert(tick.show.t.sin() as f32),
            Rule::ReadsInputHeader => x * input.timestamp().sin() as f32,
        };
        io.write(
            "out",
            Frame::new(
                "p",
                tick.wall_time,
                MatrixPayload::new(Array2::from_elem((3, 1), value)),
            ),
        )
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

const TIMES: [f64; 6] = [0.0, 0.25, 1.5, 3.0, 10.0, 0.75];

/// The input at `t`: present except at t = 3, so absence is checked too.
fn input(t: f64, io: &mut TestIo) {
    if t == 3.0 {
        io.clear("in");
    } else {
        let v = (t * 0.5 + 1.0) as f32;
        io.set(
            "in",
            Frame::new("i", 0.0, MatrixPayload::new(Array2::from_elem((1, 1), v))),
        );
    }
}

#[test]
fn test_assert_pure_passes_a_pure_node() {
    assert_pure(|| Probe::make(Rule::Pure, Pure), input, &TIMES);
}

#[test]
#[should_panic(expected = "is not pure")]
fn test_assert_pure_catches_a_node_that_integrates_dt() {
    assert_pure(|| Probe::make(Rule::Integrates, Pure), input, &TIMES);
}

#[test]
#[should_panic(expected = "is not pure")]
fn test_assert_pure_catches_a_node_that_counts_its_pulls() {
    assert_pure(|| Probe::make(Rule::Counts, Pure), input, &TIMES);
}

#[test]
#[should_panic(expected = "is not pure")]
fn test_assert_pure_catches_a_node_that_holds_its_first_value() {
    assert_pure(|| Probe::make(Rule::Holds, Pure), input, &TIMES);
}

#[test]
#[should_panic(expected = "is not pure")]
fn test_assert_pure_catches_a_node_that_reads_the_wall_clock_not_its_show_clock() {
    assert_pure(|| Probe::make(Rule::ReadsWall, Pure), input, &TIMES);
}

#[test]
#[should_panic(expected = "is not pure")]
fn test_assert_pure_catches_a_node_that_reads_its_input_s_header() {
    assert_pure(|| Probe::make(Rule::ReadsInputHeader, Pure), input, &TIMES);
}

#[test]
#[should_panic(expected = "does not declare TimeModel::Pure")]
fn test_assert_pure_refuses_a_node_that_does_not_declare_pure() {
    assert_pure(|| Probe::make(Rule::Pure, Stateful), input, &TIMES);
}

#[test]
fn test_a_graph_input_node_is_pure() {
    assert_pure(
        || {
            let node = rasl_graph::GraphInputNode::new("tint/a");
            let io = TestIo::for_node(&node);
            (Box::new(node), io)
        },
        |t, io| {
            if t == 3.0 {
                io.clear("in");
            } else {
                let v = Array2::from_shape_fn((4, 3), |(r, c)| (t * (r + c) as f64).sin() as f32);
                io.set("in", Frame::new("i", 0.0, MatrixPayload::new(v)));
            }
        },
        &TIMES,
    );
}

#[test]
fn test_a_tick_made_by_new_is_on_the_show_s_clock_as_the_executor_stamps_it() {
    assert_eq!(
        TickContext::new(3, 1.5, 0.1, 1.5).show,
        rasl_graph::ShowTime {
            t: 1.5,
            dt: 0.1,
            rate: 1.0,
            clock: rasl_graph::ClockId::SHOW,
        }
    );
}
