//! Graph-owned clocks in config: every graph owns one show clock, set by a
//! `clock { rate <r>; connect <node>[.<port>]; }` settings block on a running graph block (the
//! show's), in a graph type's body (the type's default) or on a nested graph's node; the
//! clocks a built plan declares; and the checks, each on its line.

mod common;

use common::*;
use rasl_config::build::build_plan;
use rasl_config::expand::expand_type;
use rasl_config::structure::{in_running_graph, read_graph_lines};
use rasl_graph::{ClockId, ClockSpec, ExecutionPlan, PlanView};
use std::sync::Arc;

// Smooth's `rate` input: the real node type
use rasl_nodes as _;

fn spec(name: &str, parent: u32, rate: f64) -> ClockSpec {
    ClockSpec {
        name: Arc::from(name),
        parent: ClockId(parent),
        rate,
    }
}

fn clock_of(plan: &ExecutionPlan, node: &str) -> ClockId {
    plan.node_clocks.get(node).copied().unwrap_or(ClockId::SHOW)
}

fn build(text: &str) -> ExecutionPlan {
    build_plan(&tree(text)).unwrap_or_else(|e| panic!("{e}"))
}

fn build_codes(text: &str) -> Vec<String> {
    codes(&build_plan(&tree(text)).unwrap_err())
}

/// The (code, line) of each problem reading `text`'s graph lines finds.
fn read_problems(text: &str) -> Vec<(String, usize)> {
    let found = diagnostics(&read_graph_lines(&tree(text)).unwrap_err());
    found.into_iter().map(|(c, l, _)| (c, l)).collect()
}

fn pairs(found: &[(String, usize)]) -> Vec<(&str, usize)> {
    found.iter().map(|(c, l)| (c.as_str(), *l)).collect()
}

/// A nested graph type with two inner nodes and one input and output.
const LOOK: &str = "graph Look {
    input a;
    node TestSmooth plain { connect a; }
    node TestSmooth fast { connect plain; }
    output out fast;
}
";

#[test]
fn a_config_without_clock_blocks_runs_every_graph_at_rate_one() {
    let plan = build("graph { node TestWave w; node TestSink k { connect w; } }");
    assert_eq!(plan.clocks, vec![spec("", 0, 1.0)]);
    assert!(plan.node_clocks.is_empty());
    let plan = build(&format!(
        "{LOOK}graph {{ node TestWave w; node Look look {{ connect w; }} }}"
    ));
    assert_eq!(plan.clocks, vec![spec("", 0, 1.0), spec("look", 1, 1.0)]);
}

#[test]
fn clock_blocks_on_the_show_a_types_body_and_a_nested_graphs_node_set_the_rates() {
    let plan = build(
        "graph Slow { clock { rate 0.25; } node TestWave w; output out w; }
         graph {
             clock { rate 0.5; }
             node Slow by_default;
             node Slow fast { clock { rate 2; } }
             node TestSink k { connect fast; }
         }",
    );
    assert_eq!(
        plan.clocks,
        vec![
            spec("", 0, 0.5),
            spec("by_default", 1, 0.25),
            spec("fast", 1, 2.0)
        ]
    );
    assert_eq!(clock_of(&plan, "by_default/w"), ClockId(2));
    assert_eq!(clock_of(&plan, "fast/w"), ClockId(3));
    assert_eq!(clock_of(&plan, "k"), ClockId::SHOW);
    assert!(
        !plan.node_clocks.contains_key("k"),
        "the show's nodes are not listed"
    );
}

#[test]
fn a_nested_graphs_rate_is_its_nodes_then_its_types_then_one() {
    let plan = build(
        "graph Slow { clock { rate 0.25; } node TestWave w; }
         graph Plain { node TestWave w; }
         graph {
             node Slow own { clock { rate 2; } }
             node Slow typed;
             node Slow empty { clock { } }
             node Plain plain;
             node Plain set { clock { rate 3; } }
         }",
    );
    let rates: Vec<(&str, f64)> = plan.clocks.iter().map(|c| (&*c.name, c.rate)).collect();
    assert_eq!(
        rates,
        [
            ("", 1.0),
            ("own", 2.0),
            ("typed", 0.25),
            ("empty", 0.25),
            ("plain", 1.0),
            ("set", 3.0)
        ]
    );
}

