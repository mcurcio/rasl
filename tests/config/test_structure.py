"""Tests for rasl.config.structure: the one reader of graph lines (rasl-e1a.1)."""

from __future__ import annotations

import pytest

from rasl.config.build import build_plan
from rasl.config.document import ConfigError, Directive, load_document, parse_document, use_origin
from rasl.config.structure import ParamTarget, in_running_graph, read_graph_lines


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
            "rasl/graph-type-line",
            "rasl/unknown-directive",
            "rasl/node-syntax",
            "rasl/duplicate-id",
        ]

    def test_a_nested_graph_is_an_unknown_directive(self) -> None:
        assert _codes("graph { graph { node Waveform a; } }") == ["rasl/unknown-directive"]

    def test_a_clock_block_is_refused_naming_the_rust_runtime(self) -> None:
        text = "graph {\n    clock slow { rate 0.5; node Waveform a; }\n}\n"
        assert _codes(text) == ["rasl/clock-unsupported"]
        assert "Rust runtime" in _diagnostics(text)[0][2]
        assert _codes("graph Look { clock c { node Waveform a; } }\ngraph { node Look l; }") == [
            "rasl/clock-unsupported"
        ]

    @pytest.mark.parametrize(
        "text",
        [
            "graph { node Waveform a { clock { rate 0.5; } } }",
            "graph Look { node Waveform a { clock { rate 0.5; } } }\ngraph { node Look l; }",
            "graph Look { node Waveform a; }\ngraph { node Look l { clock { rate 0.5; } } }",
            "graph { clock { rate 1; } node Waveform a; }",
        ],
        ids=["node", "type-node", "nested-graph-node", "graph-body"],
    )
    def test_a_clock_settings_block_is_refused_wherever_it_is_written(self, text: str) -> None:
        """The load's only error is the refusal, placed on the clock line: a node's block
        never reports its clock key as an unknown setting."""
        with pytest.raises(ConfigError) as caught:
            build_plan(parse_document(text))
        [diagnostic] = caught.value.diagnostics
        assert diagnostic.code == "rasl/clock-unsupported"
        assert "Rust runtime" in diagnostic.message
        assert text[diagnostic.place.span.start.offset :].startswith("clock")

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
        assert [(param.name, param.targets) for param in pulse.params] == [("rate", (ParamTarget("wave", "fps"),))]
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

    def test_a_param_line_gives_one_setting_to_each_of_its_targets_in_order(self) -> None:
        lines = read_graph_lines(
            parse_document(
                "graph Pick {\n"
                "    param ms a.min_saturation b.min_saturation;\n"
                "    node HueHistogram a;\n"
                "    node Accent b;\n"
                "    output table a;\n"
                "}\n"
                "graph { node Pick p; }\n"
            )
        )
        [param] = lines.types["Pick"].params
        assert param.name == "ms"
        assert param.targets == (ParamTarget("a", "min_saturation"), ParamTarget("b", "min_saturation"))

    def test_fan_out_param_lines_that_do_not_read(self) -> None:
        # Mutation probe: dropping the duplicate-target check accepts line 5
        text = (
            "graph Pick {\n"
            "    node HueHistogram a;\n"
            "    node Accent b;\n"
            "    param ms;\n"  # 4: no target
            "    param ms a.min_saturation a.min_saturation;\n"  # 5: a target twice
            "    param ms a.min_saturation other.min_saturation;\n"  # 6: a target node not in the graph
            "    param ms a.min_saturation { x 1; }\n"  # 7: a block
            "    output table a;\n"
            "}\n"
            "graph { node Pick p; }\n"
        )
        found = _diagnostics(text)
        assert [(code, line) for code, line, _ in found] == [("rasl/graph-type-line", line) for line in (4, 5, 6, 7)]
        form = "param takes a setting and one or more targets, like 'param <setting> <node>.<key> [<node>.<key> ...]'"
        assert found[0][2] == f"graph Pick: {form}"
        assert found[1][2] == "graph Pick: param 'ms' gives 'a.min_saturation' twice"
        assert found[2][2] == "graph Pick: 'other' is not a node of this graph"
        assert found[3][2] == f"graph Pick: {form}"

    def test_each_target_into_a_type_inside_a_type_names_one_of_its_settings(self) -> None:
        text = (
            "graph Inner { param rate w.fps; node Waveform w; output out w; }\n"
            "graph Outer {\n"
            "    node Inner i;\n"
            "    node Waveform v;\n"
            "    param speed v.fps i.fps;\n"  # 5: the second target names no setting of Inner
            "    output ok i;\n"
            "}\n"
            "graph { node Outer o; }\n"
        )
        found = _diagnostics(text)
        assert [(code, line) for code, line, _ in found] == [("rasl/graph-type-line", 5)]
        assert "'i' is a Inner, which has no setting 'fps' (its settings: rate)" in found[0][2]

    def test_two_types_with_one_name_name_the_first(self) -> None:
        text = "graph A { node Waveform w; }\ngraph A { node Waveform v; }\ngraph { node Waveform a; }\n"
        assert _diagnostics(text) == [("rasl/type-name-clash", 2, "graph A is also written at config:1")]

    def test_input_lines_are_read_in_order_and_a_type_may_use_another(self) -> None:
        lines = read_graph_lines(
            parse_document(
                "graph Inner { input x; node Smooth s { connect x; } output out s; }\n"
                "graph Outer {\n"
                "    input a;\n"
                "    input b;\n"
                "    node Inner i { connect b; }\n"
                "    output out i;\n"
                "}\n"
                "graph { node Outer o; }\n"
            )
        )
        outer = lines.types["Outer"]
        assert [(port.name, port.directive.name) for port in outer.inputs] == [("a", "input"), ("b", "input")]
        assert [(line.id, line.type) for line in outer.nodes] == [("i", "Inner")]

    def test_input_lines_that_do_not_read(self) -> None:
        text = (
            "graph Pulse {\n"
            "    node Waveform wave;\n"
            "    input in wave;\n"  # 3: two values
            "    input wave;\n"  # 4: an inner node's id
            "    input a;\n"
            "    input a;\n"  # 6: a name twice
            "    group g;\n"  # 7: unknown
            "}\n"
            "graph { node Waveform w; }\n"
        )
        found = _diagnostics(text)
        assert [(code, line) for code, line, _ in found] == [
            ("rasl/unknown-directive", 7),
            ("rasl/graph-type-line", 3),
            ("rasl/graph-type-line", 4),
            ("rasl/graph-type-line", 6),
        ]
        assert "input 'wave' has the id of a node of this graph" in found[2][2]

    def test_param_and_output_lines_into_a_type_inside_a_type_name_its_settings_and_ports(self) -> None:
        text = (
            "graph Inner { param rate w.fps; node Waveform w; output out w; }\n"
            "graph Outer {\n"
            "    node Inner i;\n"
            "    param speed i.fps;\n"  # 4: Inner has no setting fps
            "    output out i.raw;\n"  # 5: Inner has no output raw
            "    output ok i;\n"
            "}\n"
            "graph { node Outer o; }\n"
        )
        found = _diagnostics(text)
        assert [(code, line) for code, line, _ in found] == [
            ("rasl/graph-type-line", 4),
            ("rasl/graph-type-line", 5),
        ]
        assert "'i' is a Inner, which has no setting 'fps' (its settings: rate)" in found[0][2]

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
        assert "'sink' is not a node or input of this graph" in message

    def test_a_connect_in_a_type_may_read_its_inputs(self) -> None:
        lines = read_graph_lines(
            parse_document(
                "graph Pulse { input level; node Smooth smooth { connect level; } output out smooth; }\n"
                "graph { node Pulse p; }\n"
            )
        )
        assert [port.name for port in lines.types["Pulse"].inputs] == ["level"]


