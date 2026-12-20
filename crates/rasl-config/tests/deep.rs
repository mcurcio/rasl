//! Nesting depth has no limit: graph-type expansion and its checks walk the nesting without
//! recursion, so a deep chain of nested graph types cannot overflow the stack.

mod common;

use common::*;
use rasl_config::build::build_plan;
use rasl_config::expand::expand;
use rasl_config::structure::{read_graph_lines, required_settings};

/// Graph types nested in a chain, each holding the next.
const DEPTH: usize = 5000;
/// The stack the chain is read, expanded and built on: far less than a recursive walk of
/// [`DEPTH`] levels needs.
const STACK: usize = 256 * 1024;

/// A chain of `depth` graph types: `G0` holds a `G1`, ..., the last a `TestWave`. Each passes
/// its `fps` setting to the next and reads its output, and the last slows its clock, so every
/// level feeds a setting, an output and a clock through the nesting.
fn chain(depth: usize) -> String {
    let mut text = String::new();
    for level in 0..depth {
        let inner = if level + 1 == depth {
            "TestWave".to_string()
        } else {
            format!("G{}", level + 1)
        };
        let clock = if level + 1 == depth {
            " clock { rate 0.5; }"
        } else {
            ""
        };
        text += &format!(
            "graph G{level} {{{clock} param fps i.fps; node {inner} i; output out i; }}\n"
        );
    }
    text += "graph { node G0 i { fps 30; } node TestSink k { connect i; } }\n";
    text
}

/// Run `body` on a thread with a [`STACK`]-byte stack.
fn on_small_stack(body: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(body)
        .expect("a thread")
        .join()
        .expect("no overflow, no panic");
}

#[test]
fn a_chain_of_five_thousand_nested_graph_types_expands_and_builds_on_a_small_stack() {
    let text = chain(DEPTH);
    let document = tree(&text);
    on_small_stack(move || {
        let lines = read_graph_lines(&document).unwrap_or_else(|e| panic!("{e}"));
        assert!(required_settings("G0", &lines.types).is_empty());
        assert_eq!(lines.used_by(&format!("G{}", DEPTH - 1)), vec!["i"]);
        let expansion = expand(&lines).unwrap_or_else(|e| panic!("{e}"));
        let wave = format!("{}i", "i/".repeat(DEPTH));
        assert!(expansion.node(&wave).is_some());
        // The show's clock, then one per nested graph
        assert_eq!(expansion.clocks.len(), DEPTH + 1);

        let plan = build_plan(&document).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(plan.clocks.len(), DEPTH + 1);
        assert_eq!(plan.clocks[DEPTH].rate, 0.5);
        assert!(plan.nodes().iter().any(|(id, _)| **id == *wave));
    });
}

#[test]
fn a_cycle_through_a_long_chain_is_reported_once_on_a_small_stack() {
    // G0 -> G1 -> ... -> G(n-1) -> G0
    let mut text = chain(DEPTH).replace("node TestWave i;", "node G0 i;");
    text = text.replace(" clock { rate 0.5; }", "");
    let document = tree(&text);
    on_small_stack(move || {
        let error = read_graph_lines(&document).unwrap_err();
        assert_eq!(codes(&error), vec!["rasl/graph-type-cycle"]);
    });
}

#[test]
fn a_required_setting_missing_at_the_bottom_of_a_long_chain_is_reported_on_a_small_stack() {
    // `TestNeeds` requires `level`: every type up the chain then requires it through `fps`
    let text = chain(DEPTH)
        .replace("node TestWave i;", "node TestNeeds i;")
        .replace(
            "param fps i.fps; node TestNeeds",
            "param fps i.level; node TestNeeds",
        )
        .replace("node G0 i { fps 30; }", "node G0 i;");
    let document = tree(&text);
    on_small_stack(move || {
        let lines = read_graph_lines(&document).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            required_settings("G0", &lines.types)
                .into_iter()
                .collect::<Vec<_>>(),
            vec!["fps"]
        );
        let error = expand(&lines).unwrap_err();
        assert_eq!(codes(&error), vec!["rasl/invalid-node"]);
    });
}
