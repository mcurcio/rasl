//! `tests/graph/test_counts.py`, by name. Tests that load a config with real nodes
//! (Waveform, Smooth, Math, Compose, Allocate, Crossfade, ConsoleSink) belong with the config
//! layer and the nodes; where the rule is the graph's, it is checked here on test nodes.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use common::*;
use rasl_graph::{
    ConnectProblem, InputCountError, InputPortSpec, InputSize, OutputPortSpec, OutputSize,
    PortSpecs,
};
use rasl_signal::MATRIX;

fn key(node: &str, port: &str) -> (Arc<str>, Arc<str>) {
    (Arc::from(node), Arc::from(port))
}

fn sink(id: &str) -> Mock {
    Mock::new(id, vec![("dmx", InputPortSpec::new(&MATRIX))], vec![])
}

fn source(id: &str, count: usize) -> Mock {
    Mock::new(
        id,
        vec![],
        vec![("out", OutputPortSpec::new(&MATRIX).count(fixed(count)))],
    )
}

fn follower(id: &str) -> Mock {
    Mock::new(
        id,
        vec![("input", InputPortSpec::new(&MATRIX))],
        vec![("output", OutputPortSpec::new(&MATRIX).same_as(&["input"]))],
    )
}

fn sizes(count: Option<usize>, components: Option<usize>) -> OutputSize {
    OutputSize { count, components }
}

// TestCountsFromConfigAndInputs

#[test]
fn test_sources_take_their_count_from_config() {
    let mut b = builder(vec![source("w", 7), sink("s1")]);
    connect(&mut b, "w", "out", "s1", "dmx").unwrap();
    let plan = b.build(true).unwrap();
    assert_eq!(plan.output_counts[&key("w", "out")], 7);
    assert_eq!(plan.input_counts[&key("s1", "dmx")], 7);
}

#[test]
fn test_a_count_follows_through_same_as_and_count_of() {
    let rgb = Mock::new(
        "rgb",
        vec![("input", InputPortSpec::new(&MATRIX))],
        vec![("color", OutputPortSpec::new(&RGB))],
    )
    .hook(|inputs| {
        let n = inputs["input"].count.map(|c| c / 3);
        Ok([("color".to_string(), sizes(n, None))].into())
    });
    let cc = Mock::new(
        "cc",
        vec![("in", InputPortSpec::new(&RGB))],
        vec![("out", OutputPortSpec::new(&RGB).count_of("in"))],
    );
    let mut b = builder(vec![source("w", 9), follower("smooth"), rgb, cc, sink("s")]);
    connect(&mut b, "w", "out", "smooth", "input").unwrap();
    connect(&mut b, "smooth", "output", "rgb", "input").unwrap();
    connect(&mut b, "rgb", "color", "cc", "in").unwrap();
    connect(&mut b, "cc", "out", "s", "dmx").unwrap();
    let plan = b.build(true).unwrap();
    assert_eq!(plan.output_counts[&key("smooth", "output")], 9);
    assert_eq!(plan.output_counts[&key("rgb", "color")], 3);
    assert_eq!(plan.output_counts[&key("cc", "out")], 3);
}

#[test]
fn test_allocate_s_out_has_the_width_of_colors() {
    let seen = recorder();
    let record = Arc::clone(&seen);
    let hooked = Mock::with_out("h", OutputPortSpec::new(&MATRIX)).hook(move |inputs| {
        record.lock().unwrap().push(inputs["in"]);
        Ok([("out".to_string(), sizes(Some(1), None))].into())
    });
    // Allocate: `out` keeps the type and width of `colors`, with its own count from config
    let allocate = Mock::new(
        "lights",
        vec![
            ("colors", InputPortSpec::new(&MATRIX)),
            ("shares", InputPortSpec::new(&MATRIX)),
        ],
        vec![(
            "out",
            OutputPortSpec::new(&MATRIX)
                .same_as(&["colors"])
                .count(fixed(7)),
        )],
    );
    let mut rows_out = OutputPortSpec::new(&MATRIX).count(fixed(2)).components(6);
    rows_out.components = Some(6);
    let mut b = builder(vec![
        Mock::with_out("rows", rows_out),
        Mock::with_out(
            "weights",
            OutputPortSpec::new(&MATRIX).count(fixed(2)).components(1),
        ),
        allocate,
        hooked,
    ]);
    connect(&mut b, "rows", "out", "lights", "colors").unwrap();
    connect(&mut b, "weights", "out", "lights", "shares").unwrap();
    connect(&mut b, "lights", "out", "h", "in").unwrap();
    let plan = b.build(true).unwrap();
    assert_eq!(
        *seen.lock().unwrap().last().unwrap(),
        InputSize {
            count: Some(7),
            components: Some(6)
        }
    );
    assert_eq!(plan.output_counts[&key("lights", "out")], 7);
}

