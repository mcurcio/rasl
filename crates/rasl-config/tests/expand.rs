//! Port of `tests/config/test_expand.py`: nodes of graph types as plan nodes.

mod common;

use common::*;
use rasl_config::expand::{
    expand, expand_type, path_id, ConnectScope, Expansion, OutputTarget, PlanNodeKind,
};
use rasl_config::node_directive::node_settings;
use rasl_config::structure::{read_graph_lines, GraphLines, PortRef};
use rasl_config::Rendered;
use rasl_graph::errors::ErrorClass;

const VIEW: &str = r#"graph VideoView {
    param universe receive.universe;
    param smoothing smooth.smooth_period;
    node SacnUniverse receive { universe 1; channels 3; }
    node Smooth smooth { smooth_period 1s; connect receive input; }
    output out smooth;
    output raw receive;
}
graph {
    node VideoView left { universe 7; smoothing 250ms; }
    node ConsoleSink sink { connect left dmx[0~3]; connect left.raw dmx[3~6]; }
}
"#;

fn with_lines<T>(text: &str, run: impl FnOnce(&GraphLines<'_>) -> T) -> T {
    let tree: Rendered = tree(text);
    let lines = read_graph_lines(&tree).unwrap_or_else(|e| panic!("{e}"));
    run(&lines)
}

fn with_expansion<T>(text: &str, run: impl FnOnce(&Expansion<'_>) -> T) -> T {
    with_lines(text, |lines| {
        run(&expand(lines).unwrap_or_else(|e| panic!("{e}")))
    })
}

fn reference(node: &str, port: Option<&str>) -> PortRef {
    PortRef {
        node: Some(node.into()),
        port: port.map(String::from),
        slice: None,
    }
}

fn target(path: &str) -> OutputTarget {
    OutputTarget {
        path_id: path.into(),
        port: None,
    }
}

fn pairs(found: &[(String, String)]) -> Vec<(&str, &str)> {
    found
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect()
}

#[test]
fn test_path_ids_join_owner_and_inner_id() {
    assert_eq!(path_id("left", "smooth"), "left/smooth");
}

#[test]
fn test_a_node_of_a_graph_type_runs_as_its_types_nodes() {
    with_expansion(VIEW, |expansion| {
        let found: Vec<(&str, &str, &str)> = expansion
            .nodes
            .iter()
            .map(|n| (n.path_id.as_str(), n.type_name.as_str(), n.owner.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                ("left/receive", "SacnUniverse", "left"),
                ("left/smooth", "Smooth", "left"),
                ("sink", "ConsoleSink", "sink"),
            ]
        );
        let left = expansion.of_type("left").unwrap();
        assert_eq!(expansion.plan_ids("left"), ["left/receive", "left/smooth"]);
        assert_eq!(
            left.outputs,
            [
                ("out".to_string(), target("left/smooth")),
                ("raw".to_string(), target("left/receive")),
            ]
        );
        assert_eq!(expansion.plan_ids("left"), ["left/receive", "left/smooth"]);
        assert_eq!(expansion.plan_ids("sink"), ["sink"]);
        // errors about an inner node are placed on its owner's node line
        assert_eq!(
            expansion.node("left/receive").unwrap().place,
            left.line.directive
        );
    });
}

#[test]
fn test_settings_become_param_values_of_the_inner_nodes_they_name() {
    with_expansion(VIEW, |expansion| {
        let of = |id: &str| -> Vec<(String, String)> {
            expansion
                .node(id)
                .unwrap()
                .params
                .iter()
                .map(|v| (v.key.clone(), v.directive.name().to_string()))
                .collect()
        };
        assert_eq!(pairs(&of("left/receive")), [("universe", "universe")]);
        assert_eq!(pairs(&of("left/smooth")), [("smooth_period", "smoothing")]);
    });
}

#[test]
fn test_scopes_resolve_names_to_plan_ids() {
    with_expansion(VIEW, |expansion| {
        let sink = expansion
            .connect_blocks
            .iter()
            .find(|b| b.node == "sink")
            .unwrap();
        assert!(sink.place.is_none());
        let scope = expansion.scope(&sink.scope);
        assert_eq!(
            scope.source(&reference("left", None)).unwrap(),
            reference("left/smooth", None)
        );
        assert_eq!(
            scope.source(&reference("left", Some("raw"))).unwrap(),
            reference("left/receive", None)
        );
        assert_eq!(
            scope
                .source(&reference("left", Some("nope")))
                .unwrap_err()
                .class,
            ErrorClass::Value
        );
        assert_eq!(
            scope.source(&reference("nowhere", None)).unwrap_err().class,
            ErrorClass::Key
        );

        let inner = expansion
            .connect_blocks
            .iter()
            .find(|b| b.node == "left/smooth")
            .unwrap();
        assert_eq!(
            inner.place,
            Some(expansion.of_type("left").unwrap().line.directive)
        );
        let scope = expansion.scope(&inner.scope);
        assert_eq!(
            scope.source(&reference("receive", None)).unwrap(),
            reference("left/receive", None)
        );
        assert_eq!(
            scope.target(Some("input")).unwrap(),
            ("left/smooth".to_string(), Some("input".to_string()))
        );
    });
}

#[test]
fn test_a_setting_with_no_param_and_values_after_the_id_are_errors() {
    let text = VIEW.replace(
        "node VideoView left { universe 7; smoothing 250ms; }",
        "node VideoView left extra {\n        brightness 2;\n    }",
    );
    let t = tree(&text);
    let lines = read_graph_lines(&t).unwrap();
    let found = diagnostics(&expand(&lines).unwrap_err());
    let at: Vec<(&str, usize)> = found.iter().map(|(c, l, _)| (c.as_str(), *l)).collect();
    assert_eq!(at, [("rasl/node-syntax", 10), ("rasl/invalid-node", 11)]);
    assert!(found[1].2.contains("its settings: universe, smoothing"));
}

const BLEND: &str = r#"graph Blend {
    input a;
    input b;
    param amount mix.mix;
    node Math mix { operation lerp; connect a a; connect b b; }
    output out mix;
}
graph Room {
    param amount left.amount;
    node Blend left { amount 0.5; }
    output out left;
}
graph {
    node Waveform a;
    node Waveform colour;
    node Room room { amount 0.25; }
    node Blend tint { connect a[0~3] a; connect colour b { repeat 2; } }
}
"#;

mod inputs {
    use super::*;

    #[test]
    fn test_each_input_is_a_plan_node_under_the_nodes_path_id() {
        with_expansion(BLEND, |expansion| {
            let tint = expansion.of_type("tint").unwrap();
            assert_eq!(pairs(&tint.inputs), [("a", "tint/a"), ("b", "tint/b")]);
            assert_eq!(expansion.plan_ids("tint"), ["tint/a", "tint/b", "tint/mix"]);
            let found = expansion.node("tint/a").unwrap();
            assert_eq!(
                (found.kind, found.type_name.as_str(), found.owner.as_str()),
                (PlanNodeKind::Input, "", "tint")
            );
            assert_eq!(found.place, tint.line.directive);
        });
    }

    #[test]
    fn test_an_outside_connect_fills_the_input_it_names_the_first_by_default() {
        with_expansion(BLEND, |expansion| {
            let tint = expansion
                .connect_blocks
                .iter()
                .find(|b| b.node == "tint")
                .unwrap();
            assert!(tint.place.is_none());
            let scope = expansion.scope(&tint.scope);
            let input = |id: &str| (id.to_string(), Some("in".to_string()));
            assert_eq!(scope.target(None).unwrap(), input("tint/a"));
            assert_eq!(scope.target(Some("b")).unwrap(), input("tint/b"));
            let error = scope.target(Some("c")).unwrap_err();
            assert_eq!(error.class, ErrorClass::Value);
            assert!(
                error.message.contains("no input port 'c'"),
                "{}",
                error.message
            );
        });
    }

    #[test]
    fn test_an_inner_line_reads_its_own_nodes_input_not_a_running_node_of_that_name() {
        with_expansion(BLEND, |expansion| {
            let mix = expansion
                .connect_blocks
                .iter()
                .find(|b| b.node == "tint/mix")
                .unwrap();
            let scope = expansion.scope(&mix.scope);
            assert_eq!(
                scope.source(&reference("a", None)).unwrap(),
                reference("tint/a", None)
            );
            assert_eq!(
                scope.target(Some("b")).unwrap(),
                ("tint/mix".to_string(), Some("b".to_string()))
            );
        });
    }
}

mod types_inside_types {
    use super::*;

    #[test]
    fn test_path_ids_reach_every_depth() {
        with_expansion(BLEND, |expansion| {
            assert_eq!(
                expansion.plan_ids("room"),
                ["room/left/a", "room/left/b", "room/left/mix"]
            );
            let mut ids: Vec<&str> = expansion.of_type.iter().map(|n| n.id.as_str()).collect();
            ids.sort();
            assert_eq!(ids, ["room", "room/left", "tint"]);
            let left = expansion.of_type("room/left").unwrap();
            assert_eq!(
                pairs(&left.inputs),
                [("a", "room/left/a"), ("b", "room/left/b")]
            );
            assert_eq!(
                expansion.of_type("room").unwrap().outputs,
                [("out".to_string(), target("room/left/mix"))]
            );
            assert_eq!(expansion.node("room/left/mix").unwrap().owner, "room");
        });
    }

    #[test]
    fn test_a_param_reaches_through_a_type_inside_a_type() {
        with_expansion(BLEND, |expansion| {
            let mix = expansion.node("room/left/mix").unwrap();
            // room's own setting wins over the value Room's graph gives left
            assert_eq!(mix.params.len(), 1);
            assert_eq!(
                (
                    mix.params[0].key.as_str(),
                    mix.params[0].directive.values()[0].text.as_str()
                ),
                ("mix", "0.25")
            );
        });
    }

    #[test]
    fn test_without_a_setting_the_type_graphs_value_is_given() {
        let text = BLEND.replace("node Room room { amount 0.25; }", "node Room room;");
        with_expansion(&text, |expansion| {
            let mix = expansion.node("room/left/mix").unwrap();
            assert_eq!(mix.params.len(), 1);
            assert_eq!(mix.params[0].directive.values()[0].text, "0.5");
        });
    }
}

const ROOM: &str = r#"graph Blend {
    input a;
    param amount mix.mix;
    node Math mix { operation lerp; connect a a; }
    output out mix;
}
graph Room {
    input level;
    node Blend left { amount 0.5; connect level; }
    node Blend right { nope 1; }
    output out left;
}
graph {
    node Waveform w;
}
"#;

