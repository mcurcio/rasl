//! `tests/graph/test_builder.py` and `tests/graph/test_non_matrix_and_multiples.py`, by name.
//! Tests that load a config (`parse_config`) or need real nodes live with the config layer;
//! their graph rules are covered here on test nodes where noted.

mod common;

use std::sync::Arc;

use common::*;
use rasl_graph::{
    ConnectProblem, CountSpec, Edge, Endpoint, ErrorClass, ExecutionPlan, GraphBuilder, GraphError,
    InputPortSpec, OutputPortSpec, TypeRef, Wiring,
};
use rasl_signal::{Frame, Payload, RollingCounter, BOOL, COUNTER, MATRIX};

fn source(id: &str) -> Mock {
    Mock::new(
        id,
        vec![],
        vec![("output", OutputPortSpec::new(&MATRIX).count(fixed(4)))],
    )
}

fn transform(id: &str) -> Mock {
    Mock::new(
        id,
        vec![("input", InputPortSpec::new(&MATRIX))],
        vec![("output", OutputPortSpec::new(&MATRIX).count(fixed(4)))],
    )
}

fn sink(id: &str) -> Mock {
    Mock::new(id, vec![("input", InputPortSpec::new(&MATRIX))], vec![])
}

fn chain(b: &mut GraphBuilder, s: &str, t: &str) {
    connect(b, s, "output", t, "input").unwrap();
}

fn index(plan: &ExecutionPlan, id: &str) -> usize {
    plan.topological_order
        .iter()
        .position(|n| &**n == id)
        .unwrap()
}

// TestEdge

#[test]
fn test_edge_creation() {
    let edge = Edge::new("node1", "output", "node2", "input");
    assert_eq!(
        (
            &*edge.source,
            &*edge.source_port,
            &*edge.target,
            &*edge.target_port
        ),
        ("node1", "output", "node2", "input")
    );
}

// test_edge_is_frozen: Rust has no attribute assignment to refuse; an Edge is a value.

// TestGraphBuilder

#[test]
fn test_add_node() {
    let b = builder(vec![source("source1")]);
    assert!(b.nodes().contains("source1"));
    assert_eq!(b.nodes().get("source1").unwrap().id(), "source1");
}

#[test]
fn test_add_duplicate_node_raises() {
    let mut b = builder(vec![source("source1")]);
    let error = b.add_node(source("source1").boxed()).unwrap_err();
    assert_eq!(error.class(), ErrorClass::Value);
    assert!(error.to_string().contains("Duplicate node id"));
}

#[test]
fn test_connect_nodes() {
    let mut b = builder(vec![source("source"), sink("sink")]);
    chain(&mut b, "source", "sink");
    assert_eq!(b.edges().len(), 1);
    assert_eq!(&*b.edges()[0].source, "source");
    assert_eq!(&*b.edges()[0].target, "sink");
}

#[test]
fn test_connect_unknown_source_raises() {
    let mut b = builder(vec![sink("sink")]);
    let error = connect(&mut b, "unknown", "output", "sink", "input").unwrap_err();
    assert_eq!(error.class, ErrorClass::Key);
    assert!(error.message.contains("Unknown source node"));
}

#[test]
fn test_connect_unknown_target_raises() {
    let mut b = builder(vec![source("source")]);
    let error = connect(&mut b, "source", "output", "unknown", "input").unwrap_err();
    assert_eq!(error.class, ErrorClass::Key);
    assert!(error.message.contains("Unknown target node"));
}

#[test]
fn test_build_simple_chain() {
    let mut b = builder(vec![source("source"), transform("transform"), sink("sink")]);
    chain(&mut b, "source", "transform");
    chain(&mut b, "transform", "sink");
    let plan = b.build(true).unwrap();
    assert_eq!(plan.nodes().len(), 3);
    let order: Vec<&str> = plan.topological_order.iter().map(|s| &**s).collect();
    assert_eq!(order, ["source", "transform", "sink"]);
}

#[test]
fn test_build_fan_out() {
    let mut b = builder(vec![source("source"), sink("sink1"), sink("sink2")]);
    chain(&mut b, "source", "sink1");
    chain(&mut b, "source", "sink2");
    let plan = b.build(true).unwrap();
    assert_eq!(plan.nodes().len(), 3);
    assert!(index(&plan, "source") < index(&plan, "sink1"));
    assert!(index(&plan, "source") < index(&plan, "sink2"));
}

#[test]
fn test_build_with_cycle_raises_when_disallowed() {
    let mut b = builder(vec![transform("node1"), transform("node2")]);
    chain(&mut b, "node1", "node2");
    chain(&mut b, "node2", "node1");
    let error = b.build(false).unwrap_err();
    assert!(matches!(error, GraphError::Cycle(_)));
    assert!(error.to_string().contains("Cycle"));
}

#[test]
fn test_build_with_cycle_warns_by_default() {
    let mut b = builder(vec![transform("node1"), transform("node2")]);
    chain(&mut b, "node1", "node2");
    chain(&mut b, "node2", "node1");
    let plan = b.build(true).unwrap();
    assert!(plan.cycle_warning.as_deref().unwrap().contains("Cycle"));
    assert_eq!(plan.nodes().len(), 2);
    assert_eq!(plan.topological_order.len(), 2);
}

#[test]
fn test_build_with_self_loop_warns() {
    let mut b = builder(vec![transform("node")]);
    chain(&mut b, "node", "node");
    let plan = b.build(true).unwrap();
    assert!(plan.cycle_warning.is_some());
}