#[test]
fn test_slices_and_repeats_size_the_input() {
    let mut b = builder(vec![source("w", 4), sink("s"), sink("r")]);
    b.connect(
        "w",
        "out",
        "s",
        "dmx",
        slice(1, Some(3)),
        slice(0, Some(2)),
        1,
        None,
    )
    .unwrap();
    b.connect("w", "out", "s", "dmx", None, slice(10, None), 1, None)
        .unwrap();
    b.connect("w", "out", "r", "dmx", None, None, 5, None)
        .unwrap();
    let plan = b.build(true).unwrap();
    assert_eq!(plan.input_counts[&key("s", "dmx")], 14);
    assert_eq!(plan.input_counts[&key("r", "dmx")], 20);
}

#[test]
fn test_a_repeat_of_an_open_slice_keeps_its_start() {
    let mut b = builder(vec![source("w", 4), sink("s")]);
    b.connect(
        "w",
        "out",
        "s",
        "dmx",
        slice(2, None),
        slice(0, None),
        3,
        None,
    )
    .unwrap();
    let plan = b.build(true).unwrap();
    assert_eq!(plan.input_counts[&key("s", "dmx")], 6);
}

#[test]
fn test_a_repeat_of_a_source_counted_from_its_input_loads() {
    let mut b = builder(vec![source("w", 4), follower("sm"), sink("s")]);
    connect(&mut b, "w", "out", "sm", "input").unwrap();
    b.connect(
        "sm",
        "output",
        "s",
        "dmx",
        slice(2, None),
        slice(0, None),
        3,
        None,
    )
    .unwrap();
    let plan = b.build(true).unwrap();
    assert_eq!(plan.input_counts[&key("s", "dmx")], 6);
}

#[test]
fn test_a_slice_starting_past_the_end_names_the_slice_as_written() {
    let mut b = builder(vec![source("w", 4), follower("sm"), sink("s")]);
    connect(&mut b, "w", "out", "sm", "input").unwrap();
    b.connect(
        "sm",
        "output",
        "s",
        "dmx",
        slice(6, None),
        slice(0, None),
        2,
        None,
    )
    .unwrap();
    let error = b.build(true).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Slice [6:] is out of range for port sm.output, which has 4 elements"),
        "{error}"
    );
}

#[test]
fn test_a_hook_error_on_partial_counts_does_not_stop_a_cycle_that_settles() {
    let equal = Mock::new(
        "eq",
        vec![
            ("p", InputPortSpec::new(&MATRIX)),
            ("q", InputPortSpec::new(&MATRIX)),
        ],
        vec![("out", OutputPortSpec::new(&MATRIX))],
    )
    .hook(|inputs| {
        let (p, q) = (inputs["p"].count, inputs["q"].count);
        if let (Some(p), Some(q)) = (p, q) {
            if p != q {
                return Err(InputCountError {
                    port: "q".into(),
                    message: format!("mismatch p={p} q={q}"),
                });
            }
        }
        Ok([("out".to_string(), sizes(p, None))].into())
    });
    let mut b = builder(vec![
        Mock::counted("six", 6),
        Mock::counted("three", 3),
        equal,
        Mock::with_out("fol", OutputPortSpec::new(&MATRIX).count_of("in")),
    ]);
    b.connect("six", "out", "eq", "p", None, None, 1, None)
        .unwrap();
    b.connect("three", "out", "eq", "q", None, slice(0, Some(3)), 1, None)
        .unwrap();
    connect(&mut b, "eq", "out", "fol", "in").unwrap();
    b.connect(
        "fol",
        "out",
        "eq",
        "q",
        slice(0, Some(3)),
        slice(3, None),
        1,
        None,
    )
    .unwrap();
    let plan = b.build(true).unwrap();
    assert_eq!(plan.input_counts[&key("eq", "q")], 6);
}

