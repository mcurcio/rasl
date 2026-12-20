//! Edits of `clock { rate <r>; connect <node>[.<port>]; }` blocks (`Edit::SetClockRate`,
//! `RemoveClockRate`, `SetClockInput`, `RemoveClockInput`), scoped like every edit: the
//! running graph, or a graph type's body sent with its name. The build refuses what it
//! refuses in a file written by hand; `clock_sources` says where each graph's rate is written.

mod common;

use std::path::{Path, PathBuf};

use common::{codes, Dir};
use rasl_config::build::load_config;
use rasl_config::edit::{ConfigEditor, Edit, EditError, EditResult};
use rasl_config::view::{clock_sources, describe_config, ClockSource, RateHome};
use rasl_nodes as _;

const TYPES: &str = "\
graph Glow {
    input level;
    node Waveform wave { output_channels 3; fps 10; }
    node Smooth smooth { smooth_period 1s; connect wave input; connect level reset; }
    output out smooth;
}
graph Pair {
    node Glow inner;
    output out inner;
}
";

const ROOT: &str = "\
@include \"types.conf\";
graph {
    node Waveform wave { output_channels 1; }
    node Glow left { connect wave; }
    node Pair pair;
    node ConsoleSink sink { connect left dmx[0~3]; connect pair dmx[3~6]; }
}
";

fn root(name: &str) -> (Dir, PathBuf) {
    let dir = Dir::new(name);
    dir.write("types.conf", TYPES);
    let path = dir.write("rasl.conf", ROOT);
    (dir, path)
}

fn apply(path: &Path, edits: &[Edit], graph_type: Option<&str>) -> Result<EditResult, EditError> {
    let editor = ConfigEditor::new(path);
    editor.apply(edits, &editor.version().unwrap(), graph_type)
}

fn saved(path: &Path, edits: &[Edit], graph_type: Option<&str>) -> EditResult {
    let result = apply(path, edits, graph_type).unwrap();
    assert!(result.ok, "{:?}", result.error);
    assert!(!result.saved.is_empty());
    result
}

/// What the build says of the batch (nothing saved).
fn build_codes(path: &Path, edits: &[Edit], graph_type: Option<&str>) -> Vec<String> {
    let result = apply(path, edits, graph_type).unwrap();
    assert!(!result.ok && result.saved.is_empty(), "{result:?}");
    codes(result.error.as_ref().unwrap())
}

fn rate(node: Option<&str>, rate: &str) -> Edit {
    Edit::SetClockRate {
        node: node.map(str::to_owned),
        rate: rate.into(),
    }
}

fn sources(path: &Path) -> Vec<ClockSource> {
    clock_sources(&describe_config(path).unwrap())
}

fn source<'a>(sources: &'a [ClockSource], graph: &str) -> &'a ClockSource {
    sources
        .iter()
        .find(|s| s.graph == graph)
        .unwrap_or_else(|| panic!("no clock '{graph}' in {sources:?}"))
}

/// The plan's clocks as (name, rate).
fn plan_rates(path: &Path) -> Vec<(String, f64)> {
    load_config(path)
        .unwrap()
        .clocks
        .iter()
        .map(|c| (c.name.to_string(), c.rate))
        .collect()
}

#[test]
fn every_clock_says_where_its_rate_is_written() {
    let (dir, path) = root("clock-sources");
    let found = sources(&path);
    let graphs: Vec<&str> = found.iter().map(|s| s.graph.as_str()).collect();
    assert_eq!(graphs, ["", "left", "pair", "pair/inner"]);
    for s in &found {
        assert_eq!((s.rate, s.written_at), (1.0, RateHome::Nowhere), "{s:?}");
    }
    let inner = source(&found, "pair/inner");
    assert_eq!(
        (inner.type_name.as_deref(), inner.node.as_deref()),
        (Some("Pair"), Some("inner")),
        "written nowhere: the node line an edit would write it on, in Pair's body"
    );
    assert_eq!(source(&found, "left").type_name, None);
    assert_eq!(source(&found, "").node, None);
    drop(dir);
}

#[test]
fn the_shows_rate_is_set_in_a_new_block_then_on_its_line_then_removed() {
    let (dir, path) = root("clock-show");
    saved(&path, &[rate(None, "0.5")], None);
    let text = dir.read("rasl.conf");
    assert!(
        text.contains("graph {\n    clock {\n        rate 0.5;\n    }\n    node Waveform wave"),
        "{text}"
    );
    assert_eq!(plan_rates(&path)[0], (String::new(), 0.5));
    let show = source(&sources(&path), "").clone();
    assert_eq!((show.rate, show.written_at), (0.5, RateHome::Graph));
    saved(&path, &[rate(None, "2")], None);
    assert!(dir.read("rasl.conf").contains("        rate 2;\n"));
    assert_eq!(plan_rates(&path)[0].1, 2.0);
    saved(&path, &[Edit::RemoveClockRate { node: None }], None);
    assert_eq!(
        dir.read("rasl.conf"),
        ROOT,
        "the block it was alone in goes too"
    );
    assert_eq!(source(&sources(&path), "").written_at, RateHome::Nowhere);
}

