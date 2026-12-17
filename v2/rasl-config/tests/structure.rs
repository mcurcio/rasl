//! Port of `tests/config/test_structure.py`: the one reader of graph lines.

mod common;

use common::*;
use rasl_config::document::use_origin;
use rasl_config::structure::{in_running_graph, read_graph_lines, ParamTarget};
use rasl_config::tree::Directive;

fn codes_of(text: &str) -> Vec<String> {
    codes(&read_graph_lines(&tree(text)).unwrap_err())
}

fn diagnostics_of(text: &str) -> Vec<(String, usize, String)> {
    diagnostics(&read_graph_lines(&tree(text)).unwrap_err())
}

fn lines_of(found: &[(String, usize, String)]) -> Vec<(&str, usize)> {
    found.iter().map(|(c, l, _)| (c.as_str(), *l)).collect()
}

fn walk<'t>(directive: Directive<'t>, out: &mut Vec<Directive<'t>>) {
    out.push(directive);
    if let Some(block) = directive.block() {
        for child in block.iter() {
            walk(child, out);
        }
    }
}

fn target(node: &str, key: &str) -> ParamTarget {
    ParamTarget {
        node: node.into(),
        key: key.into(),
    }
}

mod read_graph_lines_ {
    use super::*;

    #[test]
    fn test_every_unnamed_block_in_reading_order() {
        let t = tree(
            r#"graph { node Waveform a; }
ui { port 8080; }
graph { node ConsoleSink s; }
"#,
        );
        let lines = read_graph_lines(&t).unwrap();
        assert_eq!(lines.blocks.len(), 2);
        let found: Vec<(&str, &str)> = lines
            .nodes
            .iter()
            .map(|l| (l.id.as_str(), l.type_name.as_str()))
            .collect();
        assert_eq!(found, [("a", "Waveform"), ("s", "ConsoleSink")]);
        assert_eq!(lines.node("s"), Some(&lines.nodes[1]));
        assert!(lines.node("nope").is_none());
    }

