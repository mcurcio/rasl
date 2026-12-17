"""Tests for rasl.config.expand: nodes of graph types as plan nodes (rasl-e1a.2, rasl-e1a.4)."""

from __future__ import annotations

import pytest

from rasl.config.document import ConfigError, parse_document
from rasl.config.expand import OutputTarget, expand, expand_type, path_id
from rasl.config.node_directive import node_config
from rasl.config.structure import PortRef, read_graph_lines
from rasl.graph import ConnectKeyError, ConnectValueError
from rasl.nodes.color.accent import AccentNode

VIEW = """\
graph VideoView {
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
"""


def _expand(text: str):
    return expand(read_graph_lines(parse_document(text)))


def test_path_ids_join_owner_and_inner_id() -> None:
    assert path_id("left", "smooth") == "left/smooth"


def test_a_node_of_a_graph_type_runs_as_its_types_nodes() -> None:
    expansion = _expand(VIEW)

    assert [(node.path_id, node.type, node.owner) for node in expansion.nodes] == [
        ("left/receive", "SacnUniverse", "left"),
        ("left/smooth", "Smooth", "left"),
        ("sink", "ConsoleSink", "sink"),
    ]
    left = expansion.of_type["left"]
    assert left.inner == ("left/receive", "left/smooth")
    assert dict(left.outputs) == {
        "out": OutputTarget("left/smooth", None),
        "raw": OutputTarget("left/receive", None),
    }
    assert expansion.plan_ids("left") == ("left/receive", "left/smooth")
    assert expansion.plan_ids("sink") == ("sink",)
    # errors about an inner node are placed on its owner's node line
    receive = expansion.node("left/receive")
    assert receive is not None and receive.place is left.line.directive


def test_settings_become_param_values_of_the_inner_nodes_they_name() -> None:
    expansion = _expand(VIEW)
    receive, smooth = expansion.node("left/receive"), expansion.node("left/smooth")
    assert receive is not None and smooth is not None
    assert [(value.key, value.directive.name) for value in receive.params] == [("universe", "universe")]
    assert [(value.key, value.directive.name) for value in smooth.params] == [("smooth_period", "smoothing")]


def test_scopes_resolve_names_to_plan_ids() -> None:
    expansion = _expand(VIEW)
    sink = next(block for block in expansion.connect_blocks if block.node == "sink")
    assert sink.place is None
    assert sink.scope.source(PortRef("left", None, None)) == PortRef("left/smooth", None, None)
    assert sink.scope.source(PortRef("left", "raw", None)) == PortRef("left/receive", None, None)
    with pytest.raises(ConnectValueError):
        sink.scope.source(PortRef("left", "nope", None))
    with pytest.raises(ConnectKeyError):
        sink.scope.source(PortRef("nowhere", None, None))

    inner = next(block for block in expansion.connect_blocks if block.node == "left/smooth")
    assert inner.place is expansion.of_type["left"].line.directive
    assert inner.scope.source(PortRef("receive", None, None)) == PortRef("left/receive", None, None)
    assert inner.scope.target("input") == ("left/smooth", "input")


def test_a_setting_with_no_param_and_values_after_the_id_are_errors() -> None:
    text = VIEW.replace(
        "node VideoView left { universe 7; smoothing 250ms; }",
        "node VideoView left extra {\n        brightness 2;\n    }",
    )
    with pytest.raises(ConfigError) as caught:
        _expand(text)
    found = [(d.code, d.place.span.start.line + 1, d.message) for d in caught.value.diagnostics]
    assert [(code, line) for code, line, _ in found] == [
        ("rasl/node-syntax", 10),
        ("rasl/invalid-node", 11),
    ]
    assert "its settings: universe, smoothing" in found[1][2]


BLEND = """\
graph Blend {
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
"""


class TestInputs:
    """An input port of a node of a graph type is a plan node of its own (rasl-e1a.4)."""

    def test_each_input_is_a_plan_node_under_the_nodes_path_id(self) -> None:
        expansion = _expand(BLEND)
        tint = expansion.of_type["tint"]
        assert dict(tint.inputs) == {"a": "tint/a", "b": "tint/b"}
        assert tint.inner == ("tint/a", "tint/b", "tint/mix")
        found = expansion.node("tint/a")
        assert found is not None
        assert (found.kind, found.type, found.owner) == ("input", "", "tint")
        assert found.place is tint.line.directive

    def test_an_outside_connect_fills_the_input_it_names_the_first_by_default(self) -> None:
        tint = next(block for block in _expand(BLEND).connect_blocks if block.node == "tint")
        assert tint.place is None  # errors go on the outside connect line
        assert tint.scope.target(None) == ("tint/a", "in")
        assert tint.scope.target("b") == ("tint/b", "in")
        with pytest.raises(ConnectValueError, match="no input port 'c'"):
            tint.scope.target("c")

    def test_an_inner_line_reads_its_own_nodes_input_not_a_running_node_of_that_name(self) -> None:
        # Mutation probe (d): the running graph has a node `a` too
        mix = next(block for block in _expand(BLEND).connect_blocks if block.node == "tint/mix")
        assert mix.scope.source(PortRef("a", None, None)) == PortRef("tint/a", None, None)
        assert mix.scope.target("b") == ("tint/mix", "b")