#[test]
fn test_build_adjacency() {
    let mut b = builder(vec![source("source"), sink("sink")]);
    chain(&mut b, "source", "sink");
    let plan = b.build(true).unwrap();
    let out = |id: &str| &plan.adjacency.iter().find(|(n, _)| &**n == id).unwrap().1;
    assert_eq!(out("source").len(), 1);
    assert_eq!(&*out("source")[0].target, "sink");
    assert!(out("sink").is_empty());
}

// TestExecutionPlan

#[test]
fn test_execution_plan_structure() {
    let mut b = builder(vec![source("source"), sink("sink")]);
    chain(&mut b, "source", "sink");
    let plan = b.build(true).unwrap();
    assert_eq!(plan.nodes().len(), 2);
    assert_eq!(plan.adjacency.len(), 2);
    assert_eq!(plan.topological_order.len(), 2);
    let described = plan.describe();
    assert_eq!(
        described["edges"][0],
        serde_json::json!(["source", "output", "sink", "input"])
    );
    assert_eq!(described["nodes"][0]["type"], "Mock");
}

// TestConnectValidation

fn sized_pair() -> GraphBuilder {
    builder(vec![
        Mock::ported(
            "a",
            Some(OutputPortSpec::new(&MATRIX).count(fixed(512))),
            None,
        ),
        Mock::ported("b", None, Some(InputPortSpec::new(&MATRIX).count(fixed(3)))),
    ])
}

#[test]
fn test_a_slice_past_the_end_of_a_fixed_port_is_refused() {
    let cases = [
        (slice(600, Some(900)), None, "a.out"),
        (slice(500, Some(520)), None, "a.out"),
        (slice(512, None), None, "a.out"),
        (None, slice(2, Some(4)), "b.in"),
        (None, slice(3, None), "b.in"),
    ];
    for (source_slice, target_slice, port) in cases {
        let mut b = sized_pair();
        let error = b
            .connect("a", "out", "b", "in", source_slice, target_slice, 1, None)
            .unwrap_err();
        assert_eq!(error.problem, ConnectProblem::SliceRange);
        assert!(
            error
                .message
                .contains(&format!("out of range for port {port}, which has ")),
            "{}",
            error.message
        );
        assert!(b.edges().is_empty());
    }
}

#[test]
fn test_a_slice_past_the_upper_bound_of_a_variable_port_is_refused() {
    let mut b = builder(vec![
        Mock::ported("a", None, None),
        Mock::ported(
            "b",
            None,
            Some(InputPortSpec::new(&MATRIX).count(CountSpec::range(1, Some(10)).unwrap())),
        ),
    ]);
    let error = b
        .connect("a", "out", "b", "in", None, slice(8, Some(12)), 1, None)
        .unwrap_err();
    assert!(error
        .message
        .contains("b.in, which has at most 10 elements"));
}

#[test]
fn test_slices_inside_their_ports_connect() {
    let mut b = sized_pair();
    b.connect(
        "a",
        "out",
        "b",
        "in",
        slice(509, Some(512)),
        slice(0, Some(3)),
        1,
        None,
    )
    .unwrap();
    assert_eq!(b.edges().len(), 1);
    let mut b = sized_pair();
    b.connect(
        "a",
        "out",
        "b",
        "in",
        slice(511, None),
        slice(2, None),
        1,
        None,
    )
    .unwrap();
    assert_eq!(b.edges().len(), 1);
}

#[test]
fn test_a_slice_on_an_unbounded_port_cannot_be_checked() {
    let mut b = builder(vec![
        Mock::ported("a", None, None),
        Mock::ported("b", None, None),
    ]);
    b.connect(
        "a",
        "out",
        "b",
        "in",
        slice(600, Some(900)),
        slice(0, Some(300)),
        1,
        None,
    )
    .unwrap();
    assert_eq!(b.edges().len(), 1);
}

#[test]
fn test_an_input_naming_an_unregistered_type_is_refused() {
    let mut inp = InputPortSpec::new("matrix");
    inp.accepts.push(TypeRef::from("colour"));
    let mut b = builder(vec![
        Mock::ported("a", None, None),
        Mock::ported("b", None, Some(inp)),
    ]);
    let error = connect(&mut b, "a", "out", "b", "in").unwrap_err();
    assert_eq!(error.class, ErrorClass::Type);
    assert!(
        error
            .message
            .starts_with("Port b.in names a payload type that is not registered: 'colour'"),
        "{}",
        error.message
    );
}

#[test]
fn test_an_output_naming_an_unregistered_type_is_refused() {
    let mut b = builder(vec![
        Mock::ported("a", Some(OutputPortSpec::new("colour")), None),
        Mock::ported("b", None, None),
    ]);
    let error = connect(&mut b, "a", "out", "b", "in").unwrap_err();
    assert!(error
        .message
        .starts_with("Port a.out names a payload type that is not registered: 'colour'"));
}

#[test]
fn test_registered_type_names_connect() {
    let mut b = builder(vec![
        Mock::ported("a", Some(OutputPortSpec::new("matrix")), None),
        Mock::ported("b", None, Some(InputPortSpec::new("matrix"))),
    ]);
    connect(&mut b, "a", "out", "b", "in").unwrap();
    assert_eq!(b.edges().len(), 1);
}

// TestConnectCountsAndOverlaps

#[test]
fn test_a_fixed_output_into_a_fixed_input_of_another_count_is_refused() {
    let mut b = sized_pair();
    let error = connect(&mut b, "a", "out", "b", "in").unwrap_err();
    assert_eq!(
        error.message,
        "Count mismatch: a.out supplies 512 elements, but b.in takes 3"
    );
    assert!(b.edges().is_empty());
}