    #[test]
    fn test_both_node_forms_are_read() {
        let t = tree(r#"graph { node w { type Waveform; } node Color c rgb; }"#);
        let lines = read_graph_lines(&t).unwrap();
        let found: Vec<(&str, &str)> = lines
            .nodes
            .iter()
            .map(|l| (l.id.as_str(), l.type_name.as_str()))
            .collect();
        assert_eq!(found, [("w", "Waveform"), ("c", "Color")]);
    }

    #[test]
    fn test_every_problem_is_reported_at_once() {
        let text = r#"graph Video { node Waveform v; input i v; }
graph {
    node Waveform a;
    group g;
    node;
    node ConsoleSink a;
}
graph one two { }
graph;
"#;
        assert_eq!(
            codes_of(text),
            [
                "rasl/graph-syntax",
                "rasl/graph-syntax",
                "rasl/graph-type-line",
                "rasl/unknown-directive",
                "rasl/node-syntax",
                "rasl/duplicate-id",
            ]
        );
    }

    #[test]
    fn test_a_nested_graph_is_an_unknown_directive() {
        assert_eq!(
            codes_of(r#"graph { graph { node Waveform a; } }"#),
            ["rasl/unknown-directive"]
        );
    }

    #[test]
    fn test_no_unnamed_block_is_no_graph() {
        assert_eq!(codes_of(r#"ui { port 8080; }"#), ["rasl/no-graph"]);
        assert_eq!(
            codes_of(r#"graph Video { node Waveform v; }"#),
            ["rasl/no-graph"]
        );
    }
}

mod in_running_graph_ {
    use super::*;

    #[test]
    fn test_only_nodes_directly_in_an_unnamed_top_level_block() {
        let t = tree(
            r#"graph Video { node Waveform inner; }
graph { node ConsoleSink s { node Waveform nested; } }
node Waveform top;
"#,
        );
        let mut all = Vec::new();
        for top in t.block().iter() {
            walk(top, &mut all);
        }
        let found: Vec<&str> = all
            .iter()
            .filter(|d| in_running_graph(d))
            .map(|d| d.values()[1].text.as_str())
            .collect();
        assert_eq!(found, ["s"]);
    }
}

mod use_origin_ {
    use super::*;

    #[test]
    fn test_the_outermost_use_names_the_written_line() {
        let t = tree(
            r#"@snippet one $n { node Waveform $n; }
@snippet two $n { @use one $n; }
graph {
    node Waveform plain;
    @use two made;
}
"#,
        );
        let lines = read_graph_lines(&t).unwrap();
        let (plain, made) = (&lines.nodes[0], &lines.nodes[1]);
        assert!(use_origin(&plain.directive.origin().via).is_none());
        let origin = use_origin(&made.directive.origin().via).unwrap();
        assert_eq!(origin.snippet, "two");
        let text = t.document_text("config").unwrap();
        assert_eq!(
            (origin.path.as_str(), origin.offset),
            ("config", text.find("@use two").unwrap())
        );
    }
}

mod graph_types {
    use super::*;

    #[test]
    fn test_a_named_graph_is_read_as_a_node_type() {
        let t = tree(
            r#"graph Pulse {
    param rate wave.fps;
    node Waveform wave { fps 30; }
    node Smooth smooth { connect wave input; }
    output out smooth;
    output raw wave.output;
}
graph { node Pulse p; }
"#,
        );
        let lines = read_graph_lines(&t).unwrap();
        let pulse = lines.graph_type("Pulse").unwrap();
        let ids: Vec<&str> = pulse.nodes.iter().map(|l| l.id.as_str()).collect();
        assert_eq!(ids, ["wave", "smooth"]);
        let params: Vec<(&str, Vec<ParamTarget>)> = pulse
            .params
            .iter()
            .map(|p| (p.name.as_str(), p.targets.clone()))
            .collect();
        assert_eq!(params, [("rate", vec![target("wave", "fps")])]);
        let outputs: Vec<(&str, &str, Option<&str>)> = pulse
            .outputs
            .iter()
            .map(|o| (o.name.as_str(), o.node.as_str(), o.port.as_deref()))
            .collect();
        assert_eq!(
            outputs,
            [("out", "smooth", None), ("raw", "wave", Some("output"))]
        );
        assert_eq!(pulse.node("smooth"), Some(&pulse.nodes[1]));
        let nodes: Vec<(&str, &str)> = lines
            .nodes
            .iter()
            .map(|l| (l.id.as_str(), l.type_name.as_str()))
            .collect();
        assert_eq!(nodes, [("p", "Pulse")]);
    }

    #[test]
    fn test_param_and_output_lines_that_do_not_read() {
        let found = diagnostics_of(
            r#"graph Pulse {
    node Waveform wave;
    param rate;
    param rate wave;
    param rate other.fps;
    param fps wave.fps;
    param fps wave.output_channels;
    output out wave[0~3];
    output out wave;
    output out wave;
    output raw nowhere;
}
graph { node Waveform a; }
"#,
        );
        let expected: Vec<(&str, usize)> = [3, 4, 5, 7, 8, 10, 11]
            .iter()
            .map(|l| ("rasl/graph-type-line", *l))
            .collect();
        assert_eq!(lines_of(&found), expected);
        assert!(found
            .last()
            .unwrap()
            .2
            .contains("'nowhere' is not a node of this graph"));
    }

    #[test]
    fn test_a_param_line_gives_one_setting_to_each_of_its_targets_in_order() {
        let t = tree(
            r#"graph Pick {
    param ms a.min_saturation b.min_saturation;
    node HueHistogram a;
    node Accent b;
    output table a;
}
graph { node Pick p; }
"#,
        );
        let lines = read_graph_lines(&t).unwrap();
        let params = &lines.graph_type("Pick").unwrap().params;
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].name, "ms");
        assert_eq!(
            params[0].targets,
            [target("a", "min_saturation"), target("b", "min_saturation")]
        );
    }