class TestTypeChecks:
    """Checks made once per type: place, cycles, names (rasl-e1a.4)."""

    def test_a_type_that_uses_itself_is_a_cycle_on_its_first_types_line(self) -> None:
        text = (
            "graph Solo { node Solo s; }\n"
            "graph Pair { node Other o; }\n"
            "graph Other { node Pair p; }\n"
            "graph { node Waveform w; }\n"
        )
        assert _diagnostics(text) == [
            ("rasl/graph-type-cycle", 1, "graph Solo uses itself: Solo -> Solo"),
            ("rasl/graph-type-cycle", 2, "graph Pair uses itself: Pair -> Other -> Pair"),
        ]

    def test_a_cycle_is_named_from_its_first_type_in_reading_order(self) -> None:
        text = (
            "graph Entry { node Late l; }\n"
            "graph Early { node Late l; }\n"
            "graph Late { node Early e; }\n"
            "graph { node Waveform w; }\n"
        )
        assert _diagnostics(text) == [("rasl/graph-type-cycle", 2, "graph Early uses itself: Early -> Late -> Early")]

    @pytest.mark.parametrize(
        ("name", "cls"),
        [("Smooth", "rasl.nodes.effects.smooth.SmoothNode"), ("SineSource", "rasl.nodes.debug.sine_source.SineSourceNode")],
    )
    def test_a_type_named_like_a_registered_node_type_or_alias_names_both(self, name: str, cls: str) -> None:
        # Mutation probe (c): checking primary names only would let the alias `SineSource` load
        text = f"graph {name} {{ node Waveform w; output out w; }}\ngraph {{ node Waveform a; }}\n"
        [(code, line, message)] = _diagnostics(text)
        assert (code, line) == ("rasl/type-name-clash", 1)
        assert f"graph {name} (at config:1)" in message
        assert cls in message

    def test_a_written_id_may_not_hold_a_slash(self) -> None:
        text = (
            "graph Pulse { node Waveform in/side; }\n"
            "graph {\n"
            "    node Smooth a/b;\n"
            "}\n"
        )
        found = _diagnostics(text)
        assert [(code, line) for code, line, _ in found] == [("rasl/node-id", 1), ("rasl/node-id", 3)]
        assert "Node id 'a/b' holds '/'" in found[1][2]

    def test_a_named_graph_made_by_a_snippet_is_misplaced(self) -> None:
        text = (
            "@snippet kit { graph Kit { node Waveform w; output out w; } }\n"
            "@use kit;\n"
            "graph { node Waveform a; }\n"
        )
        [(code, line, message)] = _diagnostics(text)
        assert (code, line) == ("rasl/graph-type-place", 1)
        assert "@use of a snippet" in message

    def test_a_named_graph_inside_a_graph_is_misplaced(self) -> None:
        text = "graph {\n    node Waveform a;\n    graph Kit { node Waveform w; }\n}\n"
        assert [(code, line) for code, line, _ in _diagnostics(text)] == [("rasl/graph-type-place", 3)]

    def test_a_named_graph_in_a_file_included_twice_is_misplaced(self, tmp_path) -> None:
        (tmp_path / "kit.conf").write_text("graph Kit { node Waveform w; output out w; }\n")
        root = tmp_path / "rasl.conf"
        root.write_text('@include "kit.conf";\n@include "kit.conf";\ngraph { node Kit k; }\n')
        with pytest.raises(ConfigError) as caught:
            read_graph_lines(load_document(root))
        [diagnostic] = caught.value.diagnostics
        assert diagnostic.code == "rasl/graph-type-place"
        assert "included more than once" in diagnostic.message

    def test_a_named_graph_in_a_file_included_once_is_a_type(self, tmp_path) -> None:
        (tmp_path / "kit.conf").write_text("graph Kit { node Waveform w; output out w; }\n")
        root = tmp_path / "rasl.conf"
        root.write_text('@include "kit.conf";\ngraph { node Kit k; }\n')
        assert list(read_graph_lines(load_document(root)).types) == ["Kit"]
