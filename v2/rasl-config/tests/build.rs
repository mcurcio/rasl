//! Ported from Python's `tests/config/test_build.py`: building a plan from a config. Test
//! names are Python's.
//!
//! Python's tests build real node types; these build test types with the same shape
//! (`common`): `TestChannels` for `SineSource`/`Waveform` (output `out`), `TestDmx` for
//! `ConsoleSink` (input `dmx`), `TestSink` for a sink with input `input`, `TestFollow` for
//! `Smooth`, `TestNeeds` for a node with a required setting, `TestModel` for `Color`,
//! `TestBlend` for `Math` lerp, `TestRate` for `TestSettableRateSink`. Tests that check a real
//! node type's own settings or defaults are listed in `v2/parity/test-exemptions.txt`.

mod common;

use std::sync::Arc;

use common::{codes, TestNode};
use rasl_config::{load_config, parse_config, ConfigError};
use rasl_graph::errors::ConnectProblem;
use rasl_graph::{ExecutionPlan, Slice};
use serde_json::json;

fn plan(text: &str) -> ExecutionPlan {
    parse_config(text).unwrap_or_else(|e| panic!("{e}"))
}

fn error(text: &str) -> ConfigError {
    match parse_config(text) {
        Ok(_) => panic!("expected a ConfigError"),
        Err(e) => e,
    }
}

fn config_of(plan: &ExecutionPlan, id: &str) -> serde_json::Value {
    TestNode::in_plan(plan, id).config.clone()
}

fn ids(plan: &ExecutionPlan) -> Vec<String> {
    plan.nodes().ids().map(|id| id.to_string()).collect()
}

fn edges_from<'p>(plan: &'p ExecutionPlan, node: &str) -> &'p [rasl_graph::Edge] {
    plan.adjacency
        .iter()
        .find(|(id, _)| &**id == node)
        .map_or(&[], |(_, edges)| edges.as_slice())
}

type EdgeRow = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    usize,
);

/// The edges into `target`: (source, source port, target port, source rows, target rows, repeat).
fn edges_into(plan: &ExecutionPlan, target: &str) -> Vec<EdgeRow> {
    let rows = |s: Option<Slice>| {
        s.map(|s| {
            format!(
                "{}~{}",
                s.start,
                s.end.map(|e| e.to_string()).unwrap_or_default()
            )
        })
    };
    let mut found: Vec<EdgeRow> = plan
        .adjacency
        .iter()
        .flat_map(|(_, edges)| edges)
        .filter(|e| &*e.target == target)
        .map(|e| {
            (
                e.source.to_string(),
                e.source_port.to_string(),
                e.target_port.to_string(),
                rows(e.source_slice),
                rows(e.target_slice),
                e.repeat,
            )
        })
        .collect();
    found.sort();
    found
}

fn row(s: &str, sp: &str, tp: &str, sr: Option<&str>, tr: Option<&str>, repeat: usize) -> EdgeRow {
    (
        s.into(),
        sp.into(),
        tp.into(),
        sr.map(Into::into),
        tr.map(Into::into),
        repeat,
    )
}

fn key(node: &str, port: &str) -> (Arc<str>, Arc<str>) {
    (Arc::from(node), Arc::from(port))
}

// ── TestParseConfig ─────────────────────────────────────────────────

#[test]
fn test_parse_simple_sine_source() {
    let p = plan("graph {\n    node TestChannels sine {\n        output_channels 512;\n        fps 30;\n    }\n}\n");
    assert_eq!(p.nodes().len(), 1);
    assert!(p.nodes().contains("sine"));
    assert_eq!(p.nodes().get("sine").unwrap().id(), "sine");
    let config = config_of(&p, "sine");
    assert_eq!(
        (&config["output_channels"], &config["fps"]),
        (&json!(512), &json!(30))
    );
}

#[test]
fn test_parse_sacn_universe_requires_a_universe() {
    let e = error("graph {\n    node TestNeeds u {\n        ports [a];\n    }\n}\n");
    assert!(e.to_string().contains("level"), "{e}");
}

