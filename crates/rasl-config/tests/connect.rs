//! Ported from Python's `tests/config/test_connect.py`: channel slicing in connect
//! directives, and connection errors placed on their lines. Test names are Python's.
//!
//! Python's tests build real node types; these build test types with the same ports
//! (`common`): `TestChannels` for `SineSource`/`Waveform`/`cron` (one output `out` of
//! `output_channels` elements), `TestDmx` for `ConsoleSink` (one input `dmx`), `TestFollow`
//! for `Smooth` (count follows the input), `TestTwoIn` for a node with no default input.
//! Not ported: `TestEdgeWithSlices` (rasl-graph's `Edge`, S4's tests) and
//! `test_a_sacn_universe_defaults_to_its_dmx_output` (needs the device crate's node).

mod common;

use std::sync::Arc;

use rasl_config::parse_config;
use rasl_config::structure::parse_port_ref;
use rasl_graph::errors::{ConnectProblem, Endpoint};
use rasl_graph::{Edge, ExecutionPlan, Slice};

fn plan(text: &str) -> ExecutionPlan {
    parse_config(text).unwrap_or_else(|e| panic!("{e}"))
}

fn edges_from<'p>(plan: &'p ExecutionPlan, node: &str) -> &'p [Edge] {
    plan.adjacency
        .iter()
        .find(|(id, _)| &**id == node)
        .map_or(&[], |(_, edges)| edges.as_slice())
}

fn slice(start: usize, end: Option<usize>) -> Option<Slice> {
    Some(Slice { start, end })
}

fn endpoint(node: &str, port: &str) -> Endpoint {
    Endpoint {
        node: node.into(),
        port: Some(port.into()),
        slice: None,
    }
}

// ── TestParsePortWithSlice ──────────────────────────────────────────

#[test]
fn test_no_slice() {
    let r = parse_port_ref("node.dmx").unwrap();
    assert_eq!(r.port.as_deref(), Some("dmx"));
    assert_eq!(r.slice, None);
}

#[test]
fn test_range_slice() {
    let r = parse_port_ref("node.out[0:151]").unwrap();
    assert_eq!(r.port.as_deref(), Some("out"));
    assert_eq!(r.slice, slice(0, Some(151)));
}

#[test]
fn test_open_ended_slice() {
    let r = parse_port_ref("node.out[100:]").unwrap();
    assert_eq!(r.port.as_deref(), Some("out"));
    assert_eq!(r.slice, slice(100, None));
}

#[test]
fn test_single_index_slice() {
    let r = parse_port_ref("node.out[5:]").unwrap();
    assert_eq!(r.port.as_deref(), Some("out"));
    assert_eq!(r.slice, slice(5, None));
}

// ── TestConfigParserWithSlices ──────────────────────────────────────

#[test]
fn test_parse_nested_sliced_connect() {
    let p = plan(
        "graph {\n    node TestChannels sine { output_channels 512; }\n\
         node TestDmx console {\n        connect sine[50~150] dmx[0~100];\n    }\n}\n",
    );
    let edge = &edges_from(&p, "sine")[0];
    assert_eq!(edge.source_slice, slice(50, Some(150)));
    assert_eq!(edge.target_slice, slice(0, Some(100)));
}

#[test]
fn test_parse_multiple_sliced_connects() {
    let p = plan(
        "graph {\n    node TestChannels sine { output_channels 512; }\n\
         node TestDmx console {\n        connect sine[0~100] dmx[0~100];\n        \
         connect sine[0~100] dmx[100~200];\n    }\n}\n",
    );
    let edges = edges_from(&p, "sine");
    assert_eq!(edges.len(), 2);
    assert_eq!(edges[0].source_slice, slice(0, Some(100)));
    assert_eq!(edges[0].target_slice, slice(0, Some(100)));
    assert_eq!(edges[1].source_slice, slice(0, Some(100)));
    assert_eq!(edges[1].target_slice, slice(100, Some(200)));
}

// ── TestRepeatWithoutSlices ─────────────────────────────────────────

#[test]
fn test_parse_repeat_without_slices_creates_single_edge_with_repeat() {
    let p = plan(
        "graph {\n    node TestChannels src { output_channels 3; }\n\
         node TestDmx sink {\n        fps 1;\n        connect src { repeat 3; }\n    }\n}\n",
    );
    let edges = edges_from(&p, "src");
    assert_eq!(edges.len(), 1);
    assert_eq!((edges[0].source_slice, edges[0].target_slice), (None, None));
    assert_eq!(edges[0].repeat, 3);
}

#[test]
fn test_parse_repeat_until_without_slices_creates_single_edge() {
    let p = plan(
        "graph {\n    node TestChannels src { output_channels 3; }\n\
         node TestDmx sink {\n        fps 1;\n        connect src { repeat_until 10; }\n    }\n}\n",
    );
    let edges = edges_from(&p, "src");
    assert_eq!(edges.len(), 1);
    assert_eq!((edges[0].source_slice, edges[0].target_slice), (None, None));
    assert_eq!(edges[0].repeat, 1);
    assert_eq!(edges[0].repeat_until, Some(10));
}