#[test]
fn test_a_types_graph_expands_on_its_own_under_its_local_ids() {
    with_lines(ROOM, |lines| {
        let room = expand_type(lines, lines.graph_type("Room").unwrap());
        let found: Vec<(&str, PlanNodeKind)> = room
            .expansion
            .nodes
            .iter()
            .map(|n| (n.path_id.as_str(), n.kind))
            .collect();
        assert_eq!(
            found,
            [
                ("level", PlanNodeKind::Input),
                ("left/a", PlanNodeKind::Input),
                ("left/mix", PlanNodeKind::Node),
                ("right/a", PlanNodeKind::Input),
                ("right/mix", PlanNodeKind::Node),
            ]
        );
        assert_eq!(pairs(&room.inputs), [("level", "level")]);
        assert_eq!(room.outputs, [("out".to_string(), target("left/mix"))]);
        let problems: Vec<&str> = room.problems.iter().map(|p| p.message.as_str()).collect();
        assert_eq!(problems, ["Invalid config for node 'right': Blend has no setting 'nope' (its settings: amount)"]);
        let blend = expand_type(lines, lines.graph_type("Blend").unwrap());
        assert_eq!(blend.outputs, [("out".to_string(), target("mix"))]);
    });
}

/// Python's PICK, with the test type `TestSat` for HueHistogram and Accent.
const PICK: &str = r#"graph Pick {
    param ms a.min_saturation b.min_saturation;
    node TestSat a { min_saturation 0.1; }
    node TestSat b;
    output table a;
    output accent b;
}
graph Room {
    param level inner.ms;
    node Pick inner;
    output table inner;
}
graph {
    node Pick p { ms 0.2; }
    node Room r { level 0.3; }
}
"#;

