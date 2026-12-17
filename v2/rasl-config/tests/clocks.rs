//! Show clocks in config (time model T2): `clock` blocks, their scope, their checks, and the
//! clocks a built plan declares.

mod common;

use common::*;
use rasl_config::build::build_plan;
use rasl_config::structure::{in_running_graph, read_graph_lines};
use rasl_graph::{ClockId, ClockSpec};
use std::sync::Arc;

fn spec(name: &str, parent: u32, rate: f64) -> ClockSpec {
    ClockSpec {
        name: Arc::from(name),
        parent: ClockId(parent),
        rate,
    }
}

fn clock_of(plan: &rasl_graph::ExecutionPlan, node: &str) -> ClockId {
    plan.node_clocks.get(node).copied().unwrap_or(ClockId::ROOT)
}

fn build_codes(text: &str) -> Vec<String> {
    codes(&build_plan(&tree(text)).unwrap_err())
}

#[test]
fn a_config_without_clocks_declares_none() {
    let plan = build_plan(&tree(
        "graph { node TestWave w; node TestSink k { connect w; } }",
    ))
    .unwrap();
    assert!(plan.clocks.is_empty());
    assert!(plan.node_clocks.is_empty());
}

#[test]
fn nested_clock_blocks_declare_clocks_parents_first_and_hold_their_nodes() {
    let plan = build_plan(&tree(
        "graph {
            clock drift {
                rate 0.5;
                node TestWave wave;
                clock drifter {
                    rate 0.25;
                    node TestSmooth smooth { connect wave; }
                }
            }
            clock other { node TestWave paused; rate 0; }
            node TestSink sink { connect smooth; }
        }",
    ))
    .unwrap();
    assert_eq!(
        plan.clocks,
        vec![
            spec("drift", 0, 0.5),
            spec("drifter", 1, 0.25),
            spec("other", 0, 0.0)
        ]
    );
    assert_eq!(clock_of(&plan, "wave"), ClockId(1));
    assert_eq!(clock_of(&plan, "smooth"), ClockId(2));
    assert_eq!(clock_of(&plan, "paused"), ClockId(3));
    assert_eq!(clock_of(&plan, "sink"), ClockId::ROOT);
    // Connections cross clocks like any other edge
    assert_eq!(plan.edges().count(), 2);
}

#[test]
fn a_clock_without_a_rate_line_runs_at_its_parents_speed() {
    let plan = build_plan(&tree("graph { clock c { node TestWave w; } }")).unwrap();
    assert_eq!(plan.clocks, vec![spec("c", 0, 1.0)]);
}

#[test]
fn a_graph_types_clocks_get_path_ids_and_run_inside_the_clock_its_node_sits_in() {
    let plan = build_plan(&tree(
        "graph Look {
            input a;
            node TestSmooth plain { connect a; }
            clock inner { rate 2; node TestSmooth fast { connect plain; } }
            output out fast;
        }
        graph {
            node TestWave w;
            clock slow {
                rate 0.5;
                node Look look { connect w; }
            }
            node Look free { connect w; }
            node TestSink k { connect look; }
        }",
    ))
    .unwrap();
    assert_eq!(
        plan.clocks,
        vec![
            spec("slow", 0, 0.5),
            spec("look/inner", 1, 2.0),
            spec("free/inner", 0, 2.0)
        ]
    );
    assert_eq!(clock_of(&plan, "look/plain"), ClockId(1));
    assert_eq!(clock_of(&plan, "look/a"), ClockId(1));
    assert_eq!(clock_of(&plan, "look/fast"), ClockId(2));
    assert_eq!(clock_of(&plan, "free/plain"), ClockId::ROOT);
    assert_eq!(clock_of(&plan, "free/fast"), ClockId(3));
    assert_eq!(clock_of(&plan, "w"), ClockId::ROOT);
}

#[test]
fn a_node_in_a_clock_block_is_in_the_running_graph() {
    let t = tree("graph { clock c { clock d { node TestWave w; } } }");
    let lines = read_graph_lines(&t).unwrap();
    assert_eq!(lines.nodes.len(), 1);
    assert_eq!(lines.nodes[0].in_clock_block.as_deref(), Some("d"));
    assert!(in_running_graph(&lines.nodes[0].directive));
    assert_eq!(lines.clocks[1].parent.as_deref(), Some("c"));
}