#[test]
fn every_graph_owns_one_clock_show_first_by_path_parents_first() {
    let plan = build(&format!(
        "{LOOK}graph Outer {{
            input y;
            node Look inner {{ connect y; }}
            node TestSmooth after {{ connect inner; }}
            output out after;
        }}
        graph {{
            node TestWave w;
            node Outer o {{ connect w; }}
            node Look side {{ connect o; }}
        }}"
    ));
    assert_eq!(
        plan.clocks,
        vec![
            spec("", 0, 1.0),
            spec("o", 1, 1.0),
            spec("o/inner", 2, 1.0),
            spec("side", 1, 1.0),
        ]
    );
    // A node runs on its graph's clock; a graph input's node on the outer graph's
    assert_eq!(clock_of(&plan, "w"), ClockId::SHOW);
    assert_eq!(clock_of(&plan, "o/y"), ClockId::SHOW);
    assert_eq!(clock_of(&plan, "o/after"), ClockId(2));
    assert_eq!(clock_of(&plan, "o/inner/a"), ClockId(2));
    assert_eq!(clock_of(&plan, "o/inner/plain"), ClockId(3));
    assert_eq!(clock_of(&plan, "o/inner/fast"), ClockId(3));
    assert_eq!(clock_of(&plan, "side/a"), ClockId::SHOW);
    assert_eq!(clock_of(&plan, "side/fast"), ClockId(4));
    // Connections cross clocks like any other edge
    assert!(plan.edges().count() >= 5);
}

#[test]
fn a_type_expanded_on_its_own_runs_on_its_clock_at_its_default_rate() {
    let t = tree(&format!(
        "{LOOK}graph Two {{ clock {{ rate 0.5; }} node Look l; node TestWave w; }}
         graph {{ node TestWave x; }}"
    ));
    let lines = read_graph_lines(&t).unwrap();
    let two = lines.graph_type("Two").unwrap();
    let expanded = expand_type(&lines, two).expansion;
    let clocks: Vec<(&str, Option<&str>, f64)> = expanded
        .clocks
        .iter()
        .map(|c| (c.path_id.as_str(), c.parent.as_deref(), c.rate))
        .collect();
    assert_eq!(clocks, [("", None, 0.5), ("l", Some(""), 1.0)]);
    assert_eq!(expanded.node("w").unwrap().clock, "");
    assert_eq!(expanded.node("l/fast").unwrap().clock, "l");
}

#[test]
fn a_node_line_is_in_the_running_graph_only_when_written_in_a_running_graph_block() {
    let t = tree("graph T { node TestWave inner; } graph { node T t { clock { rate 2; } } }");
    let lines = read_graph_lines(&t).unwrap();
    assert!(in_running_graph(&lines.nodes[0].directive));
    assert!(!in_running_graph(&lines.types[0].nodes[0].directive));
    assert_eq!(lines.nodes[0].clock.as_ref().unwrap().rate, Some(2.0));
}

#[test]
fn a_rate_must_be_one_number_zero_or_more() {
    for rate in ["-1", "-0.5", "fast", "1 2", "\"1\"", "inf", "nan"] {
        let show = format!("graph {{ clock {{ rate {rate}; }} node TestWave w; }}");
        assert_eq!(build_codes(&show), ["rasl/clock-rate"], "rate {rate}");
        let node = format!(
            "graph T {{ node TestWave w; }} graph {{ node T t {{ clock {{ rate {rate}; }} }} }}"
        );
        assert_eq!(build_codes(&node), ["rasl/clock-rate"], "rate {rate}");
    }
}

#[test]
fn a_clock_blocks_lines_are_checked_on_their_lines() {
    let found = read_problems(
        "graph T { node TestWave w; }
graph {
    clock fast { rate 1; }
    node T a { clock; }
    node T b { clock { rate 1; rate 2; } }
    node T c { clock { node TestWave x; group g; } }
}",
    );
    assert_eq!(
        pairs(&found),
        [
            ("rasl/clock-syntax", 3),
            ("rasl/clock-syntax", 4),
            ("rasl/clock-syntax", 5),
            ("rasl/unknown-directive", 6),
            ("rasl/unknown-directive", 6),
        ],
        "{found:#?}"
    );
}