// TestNodeRules: Math, Compose and Crossfade's own count rules are their nodes' (S5a, S5b);
// how the graph places a hook's refusal is checked here.

#[test]
fn test_math_refuses_other_mismatches_on_the_b_connection() {
    let math = Mock::new(
        "m",
        vec![
            ("a", InputPortSpec::new(&MATRIX)),
            ("b", InputPortSpec::new(&MATRIX)),
        ],
        vec![("out", OutputPortSpec::new(&MATRIX))],
    )
    .hook(|inputs| match (inputs["a"].count, inputs["b"].count) {
        (Some(a), Some(b)) if a != b && a != 1 && b != 1 => Err(InputCountError {
            port: "b".into(),
            message: format!(
                "Math inputs must have one element count, or one of them 1, got a={a}, b={b}"
            ),
        }),
        (a, b) => Ok([("out".to_string(), sizes(a.max(b), None))].into()),
    });
    let mut b = builder(vec![source("a", 6), source("b", 4), math, sink("s")]);
    connect(&mut b, "a", "out", "m", "a").unwrap();
    connect(&mut b, "b", "out", "m", "b").unwrap();
    connect(&mut b, "m", "out", "s", "dmx").unwrap();
    let error = b.build(true).unwrap_err();
    let error = error.as_connect().unwrap();
    assert_eq!(error.problem, ConnectProblem::Count);
    assert_eq!(
        error.message,
        "Math inputs must have one element count, or one of them 1, got a=6, b=4"
    );
    assert_eq!(&*error.edge.as_ref().unwrap().source, "b");
}

// TestUnresolved

#[test]
fn test_a_source_without_a_count_is_refused_on_its_connection() {
    let mut b = builder(vec![
        Mock::with_out("a", OutputPortSpec::new(&MATRIX)),
        Mock::counted("b", 1),
    ]);
    connect(&mut b, "a", "out", "b", "in").unwrap();
    let error = b.build(true).unwrap_err();
    let error = error.as_connect().unwrap();
    assert!(error.message.starts_with("Element count unknown: a.out"));
    assert_eq!(&*error.edge.as_ref().unwrap().source, "a");
}

#[test]
fn test_an_unconnected_port_needs_no_count() {
    builder(vec![Mock::with_out("a", OutputPortSpec::new(&MATRIX))])
        .build(true)
        .unwrap();
}

#[test]
fn test_a_cycle_closed_by_a_counted_back_edge_resolves() {
    let mut b = builder(vec![
        Mock::with_out("a", OutputPortSpec::new(&MATRIX).same_as(&["in"])),
        Mock::counted("b", 3),
    ]);
    connect(&mut b, "a", "out", "b", "in").unwrap();
    connect(&mut b, "b", "out", "a", "in").unwrap();
    let plan = b.build(true).unwrap();
    assert_eq!(plan.output_counts[&key("a", "out")], 3);
}

#[test]
fn test_a_cycle_whose_counts_only_follow_each_other_is_refused() {
    let mut b = builder(vec![
        Mock::with_out("a", OutputPortSpec::new(&MATRIX).same_as(&["in"])),
        Mock::with_out("b", OutputPortSpec::new(&MATRIX).same_as(&["in"])),
    ]);
    connect(&mut b, "a", "out", "b", "in").unwrap();
    connect(&mut b, "b", "out", "a", "in").unwrap();
    let error = b.build(true).unwrap_err();
    assert!(
        error.to_string().contains("Element count unknown"),
        "{error}"
    );
}

