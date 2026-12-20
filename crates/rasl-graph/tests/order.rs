//! `tests/graph/test_order.py` and `tests/graph/test_slices.py`, by name.

use std::collections::HashSet;
use std::sync::Arc;

use rasl_graph::order::{find_back_edges, toposort_with_cycles};
use rasl_graph::{Edge, Slice};

fn edge(source: &str, target: &str) -> Edge {
    Edge::new(source, "out", target, "in")
}

fn names(order: &[Arc<str>]) -> Vec<&str> {
    order.iter().map(|s| &**s).collect()
}

#[test]
fn test_an_acyclic_graph_is_ordered_sources_first() {
    let (order, cycles) = toposort_with_cycles(&["c", "b", "a"], &[edge("a", "b"), edge("b", "c")]);
    assert_eq!(names(&order), ["a", "b", "c"]);
    assert!(cycles.is_empty());
}

#[test]
fn test_a_cycle_is_broken_at_the_first_node_given() {
    let ring = [
        edge("zeta", "alpha"),
        edge("alpha", "mid"),
        edge("mid", "zeta"),
    ];
    for nodes in [
        ["zeta", "alpha", "mid"],
        ["alpha", "mid", "zeta"],
        ["mid", "zeta", "alpha"],
    ] {
        let (order, cycles) = toposort_with_cycles(&nodes, &ring);
        assert_eq!(names(&order), nodes);
        assert_eq!(cycles.len(), 1);
    }
}

#[test]
fn test_nodes_behind_a_cycle_follow_it() {
    let edges = [edge("a", "b"), edge("b", "a"), edge("b", "sink")];
    let (order, _) = toposort_with_cycles(&["sink", "b", "a"], &edges);
    assert_eq!(names(&order), ["b", "a", "sink"]);
}

fn adjacency(nodes: &[&str], edges: &[Edge]) -> Vec<(Arc<str>, Vec<Edge>)> {
    nodes
        .iter()
        .map(|n| {
            (
                Arc::from(*n),
                edges.iter().filter(|e| &*e.source == *n).cloned().collect(),
            )
        })
        .collect()
}

fn feedback(ports: &[(&str, &str)]) -> HashSet<(Arc<str>, Arc<str>)> {
    ports
        .iter()
        .map(|(n, p)| (Arc::from(*n), Arc::from(*p)))
        .collect()
}

fn back(
    nodes: &[&str],
    edges: &[Edge],
    fb: &[(&str, &str)],
) -> Vec<(String, String, String, String)> {
    find_back_edges(&adjacency(nodes, edges), &feedback(fb))
        .into_iter()
        .map(|(a, b, c, d)| (a.to_string(), b.to_string(), c.to_string(), d.to_string()))
        .collect()
}

fn key(a: &str, b: &str, c: &str, d: &str) -> (String, String, String, String) {
    (a.into(), b.into(), c.into(), d.into())
}

fn the_loop() -> Vec<Edge> {
    vec![
        edge("a", "b"),
        edge("b", "c"),
        Edge::new("c", "out", "a", "rate"),
    ]
}

#[test]
fn test_a_loop_closed_through_a_feedback_port_has_that_edge_as_its_one_back_edge() {
    let perms = [
        ["a", "b", "c"],
        ["a", "c", "b"],
        ["b", "a", "c"],
        ["b", "c", "a"],
        ["c", "a", "b"],
        ["c", "b", "a"],
    ];
    for nodes in perms {
        assert_eq!(
            back(&nodes, &the_loop(), &[("a", "rate")]),
            [key("c", "out", "a", "rate")]
        );
    }
}

#[test]
fn test_an_edge_into_a_feedback_port_is_a_back_edge_outside_a_cycle_too() {
    let edges = [edge("a", "b"), Edge::new("a", "out", "b", "rate")];
    assert_eq!(
        back(&["a", "b"], &edges, &[("b", "rate")]),
        [key("a", "out", "b", "rate")]
    );
}

#[test]
fn test_the_search_never_follows_a_feedback_edge() {
    let edges = [
        edge("b", "c"),
        Edge::new("c", "out", "a", "rate"),
        edge("a", "b"),
    ];
    assert_eq!(
        back(&["b", "c", "a"], &edges, &[("a", "rate")]),
        [key("c", "out", "a", "rate")]
    );
}

#[test]
fn test_a_cycle_with_no_feedback_edge_is_found_as_before() {
    let ring = [edge("a", "b"), edge("b", "c"), edge("c", "a")];
    assert_eq!(
        back(&["a", "b", "c"], &ring, &[]),
        [key("c", "out", "a", "in")]
    );
    assert_eq!(
        back(&["b", "c", "a"], &ring, &[("x", "rate")]),
        [key("a", "out", "b", "in")]
    );
}

// test_slices.py: TestSlice

#[test]
fn test_single_channel() {
    let s = Slice {
        start: 5,
        end: Some(6),
    };
    assert!(!s.is_open());
    assert_eq!(s.length(None), Some(1));
    assert_eq!(s.length(Some(512)), Some(1));
}

#[test]
fn test_range_slice() {
    let s = Slice {
        start: 0,
        end: Some(10),
    };
    assert!(!s.is_open());
    assert_eq!(s.length(None), Some(10));
    assert_eq!(s.length(Some(512)), Some(10));
}

#[test]
fn test_open_ended_slice() {
    let s = Slice {
        start: 5,
        end: None,
    };
    assert!(s.is_open());
    assert_eq!(s.length(None), None);
    assert_eq!(s.length(Some(512)), Some(507));
}
