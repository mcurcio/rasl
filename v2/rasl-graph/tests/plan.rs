//! The plan after the runtime takes its nodes, `describe`, and `GraphInputNode`'s pull
//! (review of PR 38).

mod common;

use common::*;
use rasl_graph::testing::TestIo;
use rasl_graph::{GraphInputNode, OutputPortSpec, TickContext};
use rasl_signal::MATRIX;

fn pushed_plan() -> rasl_graph::ExecutionPlan {
    let mut b = builder(vec![
        Mock::ported(
            "src",
            Some(OutputPortSpec::new(&MATRIX).count(fixed(2)).pushed()),
            None,
        ),
        Mock::ported("dst", None, None),
    ]);
    connect(&mut b, "src", "out", "dst", "in").unwrap();
    b.build(false).unwrap()
}

#[test]
fn test_is_pushed_and_describe_hold_after_the_nodes_are_taken() {
    let mut plan = pushed_plan();
    let edge = plan.edges().next().unwrap().clone();
    let before = plan.describe();
    assert!(plan.is_pushed(&edge));

    let taken = plan.take_nodes();
    assert_eq!(taken.len(), 2);
    assert!(plan.nodes().is_empty());
    assert!(plan.is_pushed(&edge));
    assert_eq!(plan.describe(), before);
    let shape = plan.shape("src").unwrap();
    assert_eq!(shape.class_name, "Mock");
    assert!(shape.outputs.get("out").unwrap().pushed);
}

#[test]
#[should_panic(expected = "plan has no node \"ghost\"")]
fn test_is_pushed_refuses_an_edge_from_outside_the_plan() {
    let plan = pushed_plan();
    let mut edge = plan.edges().next().unwrap().clone();
    edge.source = "ghost".into();
    plan.is_pushed(&edge);
}

#[test]
fn test_describe_names_each_node_by_its_class() {
    let mut plan = pushed_plan();
    plan.set_node_info("src", "Registered", serde_json::json!({"id": "src"}));
    let described = plan.describe();
    assert_eq!(described["nodes"][0]["type"], "Mock");
    assert_eq!(described["nodes"][0]["outputs"], serde_json::json!(["out"]));
    assert_eq!(
        described["edges"],
        serde_json::json!([["src", "out", "dst", "in"]])
    );
}

#[test]
fn test_graph_input_passes_its_input_frame_on_unchanged() {
    let mut node = GraphInputNode::new("half/level");
    let tick = TickContext {
        tick: 0,
        t: 0.0,
        dt: 0.0,
        wall_time: 0.0,
    };
    let mut io = TestIo::for_node(&node);
    rasl_graph::testing::pull(&mut node, &tick, &mut io).unwrap();
    assert!(io.written("out").is_empty());

    let input = frame(rows(2, 1, 0.4));
    io.set("in", input.clone());
    rasl_graph::testing::pull(&mut node, &tick, &mut io).unwrap();
    let out = io.last("out").unwrap();
    assert_eq!(out.payload(), input.payload());
}