#[test]
fn test_parse_connections() {
    let p = plan(
        "graph {\n    node TestChannels sine { output_channels 512; }\n    \
         node TestDmx console {\n        connect sine dmx;\n    }\n}\n",
    );
    let edges = edges_from(&p, "sine");
    assert_eq!(edges.len(), 1);
    let e = &edges[0];
    assert_eq!(
        (&*e.source, &*e.source_port, &*e.target, &*e.target_port),
        ("sine", "out", "console", "dmx")
    );
}

#[test]
fn test_parse_unknown_node_type_raises() {
    let e = error("graph {\n    node UnknownType foo {\n    }\n}\n");
    assert!(e.to_string().contains("Unknown node type"), "{e}");
}

#[test]
fn test_parse_no_rasl_block_raises() {
    let e = error("other {\n    node TestChannels sine {}\n}\n");
    assert!(e.to_string().contains("No 'graph' block"), "{e}");
}

#[test]
fn test_errors_are_placed_in_the_config() {
    let e = error("graph {\n    node NonExistentNode test {}\n}\n");
    assert_eq!(e.message, "Unknown node type 'NonExistentNode'");
    assert_eq!(e.line, 2);
    assert_eq!(
        e.to_string(),
        "config:2:5: rasl/unknown-node: Unknown node type 'NonExistentNode'\n    \
         node NonExistentNode test {}\n    ^^^^"
    );
}

#[test]
fn test_invalid_field_is_placed_on_its_directive() {
    let e = error("graph {\n    node TestChannels sine {\n        fps 30;\n        output_channels many;\n    }\n}\n");
    assert!(
        e.to_string().contains("Invalid config for node 'sine'"),
        "{e}"
    );
    assert_eq!(e.line, 4);
    assert_eq!(codes(&e), ["rasl/invalid-node"]);
}

#[test]
fn test_parse_with_metadata() {
    let p = plan(
        "graph {\n    node TestChannels sine {\n        metadata \"colorSpace=rgb\";\n    }\n}\n",
    );
    assert_eq!(
        config_of(&p, "sine")["metadata"],
        json!({"colorSpace": "rgb"})
    );
}

#[test]
fn test_parse_legacy_type_syntax() {
    let p = plan("graph {\n    node sine {\n        type TestChannels;\n        output_channels 256;\n    }\n}\n");
    assert!(p.nodes().contains("sine"));
    assert_eq!(config_of(&p, "sine")["output_channels"], json!(256));
}

#[test]
fn test_parse_node_aliases() {
    let p = plan("graph {\n    node TestSmoothing calm {\n        alpha 0.5;\n    }\n}\n");
    assert!(p.nodes().contains("calm"));
}

// ── TestDefaultPorts ────────────────────────────────────────────────

#[test]
fn test_default_input_port() {
    let p = plan("graph {\n    node TestChannels sine {}\n    node TestDmx console {\n        connect sine;\n    }\n}\n");
    assert_eq!(&*edges_from(&p, "sine")[0].target_port, "dmx");
}

#[test]
fn test_nested_connect_uses_current_node_as_target() {
    let p = plan("graph {\n    node TestChannels sine {}\n    node TestDmx console {\n        connect sine;\n    }\n}\n");
    let edge = &edges_from(&p, "sine")[0];
    assert_eq!((&*edge.target, &*edge.target_port), ("console", "dmx"));
}

// ── TestValuesAfterTheNodeName ──────────────────────────────────────

#[test]
fn test_a_node_type_that_takes_none_refuses_them() {
    let e = error("graph {\n    node TestSmooth soft extra { }\n}\n");
    assert!(
        e.to_string()
            .contains("this node type takes no values after its name"),
        "{e}"
    );
    assert_eq!(e.line, 2);
}

#[test]
fn test_color_takes_its_model() {
    let p = plan("graph {\n    node TestModel c oklch { }\n}\n");
    assert_eq!(config_of(&p, "c")["model"], json!("oklch"));
}