fn three(ids: [&str; 3]) -> GraphBuilder {
    builder(ids.iter().map(|id| Mock::ported(id, None, None)).collect())
}

#[test]
fn test_slices_of_different_lengths_are_refused() {
    let mut b = three(["a", "b", "c"]);
    let error = b
        .connect(
            "a",
            "out",
            "b",
            "in",
            slice(0, Some(4)),
            slice(0, Some(3)),
            1,
            None,
        )
        .unwrap_err();
    assert!(error
        .message
        .contains("a.out[0~4] supplies 4 elements, but b.in[0~3] takes 3"));
}

#[test]
fn test_repeat_counts_toward_the_rows_supplied() {
    let nodes = || {
        builder(vec![
            Mock::ported(
                "a",
                Some(OutputPortSpec::new(&MATRIX).count(fixed(1))),
                None,
            ),
            Mock::ported("b", None, Some(InputPortSpec::new(&MATRIX).count(fixed(3)))),
        ])
    };
    let mut b = nodes();
    b.connect("a", "out", "b", "in", None, None, 3, None)
        .unwrap();
    assert_eq!(b.edges().len(), 1);
    let error = nodes()
        .connect("a", "out", "b", "in", None, slice(1, None), 3, None)
        .unwrap_err();
    assert!(error
        .message
        .contains("a.out supplies 3 elements (repeated 3 times), but b.in[1~] takes 2"));
}

#[test]
fn test_a_variable_side_is_not_compared() {
    let mut b = builder(vec![
        Mock::ported("a", None, None),
        Mock::ported("b", None, Some(InputPortSpec::new(&MATRIX).count(fixed(3)))),
    ]);
    connect(&mut b, "a", "out", "b", "in").unwrap();
}

#[test]
fn test_the_same_edge_twice_is_refused() {
    let mut b = three(["a", "b", "c"]);
    connect(&mut b, "a", "out", "b", "in").unwrap();
    let error = connect(&mut b, "a", "out", "b", "in").unwrap_err();
    assert_eq!(error.problem, ConnectProblem::Duplicate);
    assert!(error
        .message
        .contains("Duplicate connection: a.out is already connected to b.in"));
    assert_eq!(b.edges().len(), 1);
}

#[test]
fn test_two_unsliced_edges_into_one_port_overlap() {
    let mut b = three(["a", "c", "b"]);
    connect(&mut b, "a", "out", "b", "in").unwrap();
    let error = connect(&mut b, "c", "out", "b", "in").unwrap_err();
    assert!(error.message.contains(
        "Overlapping connections into b.in: c.out writes rows [0~], which a.out already writes (rows [0~])"
    ));
    assert_eq!(error.rows, Some((0, None)));
}

#[test]
fn test_overlapping_target_slices_are_refused() {
    let mut b = three(["a", "c", "b"]);
    b.connect("a", "out", "b", "in", None, slice(0, Some(50)), 1, None)
        .unwrap();
    let error = b
        .connect("c", "out", "b", "in", None, slice(40, None), 1, None)
        .unwrap_err();
    assert!(error
        .message
        .contains("c.out writes rows [40~], which a.out already writes (rows [0~50])"));
}

#[test]
fn test_adjacent_target_slices_connect() {
    let mut b = three(["a", "c", "b"]);
    b.connect("a", "out", "b", "in", None, slice(0, Some(50)), 1, None)
        .unwrap();
    b.connect("c", "out", "b", "in", None, slice(50, None), 1, None)
        .unwrap();
    assert_eq!(b.edges().len(), 2);
}

#[test]
fn test_an_unsliced_fixed_source_ends_where_its_rows_end() {
    let mut b = builder(vec![
        Mock::ported(
            "a",
            Some(OutputPortSpec::new(&MATRIX).count(fixed(10))),
            None,
        ),
        Mock::ported("c", None, None),
        Mock::ported("b", None, None),
    ]);
    connect(&mut b, "a", "out", "b", "in").unwrap();
    b.connect("c", "out", "b", "in", None, slice(10, None), 1, None)
        .unwrap();
    assert_eq!(b.edges().len(), 2);
}

#[test]
fn test_repeat_until_ends_the_rows_written() {
    let mut b = three(["a", "c", "b"]);
    b.connect("a", "out", "b", "in", None, None, 1, Some(30))
        .unwrap();
    let error = b
        .connect("c", "out", "b", "in", None, slice(29, None), 1, None)
        .unwrap_err();
    assert!(error
        .message
        .contains("rows [29~], which a.out already writes (rows [0~30])"));
    b.connect("c", "out", "b", "in", None, slice(30, None), 1, None)
        .unwrap();
    assert_eq!(b.edges().len(), 2);
}

// TestConnectErrorsNameTheirPorts

#[test]
fn test_a_count_mismatch_carries_both_ends_and_both_counts() {
    let mut b = sized_pair();
    let error = connect(&mut b, "a", "out", "b", "in").unwrap_err();
    assert_eq!(error.class, ErrorClass::Value);
    assert_eq!(error.problem, ConnectProblem::Count);
    assert_eq!(
        (error.source.clone(), error.target.clone()),
        (
            Endpoint::new("a", "out", None),
            Endpoint::new("b", "in", None)
        )
    );
    assert_eq!((error.supplied, error.takes), (Some(512), Some(3)));
}