    #[test]
    fn test_fan_out_param_lines_that_do_not_read() {
        let found = diagnostics_of(
            r#"graph Pick {
    node HueHistogram a;
    node Accent b;
    param ms;
    param ms a.min_saturation a.min_saturation;
    param ms a.min_saturation other.min_saturation;
    param ms a.min_saturation { x 1; }
    output table a;
}
graph { node Pick p; }
"#,
        );
        let expected: Vec<(&str, usize)> = [4, 5, 6, 7]
            .iter()
            .map(|l| ("rasl/graph-type-line", *l))
            .collect();
        assert_eq!(lines_of(&found), expected);
        let form = "param takes a setting and one or more targets, like 'param <setting> <node>.<key> [<node>.<key> ...]'";
        assert_eq!(found[0].2, format!("graph Pick: {form}"));
        assert_eq!(
            found[1].2,
            "graph Pick: param 'ms' gives 'a.min_saturation' twice"
        );
        assert_eq!(
            found[2].2,
            "graph Pick: 'other' is not a node of this graph"
        );
        assert_eq!(found[3].2, format!("graph Pick: {form}"));
    }

    #[test]
    fn test_each_target_into_a_type_inside_a_type_names_one_of_its_settings() {
        let found = diagnostics_of(
            r#"graph Inner { param rate w.fps; node Waveform w; output out w; }
graph Outer {
    node Inner i;
    node Waveform v;
    param speed v.fps i.fps;
    output ok i;
}
graph { node Outer o; }
"#,
        );
        assert_eq!(lines_of(&found), [("rasl/graph-type-line", 5)]);
        assert!(found[0]
            .2
            .contains("'i' is a Inner, which has no setting 'fps' (its settings: rate)"));
    }

    #[test]
    fn test_two_types_with_one_name_name_the_first() {
        let found = diagnostics_of(
            r#"graph A { node Waveform w; }
graph A { node Waveform v; }
graph { node Waveform a; }
"#,
        );
        assert_eq!(
            found,
            [(
                "rasl/type-name-clash".to_string(),
                2,
                "graph A is also written at config:1".to_string()
            )]
        );
    }

    #[test]
    fn test_input_lines_are_read_in_order_and_a_type_may_use_another() {
        let t = tree(
            r#"graph Inner { input x; node Smooth s { connect x; } output out s; }
graph Outer {
    input a;
    input b;
    node Inner i { connect b; }
    output out i;
}
graph { node Outer o; }
"#,
        );
        let lines = read_graph_lines(&t).unwrap();
        let outer = lines.graph_type("Outer").unwrap();
        let inputs: Vec<(&str, &str)> = outer
            .inputs
            .iter()
            .map(|p| (p.name.as_str(), p.directive.name()))
            .collect();
        assert_eq!(inputs, [("a", "input"), ("b", "input")]);
        let nodes: Vec<(&str, &str)> = outer
            .nodes
            .iter()
            .map(|l| (l.id.as_str(), l.type_name.as_str()))
            .collect();
        assert_eq!(nodes, [("i", "Inner")]);
    }

    #[test]
    fn test_input_lines_that_do_not_read() {
        let found = diagnostics_of(
            r#"graph Pulse {
    node Waveform wave;
    input in wave;
    input wave;
    input a;
    input a;
    group g;
}
graph { node Waveform w; }
"#,
        );
        assert_eq!(
            lines_of(&found),
            [
                ("rasl/unknown-directive", 7),
                ("rasl/graph-type-line", 3),
                ("rasl/graph-type-line", 4),
                ("rasl/graph-type-line", 6),
            ]
        );
        assert!(found[2]
            .2
            .contains("input 'wave' has the id of a node of this graph"));
    }

    #[test]
    fn test_param_and_output_lines_into_a_type_inside_a_type_name_its_settings_and_ports() {
        let found = diagnostics_of(
            r#"graph Inner { param rate w.fps; node Waveform w; output out w; }
graph Outer {
    node Inner i;
    param speed i.fps;
    output out i.raw;
    output ok i;
}
graph { node Outer o; }
"#,
        );
        assert_eq!(
            lines_of(&found),
            [("rasl/graph-type-line", 4), ("rasl/graph-type-line", 5)]
        );
        assert!(found[0]
            .2
            .contains("'i' is a Inner, which has no setting 'fps' (its settings: rate)"));
    }

    #[test]
    fn test_a_connect_in_a_type_reaches_only_its_own_nodes() {
        let found = diagnostics_of(
            r#"graph Pulse {
    node Waveform wave;
    node Smooth smooth { connect sink input; }
    output out smooth;
}
graph { node ConsoleSink sink; node Pulse p; }
"#,
        );
        assert_eq!(lines_of(&found), [("rasl/graph-type-scope", 3)]);
        assert!(found[0]
            .2
            .contains("'sink' is not a node or input of this graph"));
    }

    #[test]
    fn test_a_connect_in_a_type_may_read_its_inputs() {
        let t = tree(
            r#"graph Pulse { input level; node Smooth smooth { connect level; } output out smooth; }
graph { node Pulse p; }
"#,
        );
        let lines = read_graph_lines(&t).unwrap();
        let names: Vec<&str> = lines
            .graph_type("Pulse")
            .unwrap()
            .inputs
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(names, ["level"]);
    }
}

mod type_checks {
    use super::*;

