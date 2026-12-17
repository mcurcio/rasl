//! Ported from Python's `tests/config/test_required_settings.py`: a param that feeds a
//! required inner setting is a required setting of its type. Test names are Python's.
//!
//! Python's `Threshold` (requires `level`; `measure` and `below_for` optional) is `TestNeeds`
//! here, `Waveform` is `TestWave`, `Color` (requires its model, written after the id) is
//! `TestModel`. Not ported: `TestTheView` (the editor's view, not the config stream).
//! `TestDeepNesting` checks the result only: Python counts calls through a monkeypatch.

mod common;

use std::collections::BTreeSet;

use common::{diagnostics, tree};
use rasl_config::expand::{expand, expand_type};
use rasl_config::structure::{read_graph_lines, required_settings};
use rasl_config::{parse_config, ConfigError};

const GATE: &str = "\
graph Gate {
    input a;
    param lvl th.level;
    param how th.measure;
    param after th.below_for;
    node TestNeeds th { below_for 2s; connect a; }
    output out th;
}
graph {
    node TestWave w;
    node Gate g { lvl 0.5; connect w; }
}
";

fn door() -> String {
    GATE.replace(
        "graph {\n",
        "graph Door {\n    input a;\n    param level inner.lvl;\n    node Gate inner { connect a; }\n    \
         output out inner;\n}\ngraph {\n",
    )
    .replace("node Gate g { lvl 0.5; connect w; }", "node Door d { level 0.25; connect w; }")
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| n.to_string()).collect()
}

fn required(text: &str, type_name: &str) -> BTreeSet<String> {
    let t = tree(text);
    let lines = read_graph_lines(&t).unwrap_or_else(|e| panic!("{e}"));
    required_settings(type_name, &lines.types)
}

fn error(text: &str) -> ConfigError {
    match parse_config(text) {
        Ok(_) => panic!("expected a ConfigError"),
        Err(e) => e,
    }
}

fn messages(e: &ConfigError) -> Vec<String> {
    e.diagnostics.iter().map(|d| d.message.clone()).collect()
}

// ── TestTheRule ─────────────────────────────────────────────────────

#[test]
fn test_a_param_feeding_a_required_inner_setting_the_graph_leaves_empty_is_required() {
    assert_eq!(required(GATE, "Gate"), set(&["lvl"]));
}

#[test]
fn test_a_param_feeding_an_optional_or_given_setting_stays_optional() {
    let text = GATE.replace("node TestNeeds th {", "node TestNeeds th { level 0.4;");
    assert_eq!(required(&text, "Gate"), set(&[]));
}

#[test]
fn test_a_value_written_after_the_inner_nodes_id_counts_as_given() {
    let text = "graph Tint { param model c.model; node TestModel c oklch; output out c; }\n\
                graph { node Tint t; }\n";
    assert_eq!(required(text, "Tint"), set(&[]));
}

#[test]
fn test_through_a_type_inside_a_type_the_inner_types_required_param_counts() {
    let text = door();
    assert_eq!(required(&text, "Door"), set(&["level"]));
    let given = text.replace(
        "node Gate inner { connect a; }",
        "node Gate inner { lvl 0.1; connect a; }",
    );
    assert_eq!(required(&given, "Door"), set(&[]));
}

#[test]
fn test_a_param_whose_second_target_feeds_a_required_setting_is_required() {
    let text = "graph Both {\n    param lvl w.fps th.level;\n    node TestWave w;\n    \
                node TestNeeds th;\n    output out th;\n}\ngraph { node Both b { lvl 0.5; } }\n";
    assert_eq!(required(text, "Both"), set(&["lvl"]));
}

#[test]
fn test_a_registered_types_required_settings_are_its_configs_but_its_id() {
    assert_eq!(required_settings("TestNeeds", &[]), set(&["level"]));
    assert_eq!(required_settings("TestWave", &[]), set(&[]));
}

// ── TestTheBuild ────────────────────────────────────────────────────

#[test]
fn test_a_node_that_gives_the_required_setting_builds() {
    let plan = parse_config(GATE).unwrap_or_else(|e| panic!("{e}"));
    assert!(plan.nodes().contains("g/th"));
}