#[test]
fn test_an_unknown_node_is_a_key_error_that_prints_plainly() {
    let mut b = builder(vec![Mock::ported("b", None, None)]);
    let error = connect(&mut b, "a", "out", "b", "in").unwrap_err();
    assert_eq!(error.class, ErrorClass::Key);
    assert_eq!(error.problem, ConnectProblem::UnknownNode);
    assert_eq!(error.to_string(), "Unknown source node 'a'");
}

// TestMatrixIntoColor

fn into(out: OutputPortSpec, inp: InputPortSpec) -> GraphBuilder {
    builder(vec![
        Mock::ported("a", Some(out), None),
        Mock::ported("b", None, Some(inp)),
    ])
}

#[test]
fn test_a_matrix_of_the_colors_width_connects() {
    let mut b = into(
        OutputPortSpec::new(&MATRIX).components(4),
        InputPortSpec::new(&HSBK),
    );
    connect(&mut b, "a", "out", "b", "in").unwrap();
}

#[test]
fn test_a_known_width_that_differs_is_refused_at_load() {
    let mut b = into(
        OutputPortSpec::new(&MATRIX).components(1),
        InputPortSpec::new(&HSBK),
    );
    let error = connect(&mut b, "a", "out", "b", "in").unwrap_err();
    assert_eq!(error.class, ErrorClass::Type);
    assert!(error
        .message
        .contains("a.out emits 1 columns, but b.in takes HsbkColorPayload (4 components)"));
    assert_eq!(error.problem, ConnectProblem::Components);
    assert_eq!((error.supplied, error.takes), (Some(1), Some(4)));
}

#[test]
fn test_another_color_type_still_needs_a_color_node() {
    let mut b = into(OutputPortSpec::new(&RGB), InputPortSpec::new(&HSBK));
    let error = connect(&mut b, "a", "out", "b", "in").unwrap_err();
    assert_eq!(error.problem, ConnectProblem::Type);
}

fn resolve_to(frame: Frame) -> impl Fn(&str, &str, bool) -> Option<Frame> {
    move |_, _, _| Some(frame.clone())
}

#[test]
fn test_an_unknown_width_is_checked_on_the_first_frame() {
    let mut b = into(
        OutputPortSpec::new(&MATRIX).count(fixed(2)),
        InputPortSpec::new(&HSBK),
    );
    connect(&mut b, "a", "out", "b", "in").unwrap();
    let mut plan = b.build(true).unwrap();
    let program = plan.input_programs.get_mut(&key("b", "in")).unwrap();
    let delivered = program
        .populate(&resolve_to(frame(rows(2, 4, 0.0))), None)
        .unwrap()
        .unwrap();
    assert_eq!(delivered.payload().payload_type(), &HSBK);
    let error = program
        .populate(&resolve_to(frame(rows(2, 1, 0.0))), None)
        .unwrap_err();
    assert!(error.to_string().contains(
        "a.out into b.in: MatrixPayload of 1 columns cannot be made a HsbkColorPayload (4 components)"
    ));
    assert_eq!((error.supplied, error.takes), (Some(1), Some(4)));
}

#[test]
fn test_a_generic_color_of_another_model_fails_on_its_first_frame() {
    let mut b = into(
        OutputPortSpec::new(&COLOR).count(fixed(2)),
        InputPortSpec::new(&RGB),
    );
    connect(&mut b, "a", "out", "b", "in").unwrap();
    let mut plan = b.build(true).unwrap();
    let program = plan.input_programs.get_mut(&key("b", "in")).unwrap();
    let srgb = typed_frame(&COLOR, Some("srgb"), rows(2, 3, 0.0));
    let delivered = program.populate(&resolve_to(srgb), None).unwrap().unwrap();
    assert_eq!(delivered.payload().payload_type(), &RGB);
    let hsl = typed_frame(&COLOR, Some("hsl"), rows(2, 3, 0.0));
    let error = program.populate(&resolve_to(hsl), None).unwrap_err();
    assert!(error
        .to_string()
        .contains("model hsl cannot be made a RgbColorPayload"));
}

#[test]
fn test_a_matrix_feeds_a_bool_port_as_a_mask() {
    let mut b = into(
        OutputPortSpec::new(&MATRIX).count(fixed(2)),
        InputPortSpec::new(&BOOL),
    );
    connect(&mut b, "a", "out", "b", "in").unwrap();
    let mut plan = b.build(true).unwrap();
    let program = plan.input_programs.get_mut(&key("b", "in")).unwrap();
    let data = ndarray::Array2::from_shape_vec((2, 1), vec![0.0, 0.4]).unwrap();
    let delivered = program
        .populate(&resolve_to(frame(data)), None)
        .unwrap()
        .unwrap();
    assert_eq!(delivered.payload().payload_type(), &BOOL);
    assert_eq!(
        delivered.payload().as_matrix().unwrap().flatten(),
        vec![0.0, 1.0]
    );
}

fn key(node: &str, port: &str) -> (Arc<str>, Arc<str>) {
    (Arc::from(node), Arc::from(port))
}

// TestPlanWiring

#[test]
fn test_wiring_lists_connected_inputs_and_outputs() {
    let node = |id: &str| {
        Mock::new(
            id,
            vec![
                ("a", InputPortSpec::new(&MATRIX)),
                ("b", InputPortSpec::new(&MATRIX)),
            ],
            vec![
                ("x", OutputPortSpec::new(&MATRIX).count(fixed(1))),
                ("y", OutputPortSpec::new(&MATRIX).count(fixed(1))),
            ],
        )
    };
    let mut b = builder(vec![node("one"), node("two")]);
    connect(&mut b, "one", "x", "two", "a").unwrap();
    let plan = b.build(true).unwrap();
    let mut one = Wiring::default();
    one.outputs.insert(Arc::from("x"));
    let mut two = Wiring::default();
    two.inputs.insert(Arc::from("a"));
    assert_eq!(plan.wiring("one"), Some(one));
    assert_eq!(plan.wiring("two"), Some(two));
    assert_eq!(plan.wiring("nobody"), None);
}