#[test]
fn a_rate_must_be_a_number_zero_or_more() {
    for rate in ["-1", "-0.5", "fast", "1 2", "\"1\"", "inf", "nan"] {
        let text = format!("graph {{ clock c {{ rate {rate}; node TestWave w; }} }}");
        assert_eq!(build_codes(&text), ["rasl/clock-rate"], "rate {rate}");
    }
}

#[test]
fn clock_lines_are_checked_on_their_lines() {
    let found = diagnostics(
        &read_graph_lines(&tree(
            "graph {
    clock { node TestWave a; }
    clock c d { node TestWave b; }
    clock 1c { node TestWave e; }
    clock nb;
    clock c { rate 1; rate 2; group g; node TestWave f; }
    node TestWave c;
    clock f { }
}",
        ))
        .unwrap_err(),
    );
    let got: Vec<(&str, usize)> = found.iter().map(|(c, l, _)| (c.as_str(), *l)).collect();
    assert_eq!(
        got,
        [
            ("rasl/clock-syntax", 2),
            ("rasl/clock-syntax", 3),
            ("rasl/clock-syntax", 4),
            ("rasl/clock-syntax", 5),
            ("rasl/clock-syntax", 6),
            ("rasl/unknown-directive", 6),
            ("rasl/duplicate-id", 7),
            ("rasl/duplicate-id", 8),
        ],
        "{found:#?}"
    );
}

#[test]
fn clocks_nest_at_most_four_deep_counting_graph_types() {
    let four = "graph { clock a { clock b { clock c { clock d { node TestWave w; } } } } }";
    assert!(build_plan(&tree(four)).is_ok());
    let five =
        "graph { clock a { clock b { clock c { clock d { clock e { node TestWave w; } } } } } }";
    assert_eq!(build_codes(five), ["rasl/clock-depth"]);
    let through_a_type = "graph Deep { clock x { clock y { node TestWave w; } } }
        graph { clock a { clock b { clock c { node Deep deep; } } } }";
    assert_eq!(build_codes(through_a_type), ["rasl/clock-depth"]);
}

#[test]
fn an_empty_clock_loads() {
    let plan = build_plan(&tree("graph { clock idle { rate 2; } node TestWave w; }")).unwrap();
    assert_eq!(plan.clocks, vec![spec("idle", 0, 2.0)]);
}

#[test]
fn a_clock_connect_line_makes_a_live_rate_input_and_its_nodes_forward_only() {
    let plan = build_plan(&tree(
        "graph {
            node TestWave fader;
            clock live { connect fader; node TestWave w; }
            node TestWave free;
        }",
    ))
    .unwrap();
    assert_eq!(
        plan.clock_inputs,
        vec![rasl_graph::ClockInput {
            clock: ClockId(1),
            node: Arc::from("fader"),
            port: Arc::from("output"),
        }]
    );
    let level = |node: &str| plan.seekability()[&(Arc::from(node), Arc::from("output"))];
    assert_eq!(level("w"), rasl_graph::Seekability::ForwardOnly);
    assert_eq!(level("free"), level("fader"));
}

#[test]
fn a_live_rate_input_is_checked() {
    let codes_of = |text: &str| codes(&read_graph_lines(&tree(text)).unwrap_err());
    assert_eq!(
        codes_of("graph { node TestWave f; clock c { connect f; connect f; node TestWave w; } }"),
        ["rasl/clock-input"]
    );
    assert_eq!(
        codes_of("graph { node TestWave f; clock c { connect f[0~1]; node TestWave w; } }"),
        ["rasl/clock-input"]
    );
    assert_eq!(
        codes_of("graph { node TestWave f; clock c { connect f; clock d { node TestWave w; } } }"),
        ["rasl/clock-input"]
    );
    assert_eq!(
        build_codes("graph { clock c { connect nobody; node TestWave w; } }"),
        ["rasl/clock-input"]
    );
    assert_eq!(
        build_codes("graph { node TestWave f; clock c { connect f.nope; node TestWave w; } }"),
        ["rasl/clock-input"]
    );
}