mod param_fan_out {
    use super::*;

    fn min_saturation(text: &str, node_id: &str) -> Option<f64> {
        with_lines(text, |lines| {
            let expansion = expand(lines).unwrap();
            let node = expansion.node(node_id).unwrap();
            let settings = node_settings(
                &node.type_name,
                &node.path_id,
                node.directive,
                lines.tree,
                &node.params,
            )
            .unwrap();
            settings
                .config
                .get("min_saturation")
                .and_then(|v| v.as_f64())
        })
    }

    #[test]
    fn test_a_written_setting_reaches_every_target() {
        assert_eq!(min_saturation(PICK, "p/a"), Some(0.2));
        assert_eq!(min_saturation(PICK, "p/b"), Some(0.2));
    }

    #[test]
    fn test_through_a_type_inside_a_type_it_reaches_both_leaves() {
        assert_eq!(min_saturation(PICK, "r/inner/a"), Some(0.3));
        assert_eq!(min_saturation(PICK, "r/inner/b"), Some(0.3));
    }

    #[test]
    fn test_without_a_setting_each_target_keeps_its_own_line() {
        let text = PICK.replace("node Pick p { ms 0.2; }", "node Pick p;");
        assert_eq!(min_saturation(&text, "p/a"), Some(0.1));
        // no value: the node type's default applies when it is built
        assert_eq!(min_saturation(&text, "p/b"), None);
    }
}