#[test]
fn test_a_node_that_omits_it_is_refused_on_its_own_line_naming_the_types_setting() {
    let e = error(&GATE.replace(
        "node Gate g { lvl 0.5; connect w; }",
        "node Gate g { connect w; }",
    ));
    assert_eq!(
        diagnostics(&e),
        [(
            "rasl/invalid-node".to_string(),
            11,
            "Node 'g' of type Gate is missing required setting 'lvl'".to_string()
        )]
    );
}

#[test]
fn test_an_optional_param_may_be_left_out() {
    assert!(parse_config(GATE).unwrap().nodes().contains("g/th"));
}

#[test]
fn test_through_a_type_inside_a_type() {
    let text = door();
    assert!(parse_config(&text)
        .unwrap_or_else(|e| panic!("{e}"))
        .nodes()
        .contains("d/inner/th"));
    let e = error(&text.replace(
        "node Door d { level 0.25; connect w; }",
        "node Door d { connect w; }",
    ));
    assert_eq!(
        messages(&e),
        ["Node 'd' of type Door is missing required setting 'level'"]
    );
}

#[test]
fn test_a_type_inside_a_type_left_without_it_is_refused_in_the_types_graph() {
    let text = door()
        .replace("    param level inner.lvl;\n", "")
        .replace("{ level 0.25; connect w; }", "{ connect w; }");
    let t = tree(&text);
    let lines = read_graph_lines(&t).unwrap();
    let door = lines.graph_type("Door").unwrap();
    let problems: Vec<String> = expand_type(&lines, door)
        .problems
        .iter()
        .map(|p| p.message.clone())
        .collect();
    assert_eq!(
        problems,
        ["Node 'inner' of type Gate is missing required setting 'lvl'"]
    );
    let Err(e) = expand(&lines) else {
        panic!("expected an error")
    };
    assert!(
        e.to_string()
            .contains("Node 'd/inner' of type Gate is missing required setting 'lvl'"),
        "{e}"
    );
}

#[test]
fn test_a_fan_out_param_left_out_is_reported_once_and_its_types_view_has_no_problem() {
    let text = GATE
        .replace(
            "graph {\n",
            "graph Pair {\n    input a;\n    param lvl x.lvl y.lvl;\n    node Gate x { connect a; }\n    \
             node Gate y { connect a; }\n    output out x;\n}\ngraph {\n",
        )
        .replace("node Gate g { lvl 0.5; connect w; }", "node Pair p { connect w; }");
    let e = error(&text);
    assert_eq!(
        messages(&e),
        ["Node 'p' of type Pair is missing required setting 'lvl'"]
    );
    let t = tree(&text);
    let lines = read_graph_lines(&t).unwrap();
    assert!(expand_type(&lines, lines.graph_type("Pair").unwrap())
        .problems
        .is_empty());
}

// ── TestDeepNesting ─────────────────────────────────────────────────

#[test]
fn test_each_types_required_settings_are_worked_out_once_per_call() {
    // Python counts calls; here a depth that would take far too long were the rule exponential
    // in the paths through the types (width^depth = 4^12) finishes at once.
    let (depth, width) = (12, 4);
    let params: String = (0..width)
        .map(|i| format!("param p{i} th.level; "))
        .collect();
    let mut text = format!(
        "graph L0 {{ input a; {params}node TestNeeds th {{ connect a; }} output out th; }}\n"
    );
    for level in 1..=depth {
        let params: String = (0..width).map(|i| format!("param p{i} n.p{i}; ")).collect();
        text += &format!(
            "graph L{level} {{ input a; {params}node L{} n {{ connect a; }} output out n; }}\n",
            level - 1
        );
    }
    text += "graph { node TestWave w; }\n";
    let expected: BTreeSet<String> = (0..width).map(|i| format!("p{i}")).collect();
    let started = std::time::Instant::now();
    assert_eq!(required(&text, &format!("L{depth}")), expected);
    assert!(
        started.elapsed().as_secs() < 2,
        "took {:?}",
        started.elapsed()
    );
}