#[test]
fn test_color_refuses_a_second_value() {
    let e = error("graph {\n    node TestModel c oklch extra { }\n}\n");
    assert!(
        e.to_string()
            .contains("a TestModel node takes one value after its name"),
        "{e}"
    );
}

// ── TestRepeatedBlocks ──────────────────────────────────────────────

#[test]
fn test_one_block_fills_a_list_field_like_several_do() {
    let one = plan("graph {\n    node TestNeeds s { level 1; universe { id 1; size 10; } }\n}\n");
    let two = plan("graph {\n    node TestNeeds s { level 1; universe { id 1; size 10; } universe { id 2; } }\n}\n");
    assert_eq!(
        config_of(&one, "s")["universe"],
        json!([{"id": 1, "size": 10}])
    );
    assert_eq!(
        config_of(&two, "s")["universe"],
        json!([{"id": 1, "size": 10}, {"id": 2}])
    );
}

// ── TestPullRates ───────────────────────────────────────────────────

#[test]
fn test_a_bad_rate_from_settings_is_a_located_config_error() {
    // Python also refuses a rate of `inf`; Rust refuses inf and nan in every float setting
    // (owner, 2026-12-17: "refuse them"), so `hz inf` is an invalid setting instead.
    for hz in ["0", "-1"] {
        let e = error(&format!(
            "graph {{\n    node TestRate sink {{ hz {hz}; }}\n}}\n"
        ));
        assert!(
            e.to_string()
                .contains("rasl/rate: Node 'sink' declares a pull rate"),
            "{hz}: {e}"
        );
        assert_eq!(e.line, 2, "{hz}");
    }
}

#[test]
fn test_a_good_rate_loads() {
    plan("graph {\n    node TestRate sink { hz 30; }\n}\n");
}

// ── TestMetadata ────────────────────────────────────────────────────

fn md(body: &str) -> Result<serde_json::Value, ConfigError> {
    let p = parse_config(&format!(
        "graph {{\n    node TestDmx c {{ fps 1; {body} }}\n}}\n"
    ))?;
    Ok(config_of(&p, "c")["metadata"].clone())
}

#[test]
fn test_the_block_form() {
    assert_eq!(
        md("metadata { room den; zone \"2\"; }").unwrap(),
        json!({"room": "den", "zone": "2"})
    );
}

#[test]
fn test_the_string_form_still_works() {
    assert_eq!(
        md("metadata \"room=den\" \"zone=2\";").unwrap(),
        json!({"room": "den", "zone": "2"})
    );
}

#[test]
fn test_both_forms_merge() {
    assert_eq!(
        md("metadata \"room=den\"; metadata { zone 2; }").unwrap(),
        json!({"room": "den", "zone": "2"})
    );
}

#[test]
fn test_a_bad_entry_is_a_located_error() {
    for (body, message) in [
        (
            "metadata \"room=den\"; metadata { room hall; }",
            "metadata key 'room' is given twice",
        ),
        (
            "metadata { room den hall; }",
            "metadata entry 'room' takes exactly one value",
        ),
        (
            "metadata { room; }",
            "metadata entry 'room' takes exactly one value",
        ),
        (
            "metadata { room { name den; } }",
            "metadata entry 'room' takes exactly one value",
        ),
        (
            "metadata x { room den; }",
            "a metadata block takes no values on its own line",
        ),
    ] {
        let e = md(body).unwrap_err();
        assert!(e.to_string().contains(message), "{body}: {e}");
        assert_eq!(e.line, 2, "{body}");
    }
}

// ── TestRunningGraph ────────────────────────────────────────────────