#[test]
fn a_second_clock_block_for_one_graph_names_both_places() {
    // Across the running graph blocks
    let found = diagnostics(
        &read_graph_lines(&tree(
            "graph {\n    clock { rate 1; }\n    node TestWave w;\n}\ngraph {\n    clock { rate 2; }\n}\n",
        ))
        .unwrap_err(),
    );
    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!(
        (found[0].0.as_str(), found[0].1),
        ("rasl/duplicate-clock", 6)
    );
    assert!(
        found[0].2.contains(":2") && found[0].2.contains(":6"),
        "{}",
        found[0].2
    );
    // In one type's body, and on one node
    let found = read_problems(
        "graph T {
    clock { rate 1; }
    clock { rate 2; }
    node TestWave w;
}
graph { node T t { clock { rate 1; } clock { rate 2; } } }",
    );
    assert_eq!(
        pairs(&found),
        [("rasl/duplicate-clock", 3), ("rasl/duplicate-clock", 6)]
    );
}

#[test]
fn a_second_show_clock_block_in_an_included_file_names_both_files() {
    let loaded = files(
        &[
            (
                "rasl.conf",
                "graph {\n    clock { rate 1; }\n    node TestWave w;\n}\n@include \"more.conf\";\n",
            ),
            ("more.conf", "# more\ngraph {\n    clock { rate 2; }\n}\n"),
        ],
        "rasl.conf",
    )
    .unwrap();
    let found = diagnostics(&read_graph_lines(&loaded).unwrap_err());
    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!(found[0].0, "rasl/duplicate-clock");
    assert!(
        found[0].2.contains("rasl.conf:2") && found[0].2.contains("more.conf:3"),
        "{}",
        found[0].2
    );
}

#[test]
fn a_clock_block_on_a_node_of_a_registered_type_is_refused() {
    let found = read_problems(
        "graph T {
    node TestWave inner { clock { rate 2; } }
}
graph {
    node TestWave w {
        clock { rate 2; }
    }
}",
    );
    assert_eq!(
        pairs(&found),
        [("rasl/clock-place", 6), ("rasl/clock-place", 2)],
        "{found:#?}"
    );
}

#[test]
fn clock_is_not_a_param_name_and_rate_stays_free() {
    let found = read_problems(
        "graph T {\n    param clock s.alpha;\n    node TestSmooth s;\n}\ngraph { node TestWave w; }",
    );
    assert_eq!(pairs(&found), [("rasl/graph-type-line", 2)]);
    // `param rate` and a setting named `rate`, beside the graph's clock rate
    let plan = build(
        "graph T {
            clock { rate 0.5; }
            param rate s.alpha;
            node TestSmooth s;
        }
        graph { node T t { rate 3; clock { rate 2; } } }",
    );
    assert_eq!(plan.clocks[1], spec("t", 1, 2.0));
    assert_eq!(plan.node_config("t/s").unwrap()["alpha"], 3.0);
    // Smooth's `rate` input
    let plan = build(
        "graph {
            node TestWave w;
            node TestWave r;
            node Smooth s { smooth_period 1s; connect w input; connect r rate; }
        }",
    );
    assert!(plan.edges().any(|e| &*e.target_port == "rate"));
}

#[test]
fn a_nested_graphs_connect_line_makes_a_live_rate_input_and_its_nodes_forward_only() {
    let plan = build(
        "graph Live { node TestWave w; }
         graph {
             node TestWave fader;
             node Live live { clock { connect fader; } }
             node TestWave free;
         }",
    );
    assert_eq!(
        plan.clock_inputs,
        vec![rasl_graph::ClockInput {
            clock: ClockId(2),
            node: Arc::from("fader"),
            port: Arc::from("output"),
        }]
    );
    let level = |node: &str| plan.seekability()[&(Arc::from(node), Arc::from("output"))];
    assert_eq!(level("live/w"), rasl_graph::Seekability::ForwardOnly);
    assert_eq!(level("free"), level("fader"));
}