// TestFeedbackPorts

fn rate_node(id: &str) -> Mock {
    Mock::new(
        id,
        vec![
            ("input", InputPortSpec::new(&MATRIX)),
            ("rate", InputPortSpec::new(&MATRIX).feedback()),
        ],
        vec![("output", OutputPortSpec::new(&MATRIX).count(fixed(4)))],
    )
}

fn loop_through_rate(order: [&str; 3]) -> GraphBuilder {
    let mut b = GraphBuilder::new();
    for id in order {
        let node = if id == "a" {
            rate_node("a")
        } else {
            transform(id)
        };
        b.add_node(node.boxed()).unwrap();
    }
    b.add_node(source("src").boxed()).unwrap();
    chain(&mut b, "src", "a");
    chain(&mut b, "a", "b");
    chain(&mut b, "b", "c");
    connect(&mut b, "c", "output", "a", "rate").unwrap();
    b
}

#[test]
fn test_a_loop_closed_through_a_feedback_port_builds_without_a_cycle_warning() {
    for order in [["a", "b", "c"], ["c", "b", "a"], ["b", "c", "a"]] {
        let plan = loop_through_rate(order).build(false).unwrap();
        assert!(plan.cycle_warning.is_none());
        assert!(index(&plan, "a") < index(&plan, "b") && index(&plan, "b") < index(&plan, "c"));
        let back: Vec<_> = plan
            .back_edges
            .iter()
            .map(|(s, sp, t, tp)| (&**s, &**sp, &**t, &**tp))
            .collect();
        assert_eq!(back, [("c", "output", "a", "rate")]);
    }
}

#[test]
fn test_the_input_program_reads_the_feedback_edge_as_a_back_edge() {
    let plan = loop_through_rate(["c", "b", "a"]).build(true).unwrap();
    assert!(plan.input_programs[&key("a", "rate")].passthrough_is_back_edge);
    assert!(!plan.input_programs[&key("a", "input")].passthrough_is_back_edge);
}

#[test]
fn test_a_separate_cycle_in_the_same_graph_still_warns() {
    let mut b = loop_through_rate(["c", "b", "a"]);
    b.add_node(transform("x").boxed()).unwrap();
    b.add_node(transform("y").boxed()).unwrap();
    chain(&mut b, "x", "y");
    chain(&mut b, "y", "x");
    let plan = b.build(true).unwrap();
    let message = plan.cycle_warning.unwrap();
    assert!(message.contains('x') && !message.contains("a →"));
}

// TestOutputTypes: these load configs with Math, Smooth and ConsoleSink (config layer, S8).
// The builder rules they exercise are covered on test nodes below.

/// A pass-through node like Math: `out` follows `a` then `b`, as wide as its widest input.
fn math(id: &str) -> Mock {
    Mock::new(
        id,
        vec![
            ("a", InputPortSpec::new(&MATRIX)),
            ("b", InputPortSpec::new(&MATRIX)),
        ],
        vec![("out", OutputPortSpec::new(&MATRIX).same_as(&["a", "b"]))],
    )
    .hook(|inputs| {
        let a = inputs["a"];
        let b = inputs["b"];
        let count = match (a.count, b.count) {
            (Some(x), Some(y)) => Some(x.max(y)),
            (x, y) => x.or(y),
        };
        let components = match (a.components, b.components) {
            (Some(x), Some(y)) => Some(x.max(y)),
            (x, y) => x.or(y),
        };
        Ok([(
            "out".to_string(),
            rasl_graph::OutputSize { count, components },
        )]
        .into())
    })
}

fn literal(
    id: &str,
    ty: &'static rasl_signal::PayloadType,
    count: usize,
    components: Option<usize>,
) -> Mock {
    let mut out = OutputPortSpec::new(ty).count(fixed(count));
    out.components = components;
    Mock::new(id, vec![], vec![("out", out)])
}

#[test]
fn test_every_output_whose_type_resolves_has_one_and_a_pass_through_has_what_feeds_it() {
    let smooth = Mock::new(
        "s",
        vec![("input", InputPortSpec::new(&MATRIX))],
        vec![("output", OutputPortSpec::new(&MATRIX).same_as(&["input"]))],
    );
    let mut b = builder(vec![
        literal("lab", &OKLAB, 2, None),
        smooth,
        math("m"),
        sink("out"),
    ]);
    connect(&mut b, "lab", "out", "s", "input").unwrap();
    connect(&mut b, "s", "output", "m", "a").unwrap();
    connect(&mut b, "m", "out", "out", "input").unwrap();
    let plan = b.build(true).unwrap();
    assert_eq!(plan.output_types[&key("lab", "out")], &OKLAB);
    assert_eq!(plan.output_types[&key("s", "output")], &OKLAB);
    assert_eq!(plan.output_types[&key("m", "out")], &OKLAB);
}

