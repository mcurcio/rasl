"""Tests for rasl.config.structure: the one reader of graph lines (rasl-e1a.1)."""

from __future__ import annotations

import pytest

from rasl.config.document import ConfigError, Directive, parse_document, use_origin
from rasl.config.structure import in_running_graph, read_graph_lines


def _codes(text: str) -> list[str]:
    with pytest.raises(ConfigError) as caught:
        read_graph_lines(parse_document(text))
    return [diagnostic.code for diagnostic in caught.value.diagnostics]


def _walk(directive: Directive):
    yield directive
    for child in directive.block or ():
        yield from _walk(child)


class TestReadGraphLines:
    def test_every_unnamed_block_in_reading_order(self) -> None:
        lines = read_graph_lines(
            parse_document("graph { node Waveform a; }\nui { port 8080; }\ngraph { node ConsoleSink s; }\n")
        )
        assert len(lines.blocks) == 2
        assert [(line.id, line.type) for line in lines.nodes] == [("a", "Waveform"), ("s", "ConsoleSink")]
        assert lines.node("s") is lines.nodes[1]
        assert lines.node("nope") is None

    def test_both_node_forms_are_read(self) -> None:
        lines = read_graph_lines(parse_document("graph { node w { type Waveform; } node Color c rgb; }"))
        assert [(line.id, line.type) for line in lines.nodes] == [("w", "Waveform"), ("c", "Color")]

    def test_every_problem_is_reported_at_once(self) -> None:
        text = (
            "graph Video { node Waveform v; }\n"
            "graph {\n"
            "    node Waveform a;\n"
            "    group g;\n"
            "    node;\n"
            "    node ConsoleSink a;\n"
            "}\n"
            "graph one two { }\n"
            "graph;\n"
        )
        assert _codes(text) == [
            "rasl/not-supported",
            "rasl/graph-syntax",
            "rasl/graph-syntax",
            "rasl/unknown-directive",
            "rasl/node-syntax",
            "rasl/duplicate-id",
        ]

    def test_a_nested_graph_is_an_unknown_directive(self) -> None:
        assert _codes("graph { graph { node Waveform a; } }") == ["rasl/unknown-directive"]

    def test_no_unnamed_block_is_no_graph(self) -> None:
        assert _codes("ui { port 8080; }") == ["rasl/no-graph"]
        assert _codes("graph Video { node Waveform v; }") == ["rasl/not-supported", "rasl/no-graph"]


class TestInRunningGraph:
    def test_only_nodes_directly_in_an_unnamed_top_level_block(self) -> None:
        tree = parse_document(
            "graph Video { node Waveform inner; }\n"
            "graph { node ConsoleSink s { node Waveform nested; } }\n"
            "node Waveform top;\n"
        )
        found = [
            directive.values[1].text
            for top in tree.block
            for directive in _walk(top)
            if in_running_graph(directive)
        ]
        assert found == ["s"]


class TestUseOrigin:
    def test_the_outermost_use_names_the_written_line(self) -> None:
        tree = parse_document(
            "@snippet one $n { node Waveform $n; }\n"
            "@snippet two $n { @use one $n; }\n"
            "graph {\n    node Waveform plain;\n    @use two made;\n}\n"
        )
        plain, made = read_graph_lines(tree).nodes
        assert use_origin(plain.directive.origin.via) is None
        origin = use_origin(made.directive.origin.via)
        assert origin is not None
        assert origin.snippet == "two"
        assert (origin.path, origin.offset) == ("config", tree.graph.documents["config"].text.index("@use two"))