    #[test]
    fn test_a_type_that_uses_itself_is_a_cycle_on_its_first_types_line() {
        let found = diagnostics_of(
            r#"graph Solo { node Solo s; }
graph Pair { node Other o; }
graph Other { node Pair p; }
graph { node Waveform w; }
"#,
        );
        assert_eq!(
            found,
            [
                (
                    "rasl/graph-type-cycle".to_string(),
                    1,
                    "graph Solo uses itself: Solo -> Solo".to_string()
                ),
                (
                    "rasl/graph-type-cycle".to_string(),
                    2,
                    "graph Pair uses itself: Pair -> Other -> Pair".to_string()
                ),
            ]
        );
    }

    #[test]
    fn test_a_cycle_is_named_from_its_first_type_in_reading_order() {
        let found = diagnostics_of(
            r#"graph Entry { node Late l; }
graph Early { node Late l; }
graph Late { node Early e; }
graph { node Waveform w; }
"#,
        );
        assert_eq!(
            found,
            [(
                "rasl/graph-type-cycle".to_string(),
                2,
                "graph Early uses itself: Early -> Late -> Early".to_string()
            )]
        );
    }

    /// Python names the registered class (`rasl.nodes.effects.smooth.SmoothNode`); Rust names
    /// the registered type, which has no module. Test types stand in for Smooth and its alias.
    #[test]
    fn test_a_type_named_like_a_registered_node_type_or_alias_names_both() {
        for (text, name) in [
            (
                r#"graph TestSmooth { node Waveform w; output out w; }
graph { node Waveform a; }
"#,
                "TestSmooth",
            ),
            (
                r#"graph TestSmoothing { node Waveform w; output out w; }
graph { node Waveform a; }
"#,
                "TestSmoothing",
            ),
        ] {
            let found = diagnostics_of(text);
            assert_eq!(lines_of(&found), [("rasl/type-name-clash", 1)]);
            assert!(found[0].2.contains(&format!("graph {name} (at config:1)")));
            assert!(
                found[0].2.contains("built-in node type, TestSmooth;"),
                "{}",
                found[0].2
            );
        }
    }

    #[test]
    fn test_a_written_id_may_not_hold_a_slash() {
        // knobly reads `in/side` as one word, as Python's does
        let found = diagnostics_of(
            r#"graph Pulse { node Waveform in/side; }
graph {
    node Smooth a/b;
}
"#,
        );
        assert_eq!(lines_of(&found), [("rasl/node-id", 1), ("rasl/node-id", 3)]);
        assert!(found[1].2.contains("Node id 'a/b' holds '/'"));
    }

    #[test]
    fn test_a_named_graph_made_by_a_snippet_is_misplaced() {
        let found = diagnostics_of(
            r#"@snippet kit { graph Kit { node Waveform w; output out w; } }
@use kit;
graph { node Waveform a; }
"#,
        );
        assert_eq!(lines_of(&found), [("rasl/graph-type-place", 1)]);
        assert!(found[0].2.contains("@use of a snippet"));
    }

    #[test]
    fn test_a_named_graph_inside_a_graph_is_misplaced() {
        let found = diagnostics_of(
            r#"graph {
    node Waveform a;
    graph Kit { node Waveform w; }
}
"#,
        );
        assert_eq!(lines_of(&found), [("rasl/graph-type-place", 3)]);
    }

    const KIT: &str = "graph Kit { node Waveform w; output out w; }\n";

    #[test]
    fn test_a_named_graph_in_a_file_included_twice_is_misplaced() {
        let t = files(
            &[
                ("kit.conf", KIT),
                (
                    "rasl.conf",
                    "@include \"kit.conf\";\n@include \"kit.conf\";\ngraph { node Kit k; }\n",
                ),
            ],
            "rasl.conf",
        )
        .unwrap();
        let error = read_graph_lines(&t).unwrap_err();
        assert_eq!(error.diagnostics.len(), 1);
        assert_eq!(error.diagnostics[0].code, "rasl/graph-type-place");
        assert!(error.diagnostics[0]
            .message
            .contains("included more than once"));
    }

    #[test]
    fn test_a_named_graph_in_a_file_included_once_is_a_type() {
        let t = files(
            &[
                ("kit.conf", KIT),
                (
                    "rasl.conf",
                    "@include \"kit.conf\";\ngraph { node Kit k; }\n",
                ),
            ],
            "rasl.conf",
        )
        .unwrap();
        let lines = read_graph_lines(&t).unwrap();
        let names: Vec<&str> = lines.types.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Kit"]);
    }
}