#[test]
fn test_a_hook_gets_each_inputs_count_and_components() {
    let seen = recorder();
    let record = Arc::clone(&seen);
    let hooked = Mock::with_out("h", OutputPortSpec::new(&MATRIX)).hook(move |inputs| {
        record.lock().unwrap().push(inputs["in"]);
        Ok([("out".to_string(), sizes(Some(2), None))].into())
    });
    let mut b = builder(vec![
        Mock::with_out(
            "a",
            OutputPortSpec::new(&MATRIX).count(fixed(4)).components(3),
        ),
        hooked,
        Mock::counted("z", 1),
    ]);
    connect(&mut b, "a", "out", "h", "in").unwrap();
    connect(&mut b, "h", "out", "z", "in").unwrap();
    let plan = b.build(true).unwrap();
    assert_eq!(
        *seen.lock().unwrap().last().unwrap(),
        InputSize {
            count: Some(4),
            components: Some(3)
        }
    );
    assert_eq!(plan.input_counts[&key("z", "in")], 2);
}

// TestHookCountPrecedence

fn grows(id: &str) -> Mock {
    Mock::with_out(id, OutputPortSpec::new(&MATRIX).same_as(&["in"])).hook(|inputs| {
        let size = inputs["in"];
        Ok([(
            "out".to_string(),
            sizes(size.count.map(|c| c + 2), size.components),
        )]
        .into())
    })
}

#[test]
fn test_a_same_as_output_whose_hook_gives_a_count_gets_that_count_and_the_inputs_type() {
    let build = |reader: Mock, port: &str| {
        let id = reader_id(&reader);
        let mut b = builder(vec![
            Mock::with_out("a", OutputPortSpec::new(&OKLAB).count(fixed(3))),
            grows("g"),
            reader,
        ]);
        connect(&mut b, "a", "out", "g", "in").unwrap();
        connect(&mut b, "g", "out", &id, port).unwrap();
        b.build(true)
    };
    let plan = build(Mock::counted("z", 1), "in").unwrap();
    assert_eq!(plan.output_counts[&key("g", "out")], 5);
    assert_eq!(plan.input_counts[&key("z", "in")], 5);
    // A port taking sRGB only (HueStats' input) refuses what g passes on: OKLab
    let stats = Mock::new("stats", vec![("input", InputPortSpec::new(&RGB))], vec![]);
    let error = build(stats, "input").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("g.out passes on OklabColorPayload"),
        "{error}"
    );
}

fn reader_id(node: &Mock) -> String {
    use rasl_graph::Node;
    node.id().to_string()
}

#[test]
fn test_a_hook_count_of_none_leaves_same_as_its_inputs_count_and_a_fixed_count_wins() {
    let unknown = |id: &str, out: OutputPortSpec| {
        Mock::with_out(id, out).hook(|_| Ok([("out".to_string(), sizes(None, None))].into()))
    };
    let mut b = builder(vec![
        Mock::counted("a", 3),
        unknown("u", OutputPortSpec::new(&MATRIX).same_as(&["in"])),
        unknown(
            "f",
            OutputPortSpec::new(&MATRIX)
                .same_as(&["in"])
                .count(fixed(7)),
        ),
    ]);
    connect(&mut b, "a", "out", "u", "in").unwrap();
    connect(&mut b, "u", "out", "f", "in").unwrap();
    let plan = b.build(true).unwrap();
    assert_eq!(plan.output_counts[&key("u", "out")], 3);
    assert_eq!(plan.output_counts[&key("f", "out")], 7);
}

// TestHookWidthBeatsFollowedInput

fn widest(id: &str) -> Mock {
    Mock::new(
        id,
        vec![
            ("a", InputPortSpec::new(&MATRIX)),
            ("b", InputPortSpec::new(&MATRIX)),
        ],
        vec![("out", OutputPortSpec::new(&MATRIX).same_as(&["a", "b"]))],
    )
    .hook(|inputs| {
        let pick = |f: fn(&InputSize) -> Option<usize>| {
            let (a, b) = (f(&inputs["a"]), f(&inputs["b"]));
            a.max(b)
        };
        Ok([(
            "out".to_string(),
            sizes(pick(|s| s.count), pick(|s| s.components)),
        )]
        .into())
    })
}

fn rgb_in(id: &str) -> Mock {
    Mock::new(id, vec![("input", InputPortSpec::new(&RGB))], vec![])
}