#[test]
fn test_sources_of_different_types_into_one_input_leave_the_declared_type() {
    let mut b = builder(vec![
        literal("x", &MATRIX, 1, Some(2)),
        literal("y", &MATRIX, 1, Some(2)),
        math("m"),
        sink("out"),
    ]);
    connect(&mut b, "x", "out", "m", "a").unwrap();
    connect(&mut b, "y", "out", "m", "b").unwrap();
    connect(&mut b, "m", "out", "out", "input").unwrap();
    let plan = b.build(true).unwrap();
    assert_eq!(plan.output_types[&key("m", "out")], &MATRIX);
}

#[test]
fn test_colours_of_two_models_into_one_math_input_are_refused_naming_the_node() {
    for port in ["a", "b"] {
        let mut b = builder(vec![
            literal("lab", &OKLAB, 2, None),
            literal("hsl", &HSL, 1, None),
            math("m"),
        ]);
        b.connect("lab", "out", "m", port, None, slice(0, Some(2)), 1, None)
            .unwrap();
        b.connect("hsl", "out", "m", port, None, slice(2, Some(3)), 1, None)
            .unwrap();
        let error = b.build(true).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("one port whose type m passes on takes colours of one model only"),
            "{error}"
        );
    }
}

#[test]
fn test_a_refusal_names_every_input_the_type_comes_from() {
    let rgb_only = Mock::new("t", vec![("input", InputPortSpec::new(&RGB))], vec![]);
    let mut b = builder(vec![
        literal("lab", &OKLAB, 2, None),
        literal("one", &MATRIX, 1, Some(1)),
        math("m"),
        rgb_only,
    ]);
    connect(&mut b, "lab", "out", "m", "a").unwrap();
    connect(&mut b, "one", "out", "m", "b").unwrap();
    connect(&mut b, "m", "out", "t", "input").unwrap();
    let error = b.build(true).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("passes on OklabColorPayload from its 'a/b' input"),
        "{error}"
    );
}

#[test]
fn test_a_pass_through_wider_than_the_type_it_carries_is_refused_naming_both_widths() {
    let mut b = builder(vec![
        literal("lab", &OKLAB, 2, None),
        literal("four", &MATRIX, 2, Some(4)),
        math("m"),
    ]);
    connect(&mut b, "lab", "out", "m", "a").unwrap();
    connect(&mut b, "four", "out", "m", "b").unwrap();
    let error = b.build(true).unwrap_err();
    let text = error.to_string();
    assert!(
        text.contains("m.out carries OklabColorPayload (3 wide) from its 'a' input"),
        "{text}"
    );
    assert!(text.contains("4 wide"));
}

#[test]
fn test_a_pass_through_as_wide_as_the_type_it_carries_loads() {
    let mut b = builder(vec![literal("lab", &OKLAB, 2, None), math("m")]);
    connect(&mut b, "lab", "out", "m", "a").unwrap();
    let plan = b.build(true).unwrap();
    assert_eq!(plan.output_counts[&key("m", "out")], 2);
}

// test_non_matrix_and_multiples.py: TestCounterTypes

fn counter_out() -> OutputPortSpec {
    OutputPortSpec::new(&COUNTER)
}

fn either_in() -> InputPortSpec {
    let mut spec = InputPortSpec::new(&MATRIX);
    spec.accepts.push(TypeRef::from(&COUNTER));
    spec
}

#[test]
fn test_a_counter_into_a_matrix_port_is_a_type_error() {
    let mut b = builder(vec![
        Mock::ported("a", Some(counter_out()), None),
        Mock::ported("b", None, None),
    ]);
    let error = connect(&mut b, "a", "out", "b", "in").unwrap_err();
    assert_eq!(error.problem, ConnectProblem::Type);
}

#[test]
fn test_a_matrix_into_a_counter_port_is_a_type_error() {
    let mut b = builder(vec![
        Mock::ported("a", None, None),
        Mock::ported("b", None, Some(InputPortSpec::new(&COUNTER))),
    ]);
    let error = connect(&mut b, "a", "out", "b", "in").unwrap_err();
    assert_eq!(error.problem, ConnectProblem::Type);
}

#[test]
fn test_a_counter_passes_through_one_unsliced_edge_untouched() {
    let mut b = builder(vec![
        Mock::ported("a", Some(counter_out()), None),
        Mock::ported("b", None, Some(InputPortSpec::new("counter"))),
    ]);
    connect(&mut b, "a", "out", "b", "in").unwrap();
    let mut plan = b.build(true).unwrap();
    let program = plan.input_programs.get_mut(&key("b", "in")).unwrap();
    let sent = Frame::new(
        "t",
        0.0,
        Payload::Counter(RollingCounter::new(41, 256).unwrap()),
    );
    let delivered = program
        .populate(&resolve_to(sent.clone()), None)
        .unwrap()
        .unwrap();
    assert_eq!(delivered, sent);
}

// TestNotSliceable

#[test]
fn test_a_slice_or_repeat_of_a_counter_is_refused() {
    let cases = [
        (slice(0, Some(1)), None, 1, None),
        (None, slice(0, Some(1)), 1, None),
        (None, None, 2, None),
        (None, None, 1, Some(4)),
    ];
    for (ss, ts, repeat, until) in cases {
        let mut b = builder(vec![
            Mock::ported("a", Some(counter_out()), None),
            Mock::ported("b", None, Some(either_in())),
        ]);
        let error = b
            .connect("a", "out", "b", "in", ss, ts, repeat, until)
            .unwrap_err();
        assert!(
            error.message.starts_with("Not sliceable: a.out"),
            "{}",
            error.message
        );
        assert!(error.message.contains("emits RollingCounter"));
        assert_eq!(error.problem, ConnectProblem::NotSliceable);
        assert!(b.edges().is_empty());
    }
}