fn targets(plan: &ExecutionPlan, source: &str) -> Vec<String> {
    edges_from(plan, source)
        .iter()
        .map(|e| e.target.to_string())
        .collect()
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("rasl-config-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn test_two_graph_blocks_run_as_one_graph() {
    let p = plan("graph { node TestWave a; }\ngraph { node TestSink s { connect a; } }\n");
    let mut found = ids(&p);
    found.sort();
    assert_eq!(found, ["a", "s"]);
    assert_eq!(targets(&p, "a"), ["s"]);
}

#[test]
fn test_a_graph_block_in_an_included_file_joins_the_running_graph() {
    let dir = temp_dir("join");
    std::fs::write(
        dir.join("more.conf"),
        "graph { node TestSink s { connect a; } }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("rasl.conf"),
        "graph { node TestWave a; }\n@include \"more.conf\";\n",
    )
    .unwrap();
    let p = load_config(dir.join("rasl.conf")).unwrap_or_else(|e| panic!("{e}"));
    let mut found = ids(&p);
    found.sort();
    assert_eq!(found, ["a", "s"]);
    assert_eq!(targets(&p, "a"), ["s"]);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn test_an_id_in_two_blocks_is_an_error_naming_both_places() {
    let dir = temp_dir("twice");
    std::fs::write(
        dir.join("more.conf"),
        "# more\ngraph {\n    node TestWave a;\n}\n",
    )
    .unwrap();
    let root = dir.join("rasl.conf");
    std::fs::write(
        &root,
        "graph {\n    node TestWave a;\n}\n@include \"more.conf\";\n",
    )
    .unwrap();
    let Err(e) = load_config(&root) else {
        panic!("expected an error")
    };
    let e = match e {
        rasl_config::LoadError::Config(e) => e,
        other => panic!("{other}"),
    };
    assert_eq!(codes(&e), ["rasl/duplicate-id"]);
    assert_eq!(
        e.message,
        format!("Node id 'a' is also written at {}:2", root.display())
    );
    assert!(
        e.to_string()
            .starts_with(&format!("{}:3:", dir.join("more.conf").display())),
        "{e}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn test_an_id_written_twice_in_one_block_is_placed_on_the_second() {
    let e = error("graph {\n    node TestWave a;\n    node TestSink a;\n}\n");
    assert_eq!(codes(&e), ["rasl/duplicate-id"]);
    assert_eq!(
        (e.line, e.message.as_str()),
        (3, "Node id 'a' is also written at config:2")
    );
}

#[test]
fn test_an_unknown_directive_in_a_graph_block_is_an_error() {
    let e = error("graph {\n    node TestWave a;\n    subgrph g { node TestWave w; }\n}\n");
    assert_eq!(codes(&e), ["rasl/unknown-directive"]);
    assert_eq!(e.line, 3);
    assert!(e.message.contains("'subgrph'"), "{e}");
}

#[test]
fn test_a_named_graph_is_a_node_type_not_a_running_graph() {
    let p = plan("graph Video {\n    node TestWave w;\n    output out w;\n}\ngraph {\n    node TestWave a;\n}\n");
    assert_eq!(ids(&p), ["a"]); // a type with no node of it runs nothing
}

// ── TestGraphTypes ──────────────────────────────────────────────────

const VIDEO_VIEW: &str = "\
graph VideoView {
    param universe receive.fps;
    param smoothing smooth.alpha;
    node TestChannels receive { fps 1; output_channels 3; }
    node TestFollow smooth { alpha 1; connect receive input; }
    output out smooth;
    output raw receive;
}
graph {
    node VideoView left { universe 7; smoothing 0.25; }
    node TestDmx sink { connect left dmx[0~3]; connect left.raw dmx[3~6]; }
}
";

#[test]
fn test_the_inner_nodes_run_under_path_ids_and_outputs_read_them() {
    let p = plan(VIDEO_VIEW);
    let mut found = ids(&p);
    found.sort();
    assert_eq!(found, ["left/receive", "left/smooth", "sink"]);
    let into_sink: Vec<(String, String)> = edges_into(&p, "sink")
        .into_iter()
        .map(|r| (r.0, r.1))
        .collect();
    assert_eq!(
        into_sink,
        [
            ("left/receive".to_string(), "out".to_string()),
            ("left/smooth".to_string(), "output".to_string())
        ]
    );
    let into_smooth: Vec<String> = edges_into(&p, "left/smooth")
        .into_iter()
        .map(|r| r.0)
        .collect();
    assert_eq!(into_smooth, ["left/receive"]);
}

#[test]
fn test_settings_replace_the_inner_settings_their_params_name() {
    let p = plan(VIDEO_VIEW);
    assert_eq!(config_of(&p, "left/receive")["fps"], json!(7));
    assert_eq!(config_of(&p, "left/smooth")["alpha"], json!(0.25));
    assert_eq!(p.nodes().get("left/smooth").unwrap().id(), "left/smooth");
}

#[test]
fn test_a_node_that_sets_no_param_keeps_the_types_value() {
    let p = plan(&VIDEO_VIEW.replace("{ universe 7; smoothing 0.25; }", "{ universe 7; }"));
    assert_eq!(config_of(&p, "left/smooth")["alpha"], json!(1));
}

#[test]
fn test_a_bad_param_value_is_placed_on_the_nodes_setting_line() {
    let text = VIDEO_VIEW.replace(
        "node VideoView left { universe 7; smoothing 0.25; }",
        "node VideoView left {\n        universe lots;\n        smoothing 0.25;\n    }",
    );
    let e = error(&text);
    assert_eq!(codes(&e), ["rasl/invalid-node"]);
    assert_eq!(e.line, 11);
    assert!(e.message.contains("left/receive"), "{e}");
}

#[test]
fn test_an_unknown_output_port_is_placed_on_the_connect_line() {
    let e = error(&VIDEO_VIEW.replace("connect left.raw dmx[3~6];", "connect left.nope dmx[3~6];"));
    assert_eq!(codes(&e), ["rasl/connect"]);
    assert_eq!(e.line, 11);
    assert_eq!(
        e.connection.as_ref().unwrap().problem,
        ConnectProblem::UnknownPort
    );
    assert!(e.message.contains("has no output port 'nope'"), "{e}");
}

#[test]
fn test_an_inner_connect_problem_is_placed_on_the_owners_line() {
    let e = error(&VIDEO_VIEW.replace("connect receive input;", "connect receive.nope input;"));
    assert_eq!(codes(&e), ["rasl/connect"]);
    assert_eq!(e.line, 10); // the owner's node line
    assert!(e.message.starts_with("Node 'left/smooth': "), "{e}");
    assert!(e.message.ends_with("(at config:5)"), "{e}"); // the inner line
}

// ── TestTheFullLanguage ─────────────────────────────────────────────

const BLEND: &str = "\
graph Blend {
    input a;
    input b;
    param amount mix.mix;
    node TestBlend mix { mix 0; connect a a; connect b b; }
    output out mix;
}
graph Room {
    node Blend left { amount 0.5; }
    output out left;
}
graph {
    node TestChannels wave { output_channels 8; }
    node TestChannels colour { output_channels 3; }
    node Room room;
    node Blend tint { connect wave[0~6] a; connect colour b { repeat 2; } }
}
";

#[test]
fn test_outside_connects_fill_inputs_with_their_rows_and_the_inner_lines_read_them() {
    let p = plan(BLEND);
    assert_eq!(
        edges_into(&p, "tint/a"),
        [row("wave", "out", "in", Some("0~6"), None, 1)]
    );
    assert_eq!(
        edges_into(&p, "tint/b"),
        [row("colour", "out", "in", None, None, 2)]
    );
    assert_eq!(
        edges_into(&p, "tint/mix"),
        [
            row("tint/a", "out", "a", None, None, 1),
            row("tint/b", "out", "b", None, None, 1)
        ]
    );
    assert_eq!(p.input_counts.get(&key("tint/a", "in")), Some(&6));
    assert_eq!(p.input_counts.get(&key("tint/b", "in")), Some(&6));
    assert_eq!(p.output_counts.get(&key("tint/a", "out")), Some(&6));
}

#[test]
fn test_a_connect_that_names_no_input_fills_the_first() {
    let p = plan(&BLEND.replace(
        "{ connect wave[0~6] a; connect colour b { repeat 2; } }",
        "{ connect wave; }",
    ));
    assert_eq!(
        edges_into(&p, "tint/a"),
        [row("wave", "out", "in", None, None, 1)]
    );
    assert!(edges_into(&p, "tint/b").is_empty());
}

#[test]
fn test_path_ids_reach_three_levels() {
    let p = plan(BLEND);
    for id in ["room/left/a", "room/left/b", "room/left/mix"] {
        assert!(p.nodes().contains(id), "{id}");
    }
    assert_eq!(config_of(&p, "room/left/mix")["mix"], json!(0.5));
    assert!(edges_into(&p, "room/left/mix").is_empty());
}

#[test]
fn test_an_unknown_input_is_placed_on_the_outside_connect_line() {
    let e = error(&BLEND.replace("connect colour b {", "connect colour c {"));
    assert_eq!(codes(&e), ["rasl/connect"]);
    assert_eq!(e.line, 16);
    assert_eq!(
        e.connection.as_ref().unwrap().problem,
        ConnectProblem::UnknownPort
    );
    assert_eq!(
        e.message,
        "Node 'tint': Blend has no input port 'c'. Available: ['a', 'b']"
    );
}

#[test]
fn test_a_slice_out_of_range_through_an_input_is_placed_on_the_outside_connect_line() {
    let e = error(&BLEND.replace("connect wave[0~6] a;", "connect wave[9~12] a;"));
    assert_eq!(codes(&e), ["rasl/connect"]);
    assert_eq!(e.line, 16);
    assert_eq!(
        e.connection.as_ref().unwrap().problem,
        ConnectProblem::SliceRange
    );
}

#[test]
fn test_rows_that_do_not_fit_inside_are_placed_on_the_nodes_line_naming_the_inner_node() {
    let e = error(&BLEND.replace("connect wave[0~6] a;", "connect wave[0~5] a;"));
    assert_eq!(codes(&e), ["rasl/connect"]);
    assert_eq!(e.line, 16);
    assert!(e.message.starts_with("Node 'tint/mix': "), "{e}");
    assert!(e.message.ends_with("(at config:5)"), "{e}");
}

#[test]
fn test_reading_a_node_of_a_type_with_no_outputs_says_so() {
    let e = error("graph Dark {\n    node TestWave w;\n}\ngraph {\n    node Dark d;\n    node TestSink s { connect d; }\n}\n");
    assert_eq!(codes(&e), ["rasl/connect"]);
    assert_eq!(e.line, 6);
    assert_eq!(
        e.message,
        "Node 's': Node 'd' has no output ports: Dark has no 'output' line"
    );
}

#[test]
fn test_a_type_that_uses_itself_is_an_error_not_a_recursion() {
    let e = error("graph Loop {\n    node Loop inner;\n}\ngraph {\n    node Loop l;\n}\n");
    assert_eq!(codes(&e), ["rasl/graph-type-cycle"]);
    assert_eq!(
        (e.line, e.message.as_str()),
        (1, "graph Loop uses itself: Loop -> Loop")
    );
}

#[test]
fn test_a_slash_in_a_written_id_is_an_error() {
    let e = error("graph {\n    node TestSmooth a/b;\n}\n");
    assert_eq!(codes(&e), ["rasl/node-id"]);
    assert_eq!(e.line, 2);
}

#[test]
fn test_a_type_named_like_a_built_in_node_type_names_its_class() {
    // Python names the class (`rasl.nodes.effects.smooth.SmoothNode`); Rust has no class
    // path to name, so the message names the registered type.
    let e = error("graph TestSmooth {\n    node TestWave w;\n    output out w;\n}\ngraph {\n    node TestSmooth s;\n}\n");
    assert_eq!(codes(&e), ["rasl/type-name-clash"]);
    assert_eq!(e.line, 1);
    assert!(e.message.contains("TestSmooth"), "{e}");
}

// ── Shape-only ports added after review ─────────────────────────────

#[test]
fn test_parse_invalid_config_field_raises() {
    // Python's SineSource refuses frequency_hz above 100; TestChannels refuses more than 4096 outputs
    let e =
        error("graph {\n    node TestChannels sine {\n        output_channels 9999;\n    }\n}\n");
    assert!(e.to_string().contains("output_channels"), "{e}");
}

#[test]
fn test_a_block_setting_given_through_a_param_keeps_its_block() {
    let p = plan(
        "graph Split {\n    param ports c.ports;\n    input a;\n    \
         node TestNeeds c { level 1; ports { h; s; l; } connect a; }\n    output out c;\n}\n\
         graph {\n    node TestChannels w;\n    node Split s { ports { l; s; h; } connect w; }\n}\n",
    );
    // Python's Compose reads the block as its port names; a test node keeps the block as given
    let ports = config_of(&p, "s/c")["ports"].clone();
    let names: Vec<&String> = ports.as_object().expect("the block").keys().collect();
    assert_eq!(names, ["l", "s", "h"]);
}

// ── TestAWidthThroughAGraphTypeInput ────────────────────────────────

const COUNT: &str = "\
graph Count {
    input slots;
    node TestMatrix table { rows 4; columns 1; }
    node TestSlotSum sums { connect table table; connect slots slots; }
    output out sums;
}
graph Outer {
    input s;
    node Count inner { connect s slots; }
    output out inner;
}
graph {
    node TestMatrix meter { rows 1; columns 3; }
    node Count c {
        connect meter slots;
    }
    node TestDmx show { fps 1; connect c; }
}
";