#[test]
fn a_live_rate_input_inside_a_type_names_the_types_nodes() {
    let plan = build(
        "graph Live { node TestWave w; }
         graph Holder {
             node TestWave fader;
             node Live live { clock { connect fader; } }
         }
         graph { node Holder h; }",
    );
    assert_eq!(&*plan.clock_inputs[0].node, "h/fader");
    assert_eq!(plan.clock_inputs[0].clock, ClockId(3));
    // A node outside the type is out of its scope
    let found = read_problems(
        "graph Live { node TestWave w; }
graph Holder {
    node Live live { clock { connect outside; } }
}
graph { node TestWave outside; node Holder h; }",
    );
    assert_eq!(pairs(&found), [("rasl/graph-type-scope", 3)]);
}

#[test]
fn a_live_rate_input_is_checked_on_its_line() {
    let found = read_problems(
        "graph T {
    clock { connect w; }
    node TestWave w;
}
graph {
    clock { connect f; }
    node TestWave f;
    node T a { clock { connect f; connect f; } }
    node T b { clock { connect f[0~1]; } }
}",
    );
    assert_eq!(
        pairs(&found),
        [
            ("rasl/clock-input", 2),
            ("rasl/clock-input", 6),
            ("rasl/clock-input", 8),
            ("rasl/clock-input", 9),
        ],
        "{found:#?}"
    );
    let ty = "graph T { node TestWave w; }";
    assert_eq!(
        build_codes(&format!(
            "{ty} graph {{ node T t {{ clock {{ connect nobody; }} }} }}"
        )),
        ["rasl/clock-input"]
    );
    assert_eq!(
        build_codes(&format!(
            "{ty} graph {{ node TestWave f; node T t {{ clock {{ connect f.nope; }} }} }}"
        )),
        ["rasl/clock-input"]
    );
}

#[test]
fn a_live_clock_may_hold_nested_graphs_and_every_node_below_it_is_forward_only() {
    let plan = build(
        "graph Leaf { node TestWave w; }
         graph Branch { node TestWave own; node Leaf leaf; }
         graph { node TestWave f; node Branch b { clock { connect f; } } node Leaf free; }",
    );
    assert_eq!(plan.clock_inputs[0].clock, clock_of(&plan, "b/own"));
    let level = |node: &str| plan.seekability()[&(Arc::from(node), Arc::from("output"))];
    for node in ["b/own", "b/leaf/w"] {
        assert_eq!(level(node), rasl_graph::Seekability::ForwardOnly, "{node}");
    }
    assert_eq!(level("free/w"), level("f"));
    // `--describe` lists one clock per graph, seekable only outside the live one
    let clocks = &plan.describe()["clocks"];
    assert_eq!(
        *clocks,
        serde_json::json!([
            {"path": "", "parent": null, "rate": 1.0, "live": false, "seekable": true},
            {"path": "b", "parent": "", "rate": 1.0, "live": true, "seekable": false},
            {"path": "b/leaf", "parent": "b", "rate": 1.0, "live": false, "seekable": false},
            {"path": "free", "parent": "", "rate": 1.0, "live": false, "seekable": true},
        ])
    );
}

#[test]
fn a_chain_of_fifty_nested_types_builds_one_clock_per_level() {
    let mut text = String::new();
    for level in 1..50 {
        text += &format!(
            "graph L{level} {{ clock {{ rate 0.5; }} node L{} inner; }}\n",
            level + 1
        );
    }
    text += "graph L50 { node TestWave w; }\ngraph { node L1 top; }\n";
    let plan = build(&text);
    assert_eq!(plan.clocks.len(), 51);
    for (index, clock) in plan.clocks.iter().enumerate().skip(1) {
        assert_eq!(clock.parent, ClockId::from_index(index));
        assert_eq!(clock.rate, if index < 50 { 0.5 } else { 1.0 });
    }
    let innermost = format!("top{}/w", "/inner".repeat(49));
    assert_eq!(clock_of(&plan, &innermost), ClockId(51));
}