#[test]
fn test_a_pass_through_is_as_wide_as_its_hook_says_not_as_the_input_it_follows() {
    let mut b = builder(vec![
        Mock::with_out(
            "one",
            OutputPortSpec::new(&MATRIX).count(fixed(1)).components(1),
        ),
        Mock::with_out(
            "rows",
            OutputPortSpec::new(&MATRIX).count(fixed(2)).components(3),
        ),
        widest("m"),
        rgb_in("t"),
    ]);
    connect(&mut b, "one", "out", "m", "a").unwrap();
    connect(&mut b, "rows", "out", "m", "b").unwrap();
    connect(&mut b, "m", "out", "t", "input").unwrap();
    let plan = b.build(true).unwrap();
    assert_eq!(plan.output_counts[&key("m", "out")], 2);
}

#[test]
fn test_two_wide_rows_into_a_three_wide_port_are_still_refused() {
    let mut b = builder(vec![
        Mock::with_out(
            "one",
            OutputPortSpec::new(&MATRIX).count(fixed(1)).components(1),
        ),
        Mock::with_out(
            "rows",
            OutputPortSpec::new(&MATRIX).count(fixed(2)).components(2),
        ),
        widest("m"),
        rgb_in("t"),
    ]);
    connect(&mut b, "one", "out", "m", "a").unwrap();
    connect(&mut b, "rows", "out", "m", "b").unwrap();
    connect(&mut b, "m", "out", "t", "input").unwrap();
    let error = b.build(true).unwrap_err();
    assert!(error.to_string().contains("Component mismatch"), "{error}");
}

// Not in the Python tests: a graph input passes a width on, and a mismatch is placed on
// the outside connect line, outermost graph input first.
#[test]
fn a_width_carried_in_through_a_graph_input_is_refused_on_the_outside_edge() {
    let mut b = rasl_graph::GraphBuilder::new();
    b.add_node(
        Mock::with_out(
            "rows",
            OutputPortSpec::new(&MATRIX).count(fixed(2)).components(2),
        )
        .boxed(),
    )
    .unwrap();
    b.add_node(Box::new(rasl_graph::GraphInputNode::new("t/level")))
        .unwrap();
    b.add_node(rgb_in("inner").boxed()).unwrap();
    connect(&mut b, "rows", "out", "t/level", "in").unwrap();
    connect(&mut b, "t/level", "out", "inner", "input").unwrap();
    let error = b.build(true).unwrap_err();
    let error = error.as_connect().unwrap();
    assert_eq!(error.problem, ConnectProblem::Components);
    assert_eq!(&*error.edge.as_ref().unwrap().source, "rows");
    assert_eq!(
        error.message,
        "Component mismatch: rows.out emits 2 columns, passed on by graph input t/level, but inner.input takes RgbColorPayload (3 components)"
    );
}

#[test]
fn output_shapes_report_types_and_widths_without_checking() {
    let mut b = builder(vec![
        Mock::with_out("lab", OutputPortSpec::new(&OKLAB).count(fixed(2))),
        Mock::with_out("f", OutputPortSpec::new(&MATRIX).same_as(&["in"])),
    ]);
    connect(&mut b, "lab", "out", "f", "in").unwrap();
    let shapes = b.output_shapes();
    assert_eq!(shapes[&key("f", "out")], (Some(&OKLAB), Some(3)));
    let _: BTreeMap<_, _> = shapes;
    let _ = PortSpecs::<InputPortSpec>::empty();
}

/// Review of PR 38: a source slice starting past a count resolved at build supplies a
/// negative count, worded as Python words it.
#[test]
fn test_a_source_slice_past_a_resolved_count_supplies_a_negative_count() {
    let mut b = builder(vec![
        Mock::ported(
            "src",
            Some(OutputPortSpec::new(&MATRIX).count(fixed(4))),
            None,
        ),
        Mock::ported(
            "mid",
            Some(OutputPortSpec::new(&MATRIX).same_as(&["in"])),
            None,
        ),
        Mock::ported("b", None, None),
    ]);
    connect(&mut b, "src", "out", "mid", "in").unwrap();
    b.connect(
        "mid",
        "out",
        "b",
        "in",
        slice(6, None),
        slice(0, Some(2)),
        1,
        None,
    )
    .unwrap();
    let err = b.build(false).unwrap_err();
    assert_eq!(
        err.to_string(),
        "Count mismatch: mid.out[6~] supplies -2 elements, but b.in[0~2] takes 2"
    );
    let connect = err.as_connect().unwrap();
    assert_eq!((connect.supplied, connect.takes), (Some(-2), Some(2)));
}