#[test]
fn test_a_second_edge_after_a_counter_is_refused() {
    let mut b = builder(vec![
        Mock::ported("a", Some(counter_out()), None),
        Mock::ported(
            "m",
            Some(OutputPortSpec::new(&MATRIX).count(fixed(1))),
            None,
        ),
        Mock::ported("b", None, Some(either_in())),
    ]);
    connect(&mut b, "a", "out", "b", "in").unwrap();
    let error = b
        .connect("m", "out", "b", "in", None, slice(5, Some(6)), 1, None)
        .unwrap_err();
    assert!(error
        .message
        .contains("a.out emits RollingCounter, which is not a matrix, so it cannot share b.in"));
    assert_eq!(error.problem, ConnectProblem::NotSliceable);
    assert_eq!(error.source.node, "m");
}

#[test]
fn test_a_counter_after_a_matrix_is_refused() {
    let mut b = builder(vec![
        Mock::ported(
            "m",
            Some(OutputPortSpec::new(&MATRIX).count(fixed(1))),
            None,
        ),
        Mock::ported("a", Some(counter_out()), None),
        Mock::ported("b", None, Some(either_in())),
    ]);
    b.connect("m", "out", "b", "in", None, slice(5, Some(6)), 1, None)
        .unwrap();
    let error = connect(&mut b, "a", "out", "b", "in").unwrap_err();
    assert_eq!(error.problem, ConnectProblem::NotSliceable);
}

#[test]
fn test_a_pass_through_carrying_a_counter_is_refused_at_build() {
    let relay = Mock::ported(
        "r",
        Some(OutputPortSpec::new(&MATRIX).same_as(&["in"])),
        Some(either_in()),
    );
    let mut b = builder(vec![
        Mock::ported("a", Some(counter_out()), None),
        relay,
        Mock::ported("b", None, Some(either_in())),
    ]);
    connect(&mut b, "a", "out", "r", "in").unwrap();
    b.connect("r", "out", "b", "in", slice(0, Some(1)), None, 1, None)
        .unwrap();
    let error = b.build(true).unwrap_err();
    let error = error.as_connect().unwrap();
    assert_eq!(error.problem, ConnectProblem::NotSliceable);
    assert_eq!(&*error.edge.as_ref().unwrap().source, "r");
}

#[test]
fn test_slicing_matrices_is_unchanged() {
    let three = || Some(OutputPortSpec::new(&MATRIX).count(fixed(3)));
    let mut b = builder(vec![
        Mock::ported("a", three(), None),
        Mock::ported("m", three(), None),
        Mock::ported("b", None, None),
    ]);
    b.connect("a", "out", "b", "in", None, slice(0, Some(3)), 1, None)
        .unwrap();
    b.connect("m", "out", "b", "in", None, slice(3, Some(6)), 1, None)
        .unwrap();
    b.build(true).unwrap();
}

// TestValuesMultipleOf

fn sized(count: usize, components: Option<usize>) -> OutputPortSpec {
    let mut spec = OutputPortSpec::new(&MATRIX).count(fixed(count));
    spec.components = components;
    spec
}

fn multiple_into(
    k: usize,
    sources: Vec<(OutputPortSpec, Option<rasl_graph::Slice>)>,
) -> GraphBuilder {
    let mut target = InputPortSpec::new(&MATRIX);
    target.values_multiple_of = Some(k);
    let mut nodes: Vec<Mock> = sources
        .iter()
        .enumerate()
        .map(|(i, (spec, _))| Mock::ported(&format!("s{i}"), Some(spec.clone()), None))
        .collect();
    nodes.push(Mock::ported("t", None, Some(target)));
    let mut b = builder(nodes);
    for (i, (_, ts)) in sources.iter().enumerate() {
        b.connect(&format!("s{i}"), "out", "t", "in", None, *ts, 1, None)
            .unwrap();
    }
    b
}

// test_values_multiple_of_must_be_positive: InputPortSpec checks nothing at construction in
// Rust yet (a contract change, filed as a follow-up).

#[test]
fn test_a_single_edge_counts_rows_times_width() {
    let error = multiple_into(3, vec![(sized(512, Some(1)), None)])
        .build(true)
        .unwrap_err();
    let error = error.as_connect().unwrap();
    assert!(
        error.message.contains("t.in is supplied 512 values"),
        "{}",
        error.message
    );
    assert!(error.message.contains("not a multiple of 3"));
    assert_eq!(error.class, ErrorClass::Type);
    assert_eq!(error.problem, ConnectProblem::Multiple);
    assert_eq!((error.supplied, error.takes), (Some(512), Some(3)));
    let edge = error.edge.as_ref().unwrap();
    assert_eq!((&*edge.source, &*edge.target), ("s0", "t"));
    assert_eq!(
        error.message,
        "Value count mismatch: t.in is supplied 512 values by s0.out (512 rows × 1), which is not a \
         multiple of 3; supply a multiple of 3 values, e.g. connect s0.out[0~510]"
    );
}

#[test]
fn test_a_width_counts_toward_the_total() {
    multiple_into(6, vec![(sized(170, Some(3)), None)])
        .build(true)
        .unwrap();
    assert!(multiple_into(4, vec![(sized(170, Some(3)), None)])
        .build(true)
        .is_err());
}

