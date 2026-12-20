//! Ported from Python's `tests/config/test_types.py`: connection types are checked at load.
//! Test names are Python's.
//!
//! Python's `Crossfade` is `TestFade` here and `Smooth` is `TestPass`. The tests that feed a
//! colour input (`LifxSink`, `Color`, `literal color:srgb`, `Compose`) need rasl-color's
//! payload types (PR 39) and wait for it (bead rasl-n4c).

mod common;

use std::sync::Arc;

use common::TestNode;
use rasl_config::parse_config;
use rasl_signal::{BOOL, MATRIX};

const WAVE: &str = "node TestChannels wave { output_channels 3; fps 10; }";

fn graph(nodes: &[&str]) -> String {
    let lines: Vec<String> = nodes.iter().map(|n| format!("    {n}")).collect();
    format!("graph {{\n{}\n}}\n", lines.join("\n"))
}

#[test]
fn test_a_plain_matrix_feeds_a_bool_input_retyped() {
    let plan = parse_config(&graph(&[
        WAVE,
        "node TestFade fade { connect wave input0; connect wave input1; connect wave[0~1] selector; }",
    ]))
    .unwrap_or_else(|e| panic!("{e}"));
    let program = &plan.input_programs[&(Arc::from("fade"), Arc::from("selector"))];
    assert!(std::ptr::eq(program.buffer_type, &BOOL));
}

#[test]
fn test_with_nothing_feeding_it_a_pass_through_output_has_its_declared_type() {
    let plan = parse_config(&graph(&[
        WAVE,
        "node TestPass calm { connect wave input; }",
    ]))
    .unwrap_or_else(|e| panic!("{e}"));
    let node = TestNode::in_plan(&plan, "calm");
    let (_, spec) = rasl_graph::Node::outputs(node)
        .get("output")
        .map(|s| ("output", s))
        .unwrap();
    assert_eq!(spec.same_as, ["input"]);
    assert!(std::ptr::eq(
        spec.produces.resolve().expect("a known type"),
        &MATRIX
    ));
    assert!(BOOL.is_a(&MATRIX));
}