/// Python's version loads Waveform, Math, Color and Reshape; the graph's rule is that a
/// hook's output passes on its width (`OutputSize.components`), so a hook after it can
/// regroup: Math-, Color- and Reshape-like test nodes with the same hooks.
#[test]
fn test_a_computed_output_passes_on_its_width() {
    let math = Mock::new(
        "m",
        vec![
            ("a", InputPortSpec::new(&MATRIX)),
            ("b", InputPortSpec::new(&MATRIX)),
        ],
        vec![("out", OutputPortSpec::new(&MATRIX))],
    )
    .hook(|inputs| {
        let (a, b) = (inputs["a"], inputs["b"]);
        let count = a.count.zip(b.count).map(|(x, y)| x.max(y));
        Ok([("out".to_string(), sizes(count, a.components))].into())
    });
    let regroup = |id: &str, port: &'static str| {
        Mock::with_out(id, OutputPortSpec::new(&MATRIX)).hook(move |inputs| {
            let input = inputs["in"];
            let values = input.count.zip(input.components.or(Some(1)));
            let count = values.map(|(rows, comps)| rows * comps / 3);
            Ok([(port.to_string(), sizes(count, Some(3)))].into())
        })
    };
    let mut b = builder(vec![
        source("w", 9),
        source("half", 1),
        math,
        regroup("rgb", "out"),
        regroup("r", "out"),
        sink("s1"),
        sink("s2"),
    ]);
    connect(&mut b, "w", "out", "m", "a").unwrap();
    connect(&mut b, "half", "out", "m", "b").unwrap();
    connect(&mut b, "m", "out", "rgb", "in").unwrap();
    connect(&mut b, "m", "out", "r", "in").unwrap();
    connect(&mut b, "rgb", "out", "s1", "dmx").unwrap();
    connect(&mut b, "r", "out", "s2", "dmx").unwrap();
    let plan = b.build(false).unwrap();
    assert_eq!(plan.output_counts[&key("m", "out")], 9);
    assert_eq!(plan.output_counts[&key("rgb", "out")], 3);
    assert_eq!(plan.output_counts[&key("r", "out")], 3);
    assert_eq!(plan.input_counts[&key("s1", "dmx")], 3);
}

/// Python's version loads Compose, literal, Allocate, ConsoleSink and the hue nodes; the
/// graph's rules are that a same_as output with its own fixed count keeps that count and
/// passes on its input's type, which a port taking sRGB only then refuses.
#[test]
fn test_allocate_s_out_has_its_count_and_the_type_and_width_of_colors() {
    let build = |count: usize, reader: Mock, port: &'static str| {
        let id = reader_id(&reader);
        let allocate = Mock::new(
            "lights",
            vec![
                ("colors", InputPortSpec::new(&MATRIX)),
                ("shares", InputPortSpec::new(&MATRIX)),
            ],
            vec![(
                "out",
                OutputPortSpec::new(&MATRIX)
                    .same_as(&["colors"])
                    .count(fixed(count)),
            )],
        );
        let mut b = builder(vec![
            Mock::with_out("lab", OutputPortSpec::new(&OKLAB).count(fixed(2))),
            source("weights", 2),
            allocate,
            reader,
        ]);
        connect(&mut b, "lab", "out", "lights", "colors").unwrap();
        connect(&mut b, "weights", "out", "lights", "shares").unwrap();
        connect(&mut b, "lights", "out", &id, port).unwrap();
        b.build(false)
    };
    let plan = build(7, sink("s"), "dmx").unwrap();
    assert_eq!(plan.output_counts[&key("lights", "out")], 7);
    assert_eq!(plan.input_counts[&key("s", "dmx")], 7);
    assert_eq!(
        plan.output_types[&key("lights", "out")].class_name,
        "OklabColorPayload"
    );
    let distance = Mock::new("d", vec![("a", InputPortSpec::new(&RGB))], vec![]);
    let error = build(362, distance, "a").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("lights.out passes on OklabColorPayload from its 'colors' input"),
        "{error}"
    );
}