/// A clock edit sent with a graph type's name writes in that type's body: the default rate
/// of every node of the type, wherever it runs.
#[test]
fn a_clock_edit_in_a_types_body_writes_there() {
    let (dir, path) = root("clock-type");
    let result = saved(&path, &[rate(None, "0.25")], Some("Glow"));
    assert_eq!(result.nodes_of_type, ["left", "pair"]);
    assert_eq!(
        dir.read("rasl.conf"),
        ROOT,
        "the running graph is untouched"
    );
    let types = dir.read("types.conf");
    assert!(
        types.contains("graph Glow {\n    clock {\n        rate 0.25;\n    }\n    input level;"),
        "{types}"
    );
    let found = sources(&path);
    for graph in ["left", "pair/inner"] {
        let s = source(&found, graph);
        assert_eq!(
            (
                s.rate,
                s.written_at,
                s.type_name.as_deref(),
                s.node.as_deref()
            ),
            (0.25, RateHome::Type, Some("Glow"), None),
            "{graph}"
        );
    }
    assert_eq!(source(&found, "pair").written_at, RateHome::Nowhere);
    let rates = plan_rates(&path);
    assert!(rates.contains(&("left".into(), 0.25)) && rates.contains(&("pair/inner".into(), 0.25)));
    // A nested graph's node line in a type's body: its rate wins over the type's default
    saved(&path, &[rate(Some("inner"), "3")], Some("Pair"));
    let inner = source(&sources(&path), "pair/inner").clone();
    assert_eq!(
        (inner.rate, inner.written_at, inner.type_name.as_deref()),
        (3.0, RateHome::Node, Some("Pair"))
    );
    assert!(dir
        .read("types.conf")
        .contains("node Glow inner {\n        clock {\n            rate 3;"));
    // Removing the type's own rate leaves the node's
    saved(&path, &[Edit::RemoveClockRate { node: None }], Some("Glow"));
    assert_eq!(dir.read("types.conf").matches("clock").count(), 1);
}

#[test]
fn a_nested_graphs_node_takes_a_rate_and_a_live_input_in_one_block() {
    let (dir, path) = root("clock-node");
    saved(
        &path,
        &[
            rate(Some("left"), "2"),
            Edit::SetClockInput {
                node: "left".into(),
                source: "wave".into(),
            },
        ],
        None,
    );
    // Before the node's connect lines (its one-line block is opened where it was)
    let text = dir.read("rasl.conf");
    assert!(
        text.contains("node Glow left { clock {\n        rate 2;\n        connect wave;\n    }\n    connect wave; }"),
        "{text}"
    );
    let loaded = load_config(&path).unwrap();
    assert_eq!(loaded.clock_inputs.len(), 1);
    let left = source(&sources(&path), "left").clone();
    assert_eq!(
        (left.rate, left.written_at, left.node.as_deref()),
        (2.0, RateHome::Node, Some("left"))
    );
    // Another input replaces the line; removing the rate keeps the block for the input
    saved(
        &path,
        &[Edit::SetClockInput {
            node: "left".into(),
            source: "wave.out".into(),
        }],
        None,
    );
    saved(
        &path,
        &[Edit::RemoveClockRate {
            node: Some("left".into()),
        }],
        None,
    );
    let text = dir.read("rasl.conf");
    assert!(
        text.contains("clock {\n        connect wave.out;\n    }"),
        "{text}"
    );
    saved(
        &path,
        &[Edit::RemoveClockInput {
            node: "left".into(),
        }],
        None,
    );
    assert!(
        !dir.read("rasl.conf").contains("clock"),
        "the block it was alone in goes too"
    );
    assert!(load_config(&path).unwrap().clock_inputs.is_empty());
}

/// What the build refuses in a file written by hand, it refuses in an edit: nothing is
/// saved and the batch says why.
#[test]
fn the_build_refuses_what_it_refuses_by_hand() {
    let (dir, path) = root("clock-refused");
    // A node of a registered type runs on its graph's clock
    assert_eq!(
        build_codes(&path, &[rate(Some("wave"), "2")], None),
        ["rasl/clock-place"]
    );
    for bad in ["-1", "fast", "inf"] {
        assert_eq!(
            build_codes(&path, &[rate(None, bad)], None),
            ["rasl/clock-rate"],
            "{bad}"
        );
    }
    let input = |node: &str, source: &str| Edit::SetClockInput {
        node: node.into(),
        source: source.into(),
    };
    assert_eq!(
        build_codes(&path, &[input("wave", "left")], None),
        ["rasl/clock-place"]
    );
    // A live input names a node of the graph the node line is written in
    assert_eq!(
        build_codes(&path, &[input("inner", "wave")], Some("Pair")),
        ["rasl/graph-type-scope"]
    );
    assert_eq!(dir.read("rasl.conf"), ROOT);
    assert_eq!(dir.read("types.conf"), TYPES);
}

#[test]
fn removing_what_is_not_written_is_refused() {
    let (_dir, path) = root("clock-missing");
    let refused = |edits: &[Edit], graph_type: Option<&str>, wanted: &str| match apply(
        &path, edits, graph_type,
    ) {
        Err(EditError::Refused { message, .. }) => {
            assert!(message.contains(wanted), "{message:?} lacks {wanted:?}");
        }
        other => panic!("not refused: {other:?}"),
    };
    refused(
        &[Edit::RemoveClockRate { node: None }],
        None,
        "The show's clock has no line 'rate'",
    );
    refused(
        &[Edit::RemoveClockInput {
            node: "left".into(),
        }],
        None,
        "Node 'left' clock has no line 'connect'",
    );
    refused(
        &[Edit::RemoveClockRate { node: None }],
        Some("Glow"),
        "graph Glow's clock has no line 'rate'",
    );
    refused(
        &[rate(Some("nobody"), "1")],
        None,
        "No node 'nobody' in the graph",
    );
}