class TestTypesInsideTypes:
    """A node of a graph type inside a type's graph expands one level deeper (rasl-e1a.4)."""

    def test_path_ids_reach_every_depth(self) -> None:
        expansion = _expand(BLEND)
        assert expansion.plan_ids("room") == ("room/left/a", "room/left/b", "room/left/mix")
        assert set(expansion.of_type) == {"room", "room/left", "tint"}
        left = expansion.of_type["room/left"]
        assert dict(left.inputs) == {"a": "room/left/a", "b": "room/left/b"}
        assert dict(expansion.of_type["room"].outputs) == {"out": OutputTarget("room/left/mix", None)}
        mix = expansion.node("room/left/mix")
        assert mix is not None and mix.owner == "room"

    def test_a_param_reaches_through_a_type_inside_a_type(self) -> None:
        mix = _expand(BLEND).node("room/left/mix")
        assert mix is not None
        # room's own setting wins over the value Room's graph gives left
        [value] = mix.params
        assert (value.key, value.directive.values[0].text) == ("mix", "0.25")

    def test_without_a_setting_the_type_graphs_value_is_given(self) -> None:
        mix = _expand(BLEND.replace("node Room room { amount 0.25; }", "node Room room;")).node(
            "room/left/mix"
        )
        assert mix is not None
        [value] = mix.params
        assert value.directive.values[0].text == "0.5"


ROOM = """\
graph Blend {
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
"""


def test_a_types_graph_expands_on_its_own_under_its_local_ids() -> None:
    """The editor's view of a type comes from the rules a node of the type runs by."""
    lines = read_graph_lines(parse_document(ROOM))
    room = expand_type(lines, lines.types["Room"])

    assert [(node.path_id, node.kind) for node in room.expansion.nodes] == [
        ("level", "input"),
        ("left/a", "input"),
        ("left/mix", "node"),
        ("right/a", "input"),
        ("right/mix", "node"),
    ]
    assert dict(room.inputs) == {"level": "level"}
    # The output reads a node of a graph type: followed to the plan node its default output reads
    assert dict(room.outputs) == {"out": OutputTarget("left/mix", None)}
    # A setting the nested type does not have is found, not raised
    assert [problem.message for problem in room.problems] == [
        "Invalid config for node 'right': Blend has no setting 'nope' (its settings: amount)"
    ]
    blend = expand_type(lines, lines.types["Blend"])
    assert dict(blend.outputs) == {"out": OutputTarget("mix", None)}


PICK = """\
graph Pick {
    param ms a.min_saturation b.min_saturation;
    node HueHistogram a { min_saturation 0.1; }
    node Accent b;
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
"""


class TestParamFanOut:
    """One ``param`` line gives a node's setting to every target it names (J10)."""

    @staticmethod
    def _min_saturation(text: str, node_id: str) -> float:
        lines = read_graph_lines(parse_document(text))
        node = expand(lines).node(node_id)
        assert node is not None
        _, config = node_config(
            node.type, node.path_id, node.directive, lines.tree, node.params, node.supplied
        )
        return float(config.min_saturation)

    def test_a_written_setting_reaches_every_target(self) -> None:
        # Mutation probe: giving the value to targets[0] only leaves p/b at its default
        assert self._min_saturation(PICK, "p/a") == 0.2
        assert self._min_saturation(PICK, "p/b") == 0.2

    def test_through_a_type_inside_a_type_it_reaches_both_leaves(self) -> None:
        assert self._min_saturation(PICK, "r/inner/a") == 0.3
        assert self._min_saturation(PICK, "r/inner/b") == 0.3

    def test_without_a_setting_each_target_keeps_its_own_line(self) -> None:
        text = PICK.replace("node Pick p { ms 0.2; }", "node Pick p;")
        assert self._min_saturation(text, "p/a") == 0.1
        assert self._min_saturation(text, "p/b") == AccentNode.Config.model_fields["min_saturation"].default