#[test]
fn test_the_right_width_loads() {
    assert_eq!(
        plan(COUNT).input_counts.get(&key("c/sums", "slots")),
        Some(&1)
    );
}

#[test]
fn test_a_wrong_width_is_placed_on_the_outside_connect_line() {
    let e = error(&COUNT.replace(
        "node TestMatrix meter { rows 1; columns 3; }",
        "node TestMatrix meter { rows 1; columns 2; }",
    ));
    assert_eq!(codes(&e), ["rasl/connect"]);
    assert_eq!(e.line, 15); // connect meter slots;
    let c = e.connection.as_ref().unwrap();
    assert_eq!(c.problem, ConnectProblem::Components);
    assert_eq!((c.supplied, c.takes), (Some(2), Some(3)));
    assert!(
        e.message.ends_with("meter.out emits 2 columns, passed on by graph input c/slots, but c/sums.slots takes rows of 3"),
        "{e}"
    );
}

#[test]
fn test_through_two_graph_type_inputs_too() {
    let text = COUNT
        .replace(
            "node TestMatrix meter { rows 1; columns 3; }",
            "node TestMatrix meter { rows 3; columns 1; }",
        )
        .replace("node Count c {", "node Outer c {")
        .replace("connect meter slots;", "connect meter s;");
    let e = error(&text);
    assert_eq!(e.line, 15);
    assert_eq!(
        e.connection.as_ref().unwrap().problem,
        ConnectProblem::Components
    );
    assert!(
        e.message.ends_with(
            "meter.out emits 1 columns, passed on by graph inputs c/s -> c/inner/slots, but c/inner/sums.slots takes rows of 3"
        ),
        "{e}"
    );
}

/// Not in Python, which accepts them: Rust refuses inf and nan in every float setting
/// (owner, 2026-12-17: "refuse them"), on the setting's line.
#[test]
fn non_finite_float_settings_are_refused() {
    for value in ["inf", "-inf", "nan", "NaN", "infinity", "1e999", "-1e999"] {
        for text in [
            format!("graph {{\n    node TestRate sink {{ hz {value}; }}\n}}\n"),
            format!("graph {{\n    node TestWave w {{ fps {value}; }}\n}}\n"),
        ] {
            let e = error(&text);
            assert_eq!(codes(&e), ["rasl/invalid-node"], "{value}: {e}");
            assert_eq!(e.line, 2, "{value}");
        }
    }
}