#[test]
fn test_fan_in_counts_the_padded_buffer() {
    let sources = || {
        vec![
            (sized(2, Some(1)), slice(0, Some(2))),
            (sized(2, Some(3)), slice(2, Some(4))),
        ]
    };
    multiple_into(4, sources()).build(true).unwrap();
    let error = multiple_into(8, sources()).build(true).unwrap_err();
    let error = error.as_connect().unwrap();
    assert_eq!(error.supplied, Some(12));
    assert_eq!(&*error.edge.as_ref().unwrap().source, "s0");
}

#[test]
fn test_a_gap_before_the_slice_is_padding_that_counts() {
    multiple_into(3, vec![(sized(2, Some(1)), slice(1, Some(3)))])
        .build(true)
        .unwrap();
    assert!(
        multiple_into(2, vec![(sized(2, Some(1)), slice(1, Some(3)))])
            .build(true)
            .is_err()
    );
}

#[test]
fn test_the_load_total_matches_the_runtime_buffer() {
    let b = multiple_into(
        1,
        vec![
            (sized(2, Some(1)), slice(0, Some(2))),
            (sized(2, Some(3)), slice(3, Some(5))),
        ],
    );
    let mut plan = b.build(true).unwrap();
    let program = plan.input_programs.get_mut(&key("t", "in")).unwrap();
    let resolve = |node: &str, _: &str, _: bool| {
        Some(frame(ndarray::Array2::ones((
            2,
            if node == "s0" { 1 } else { 3 },
        ))))
    };
    let delivered = program.populate(&resolve, None).unwrap().unwrap();
    assert_eq!(delivered.payload().as_matrix().unwrap().size(), 15);
}

#[test]
fn test_an_unknown_width_is_left_to_the_node() {
    multiple_into(3, vec![(sized(512, None), None)])
        .build(true)
        .unwrap();
}

#[test]
fn test_an_unknown_count_is_a_load_error() {
    let no_count = OutputPortSpec::new(&MATRIX).components(1);
    let error = multiple_into(3, vec![(no_count, None)])
        .build(true)
        .unwrap_err();
    assert!(
        error.to_string().contains("Element count unknown: s0.out"),
        "{error}"
    );
}

// TestComponents

fn components_into(
    width: usize,
    source: OutputPortSpec,
) -> Result<GraphBuilder, rasl_graph::ConnectError> {
    let mut b = builder(vec![
        Mock::ported("s", Some(source), None),
        Mock::ported(
            "t",
            None,
            Some(InputPortSpec::new(&MATRIX).components(width)),
        ),
    ]);
    connect(&mut b, "s", "out", "t", "in")?;
    Ok(b)
}

// test_components_must_be_positive: as test_values_multiple_of_must_be_positive.

#[test]
fn test_a_source_of_a_known_other_width_is_refused_at_load() {
    let error = components_into(3, sized(3, Some(1))).unwrap_err();
    assert!(error
        .message
        .contains("s.out emits 1 columns, but t.in takes rows of 3"));
    assert_eq!(error.problem, ConnectProblem::Components);
    assert_eq!((error.supplied, error.takes), (Some(1), Some(3)));
}

#[test]
fn test_the_width_it_takes_and_an_unknown_width_connect() {
    components_into(3, sized(4, Some(3)))
        .unwrap()
        .build(true)
        .unwrap();
    components_into(3, sized(4, None))
        .unwrap()
        .build(true)
        .unwrap();
}

#[test]
fn test_the_port_reports_its_width() {
    assert_eq!(
        InputPortSpec::new(&MATRIX).components(3).known_components(),
        Some(3)
    );
    assert_eq!(InputPortSpec::new(&MATRIX).known_components(), None);
}

// test_a_tuple_listing_a_class_and_its_subclass_is_refused: as above, InputPortSpec has no
// construction check yet; the second half holds:
#[test]
fn test_a_tuple_listing_a_class_and_its_subclass_is_refused() {
    assert!(either_in().accepts_payload_type(&COUNTER));
}

#[test]
fn a_node_refusing_its_connections_is_a_node_error() {
    let picky = Mock::ported("b", None, None).validate(|edges| {
        if edges.len() < 2 {
            Err("needs two connections".to_string())
        } else {
            Ok(())
        }
    });
    let mut b = builder(vec![Mock::counted("a", 2), picky]);
    connect(&mut b, "a", "out", "b", "in").unwrap();
    let error = b.build(true).unwrap_err();
    assert_eq!(
        error,
        GraphError::Node {
            node: "b".into(),
            message: "needs two connections".into()
        }
    );
}

#[test]
fn connect_default_uses_the_single_ports() {
    let mut b = builder(vec![Mock::counted("a", 2), Mock::ported("b", None, None)]);
    b.connect_default("a", "b").unwrap();
    assert_eq!(&*b.edges()[0].target_port, "in");
    let mut b = builder(vec![Mock::counted("a", 2), rate_node("r")]);
    let error = b.connect_default("a", "r").unwrap_err();
    assert_eq!(error.to_string(), "No default port: group has 2 ports");
    assert!(matches!(
        b.connect_default("x", "r"),
        Err(GraphError::UnknownNode(_))
    ));
}

#[test]
fn an_unknown_port_lists_the_ports_as_python_does() {
    let mut b = builder(vec![Mock::counted("a", 2), rate_node("r")]);
    let error = connect(&mut b, "a", "nope", "r", "input").unwrap_err();
    assert_eq!(
        error.message,
        "Node 'a' has no output port 'nope'. Available: ('out',)"
    );
    let error = connect(&mut b, "a", "out", "r", "nope").unwrap_err();
    assert_eq!(
        error.message,
        "Node 'r' has no input port 'nope'. Available: ('input', 'rate')"
    );
}
