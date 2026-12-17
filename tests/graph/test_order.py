"""toposort_with_cycles and find_back_edges: the order of a graph that holds a cycle, and its late edges."""

from __future__ import annotations

from itertools import permutations

import pytest

from rasl.graph.edge import Edge
from rasl.graph.order import find_back_edges, toposort_with_cycles


def _edge(source: str, target: str) -> Edge:
    return Edge(source=source, source_port="out", target=target, target_port="in")


def test_an_acyclic_graph_is_ordered_sources_first() -> None:
    order, cycles = toposort_with_cycles(["c", "b", "a"], [_edge("a", "b"), _edge("b", "c")])
    assert order == ("a", "b", "c")
    assert cycles == []


@pytest.mark.parametrize(
    ("nodes", "expected"),
    [
        (["zeta", "alpha", "mid"], ("zeta", "alpha", "mid")),
        (["alpha", "mid", "zeta"], ("alpha", "mid", "zeta")),
        (["mid", "zeta", "alpha"], ("mid", "zeta", "alpha")),
    ],
)
def test_a_cycle_is_broken_at_the_first_node_given(nodes: list[str], expected: tuple[str, ...]) -> None:
    """It was broken at whichever node a set of strings yielded first, which differs between
    processes (rasl-pd0.16)."""
    ring = [_edge("zeta", "alpha"), _edge("alpha", "mid"), _edge("mid", "zeta")]
    order, cycles = toposort_with_cycles(nodes, ring)
    assert order == expected
    assert len(cycles) == 1


def test_nodes_behind_a_cycle_follow_it() -> None:
    edges = [_edge("a", "b"), _edge("b", "a"), _edge("b", "sink")]
    order, _cycles = toposort_with_cycles(["sink", "b", "a"], edges)
    assert order == ("b", "a", "sink")


def _adjacency(nodes: list[str], edges: list[Edge]) -> dict[str, list[Edge]]:
    adjacency: dict[str, list[Edge]] = {node: [] for node in nodes}
    for edge in edges:
        adjacency[edge.source].append(edge)
    return adjacency


_LOOP = [
    _edge("a", "b"),
    _edge("b", "c"),
    Edge(source="c", source_port="out", target="a", target_port="rate"),
]


@pytest.mark.parametrize("nodes", [list(p) for p in permutations(["a", "b", "c"])])
def test_a_loop_closed_through_a_feedback_port_has_that_edge_as_its_one_back_edge(nodes: list[str]) -> None:
    back = find_back_edges(_adjacency(nodes, _LOOP), frozenset({("a", "rate")}))
    assert back == {("c", "out", "a", "rate")}


def test_an_edge_into_a_feedback_port_is_a_back_edge_outside_a_cycle_too() -> None:
    edges = [_edge("a", "b"), Edge(source="a", source_port="out", target="b", target_port="rate")]
    back = find_back_edges(_adjacency(["a", "b"], edges), frozenset({("b", "rate")}))
    assert back == {("a", "out", "b", "rate")}


def test_the_search_never_follows_a_feedback_edge() -> None:
    """Followed, c -> a.rate would reach a first and leave a -> b as the back edge for b, c, a."""
    edges = [
        _edge("b", "c"),
        Edge(source="c", source_port="out", target="a", target_port="rate"),
        _edge("a", "b"),
    ]
    back = find_back_edges(_adjacency(["b", "c", "a"], edges), frozenset({("a", "rate")}))
    assert back == {("c", "out", "a", "rate")}


def test_a_cycle_with_no_feedback_edge_is_found_as_before() -> None:
    ring = [_edge("a", "b"), _edge("b", "c"), _edge("c", "a")]
    assert find_back_edges(_adjacency(["a", "b", "c"], ring)) == {("c", "out", "a", "in")}
    assert find_back_edges(_adjacency(["b", "c", "a"], ring), frozenset({("x", "rate")})) == {
        ("a", "out", "b", "in")
    }