#[test]
fn test_repeat_until_with_slices_raises() {
    let e = parse_config(
        "graph {\n    node TestChannels wave { output_channels 512; }\n\
         node TestDmx sink {\n        fps 1;\n        connect wave[0~100] { repeat_until 200; }\n    }\n}\n",
    )
    .unwrap_err();
    assert!(
        e.to_string().contains("repeat_until is only supported"),
        "{e}"
    );
}

// ── TestConnectErrorsArePlaced ──────────────────────────────────────

#[test]
fn test_a_slice_out_of_range_is_a_config_error_on_its_connect_line() {
    let e = parse_config(
        "\ngraph {\n    node TestChannels minute;\n    node TestDmx sink {\n        fps 1;\n        \
         connect minute[0~4];\n    }\n}\n",
    )
    .unwrap_err();
    assert!(
        e.to_string().contains(
            "Node 'sink': Slice [0:4] is out of range for port minute.out, which has 1 elements"
        ),
        "{e}"
    );
    assert_eq!(e.line, 6);
}

#[test]
fn test_two_connections_into_one_port_are_a_config_error_on_its_connect_line() {
    let e = parse_config(
        "\ngraph {\n    node TestChannels minute;\n    node TestChannels hour;\n    \
         node TestDmx sink {\n        fps 1;\n        connect minute;\n        connect hour;\n    }\n}\n",
    )
    .unwrap_err();
    assert!(
        e.to_string()
            .contains("Node 'sink': Overlapping connections into sink.dmx: hour.out writes"),
        "{e}"
    );
    assert_eq!(e.line, 8);
    let c = e.connection.as_ref().expect("the graph's error");
    assert_eq!(c.problem, ConnectProblem::Overlap);
    assert_eq!(c.source, endpoint("hour", "out"));
    assert_eq!(c.target, endpoint("sink", "dmx"));
    assert_eq!(c.other.as_ref(), Some(&endpoint("minute", "out")));
    assert_eq!(
        (c.rows, c.other_rows),
        (Some((0, Some(1))), Some((0, Some(1))))
    );
}

#[test]
fn test_a_repeat_of_a_source_of_unknown_length_is_a_config_error() {
    let e = parse_config(
        "\ngraph {\n    node TestFollow hue {}\n    node TestDmx sink {\n        fps 1;\n        \
         connect hue[2~] dmx[0~] { repeat 3; }\n    }\n}\n",
    )
    .unwrap_err();
    assert!(
        e.to_string()
            .contains("Node 'sink': Element count unknown: hue.output"),
        "{e}"
    );
}

#[test]
fn test_a_repeat_of_a_source_with_a_count_from_config_loads() {
    let p = plan(
        "graph {\n    node TestChannels hue { output_channels 4; }\n    node TestDmx sink {\n        \
         fps 1;\n        connect hue[2~] dmx[0~] { repeat 3; }\n    }\n}\n",
    );
    assert_eq!(
        p.input_counts.get(&(Arc::from("sink"), Arc::from("dmx"))),
        Some(&6)
    );
}

#[test]
fn test_a_repeat_into_a_target_slice_is_one_edge() {
    let p = plan(
        "graph {\n    node TestChannels quads { output_channels 4; }\n    node TestDmx sink {\n        \
         fps 1;\n        connect quads[0~1] dmx[0~33] { repeat 33; }\n        \
         connect quads[1~3] dmx[33~43] { repeat 5; }\n        \
         connect quads[2~] dmx[43~47] { repeat 2; }\n    }\n}\n",
    );
    let edges: Vec<_> = edges_from(&p, "quads")
        .iter()
        .map(|e| (e.source_slice, e.target_slice, e.repeat))
        .collect();
    assert_eq!(
        edges,
        [
            (slice(0, Some(1)), slice(0, Some(33)), 33),
            (slice(1, Some(3)), slice(33, Some(43)), 5),
            (slice(2, Some(4)), slice(43, Some(47)), 2),
        ]
    );
    assert_eq!(
        p.input_counts.get(&(Arc::from("sink"), Arc::from("dmx"))),
        Some(&47)
    );
}

#[test]
fn test_a_repeat_too_large_to_count_is_a_config_error() {
    let e = parse_config(
        "\ngraph {\n    node TestChannels quads { output_channels 4; }\n    node TestDmx sink {\n        \
         fps 1;\n        connect quads[0~4] dmx[0~4] { repeat 4611686018427387904; }\n    }\n}\n",
    )
    .unwrap_err();
    assert!(e.to_string().contains("is too large"), "{e}");
    assert_eq!(e.line, 6);
}

