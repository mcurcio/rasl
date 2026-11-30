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
            "graph Video { node Waveform v; input i v; }\n"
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
            "rasl/graph-syntax",
            "rasl/graph-syntax",
            "rasl/not-supported",
            "rasl/unknown-directive",
            "rasl/node-syntax",
            "rasl/duplicate-id",
        ]

    def test_a_nested_graph_is_an_unknown_directive(self) -> None:
        assert _codes("graph { graph { node Waveform a; } }") == ["rasl/unknown-directive"]

    def test_no_unnamed_block_is_no_graph(self) -> None:
        assert _codes("ui { port 8080; }") == ["rasl/no-graph"]
        assert _codes("graph Video { node Waveform v; }") == ["rasl/no-graph"]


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


def _diagnostics(text: str) -> list[tuple[str, int, str]]:
    with pytest.raises(ConfigError) as caught:
        read_graph_lines(parse_document(text))
    return [
        (diagnostic.code, diagnostic.place.span.start.line + 1, diagnostic.message)
        for diagnostic in caught.value.diagnostics
    ]


class TestGraphTypes:
    """A named ``graph Name { ... }`` defines a node type (rasl-e1a.2)."""

    def test_a_named_graph_is_read_as_a_node_type(self) -> None:
        lines = read_graph_lines(
            parse_document(
                "graph Pulse {\n"
                "    param rate wave.fps;\n"
                "    node Waveform wave { fps 30; }\n"
                "    node Smooth smooth { connect wave input; }\n"
                "    output out smooth;\n"
                "    output raw wave.output;\n"
                "}\n"
                "graph { node Pulse p; }\n"
            )
        )
        pulse = lines.types["Pulse"]
        assert [line.id for line in pulse.nodes] == ["wave", "smooth"]
        assert [(param.name, param.node, param.key) for param in pulse.params] == [("rate", "wave", "fps")]
        assert [(output.name, output.node, output.port) for output in pulse.outputs] == [
            ("out", "smooth", None),
            ("raw", "wave", "output"),
        ]
        assert pulse.node("smooth") is pulse.nodes[1]
        assert [(line.id, line.type) for line in lines.nodes] == [("p", "Pulse")]

    def test_param_and_output_lines_that_do_not_read(self) -> None:
        text = (
            "graph Pulse {\n"
            "    node Waveform wave;\n"
            "    param rate;\n"  # 3: one value
            "    param rate wave;\n"  # 4: not node.key
            "    param rate other.fps;\n"  # 5: not a node of the graph
            "    param fps wave.fps;\n"
            "    param fps wave.output_channels;\n"  # 7: a name twice
            "    output out wave[0~3];\n"  # 8: a slice
            "    output out wave;\n"
            "    output out wave;\n"  # 10: a name twice
            "    output raw nowhere;\n"  # 11: not a node of the graph
            "}\n"
            "graph { node Waveform a; }\n"
        )
        found = _diagnostics(text)
        assert [(code, line) for code, line, _ in found] == [
            ("rasl/graph-type-line", line) for line in (3, 4, 5, 7, 8, 10, 11)
        ]
        assert "'nowhere' is not a node of this graph" in found[-1][2]

    def test_two_types_with_one_name_name_the_first(self) -> None:
        text = "graph A { node Waveform w; }\ngraph A { node Waveform v; }\ngraph { node Waveform a; }\n"
        assert _diagnostics(text) == [("rasl/type-name-clash", 2, "graph A is also written at config:1")]

    def test_input_ports_and_types_inside_types_are_not_supported(self) -> None:
        text = (
            "graph Inner { node Waveform w; output out w; }\n"
            "graph Outer {\n"
            "    input in w;\n"
            "    node Inner i;\n"
            "    group g;\n"
            "}\n"
            "graph { node Waveform a; }\n"
        )
        assert [(code, line) for code, line, _ in _diagnostics(text)] == [
            ("rasl/not-supported", 3),
            ("rasl/unknown-directive", 5),
            ("rasl/not-supported", 4),
        ]

    def test_a_connect_in_a_type_reaches_only_its_own_nodes(self) -> None:
        # Mutation probe (c): falling back to the running graph's names would accept `sink`
        text = (
            "graph Pulse {\n"
            "    node Waveform wave;\n"
            "    node Smooth smooth { connect sink input; }\n"
            "    output out smooth;\n"
            "}\n"
            "graph { node ConsoleSink sink; node Pulse p; }\n"
        )
        [(code, line, message)] = _diagnostics(text)
        assert (code, line) == ("rasl/graph-type-scope", 3)
        assert "'sink' is not a node of this graph" in message