/// What the end should mean is open (rasl-awz); until then every copy is written.
#[test]
fn test_the_end_of_a_target_slice_does_not_bound_the_copies() {
    let p = plan(
        "graph {\n    node TestChannels quads { output_channels 4; }\n    node TestDmx sink {\n        \
         fps 1;\n        connect quads[0~3] dmx[0~3] { repeat 2; }\n    }\n}\n",
    );
    let edges = edges_from(&p, "quads");
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].target_slice, slice(0, Some(6)));
}

#[test]
fn test_an_unknown_source_node_is_a_config_error_on_its_connect_line() {
    let e = parse_config(
        "\ngraph {\n    node TestDmx sink {\n        fps 1;\n        connect nowhere;\n    }\n}\n",
    )
    .unwrap_err();
    assert!(
        e.to_string()
            .contains("Node 'sink': Unknown source node 'nowhere'"),
        "{e}"
    );
    assert_eq!(e.line, 5);
}

#[test]
fn test_an_unknown_source_port_is_a_config_error_naming_the_ports() {
    let e = parse_config(
        "\ngraph {\n    node TestChannels hue {\n        output_channels 4;\n    }\n    \
         node TestDmx sink {\n        fps 1;\n        connect hue.nope;\n    }\n}\n",
    )
    .unwrap_err();
    assert!(
        e.to_string()
            .contains("Node 'sink': Node 'hue' has no output port 'nope'. Available: "),
        "{e}"
    );
    assert_eq!(e.line, 8);
}

#[test]
fn test_a_missing_default_port_says_which_node() {
    let e = parse_config(
        "\ngraph {\n    node TestChannels wave {\n        output_channels 3;\n    }\n    \
         node TestTwoIn calm {\n        connect wave;\n    }\n}\n",
    )
    .unwrap_err();
    assert!(
        e.to_string().contains("Node 'calm': No default port"),
        "{e}"
    );
    assert_eq!(e.line, 7);
}

// ── TestNotSliceableIsPlaced ────────────────────────────────────────

#[test]
fn test_a_sliced_counter_is_a_config_error_on_its_connect_line() {
    let e = parse_config(
        "\ngraph {\n    node TestCounterSource count;\n    node TestMatrixOrCounterSink sink {\n        \
         connect count dmx[0~1];\n    }\n}\n",
    )
    .unwrap_err();
    assert!(
        e.to_string()
            .contains("rasl/connect: Node 'sink': Not sliceable: count.out emits RollingCounter"),
        "{e}"
    );
    assert_eq!(e.line, 5);
    assert_eq!(
        e.connection.as_ref().unwrap().problem,
        ConnectProblem::NotSliceable
    );
}

#[test]
fn test_a_second_connection_beside_a_counter_is_a_config_error() {
    let e = parse_config(
        "\ngraph {\n    node TestCounterSource count;\n    node TestChannels minute;\n    \
         node TestMatrixOrCounterSink sink {\n        connect count;\n        connect minute dmx[4~5];\n    }\n}\n",
    )
    .unwrap_err();
    assert!(e.to_string().contains("cannot share sink.dmx"), "{e}");
    assert_eq!(e.line, 7);
    assert_eq!(
        e.connection.as_ref().unwrap().problem,
        ConnectProblem::NotSliceable
    );
}

#[test]
fn test_one_unsliced_counter_loads() {
    plan("graph {\n    node TestCounterSource count;\n    node TestMatrixOrCounterSink sink { connect count; }\n}\n");
}

// ── TestEdgeWithSlices ──────────────────────────────────────────────

fn edge(source: &str, sport: &str, target: &str, tport: &str) -> Edge {
    Edge {
        source: Arc::from(source),
        source_port: Arc::from(sport),
        target: Arc::from(target),
        target_port: Arc::from(tport),
        source_slice: None,
        target_slice: None,
        repeat: 1,
        repeat_until: None,
    }
}

#[test]
fn test_edge_without_slices() {
    let e = edge("sine", "dmx", "console", "dmx");
    assert_eq!((e.source_slice, e.target_slice), (None, None));
}

#[test]
fn test_edge_with_slices() {
    let e = Edge {
        source_slice: slice(0, Some(151)),
        target_slice: slice(0, Some(151)),
        ..edge("twinkle", "out", "sink", "universe0")
    };
    assert_eq!(e.source_slice, slice(0, Some(151)));
    assert_eq!(e.target_slice, slice(0, Some(151)));
}

#[test]
fn test_a_sacn_universe_defaults_to_its_dmx_output() {
    let p = plan(
        "graph {\n    node TestUniverse input {\n        universe 1;\n    }\n    \
         node TestDmx sink {\n        fps 1;\n        connect input;\n    }\n}\n",
    );
    assert_eq!(&*edges_from(&p, "input")[0].source_port, "dmx");
}
