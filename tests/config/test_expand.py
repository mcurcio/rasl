"""Tests for rasl.config.expand: nodes of graph types as plan nodes (rasl-e1a.2)."""

from __future__ import annotations

import pytest

from rasl.config.document import ConfigError, parse_document
from rasl.config.expand import OutputTarget, expand, path_id
from rasl.config.structure import PortRef, read_graph_lines
from rasl.graph import ConnectKeyError, ConnectValueError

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
    sink = next(block for block in expansion.connect_blocks if block.scope.target(None)[0] == "sink")
    assert sink.place is None
    assert sink.scope.source(PortRef("left", None, None)) == PortRef("left/smooth", None, None)
    assert sink.scope.source(PortRef("left", "raw", None)) == PortRef("left/receive", None, None)
    with pytest.raises(ConnectValueError):
        sink.scope.source(PortRef("left", "nope", None))
    with pytest.raises(ConnectKeyError):
        sink.scope.source(PortRef("nowhere", None, None))

    inner = next(block for block in expansion.connect_blocks if block.scope.target(None)[0] == "left/smooth")
    assert inner.place is expansion.of_type["left"].line.directive
    assert inner.scope.source(PortRef("receive", None, None)) == PortRef("left/receive", None, None)
    assert inner.scope.target("input") == ("left/smooth", "input")


def test_a_setting_with_no_param_values_after_the_id_and_a_connect_are_errors() -> None:
    text = VIEW.replace(
        "node VideoView left { universe 7; smoothing 250ms; }",
        "node VideoView left extra {\n        brightness 2;\n        connect sink;\n    }",
    )
    with pytest.raises(ConfigError) as caught:
        _expand(text)
    found = [(d.code, d.place.span.start.line + 1, d.message) for d in caught.value.diagnostics]
    assert [(code, line) for code, line, _ in found] == [
        ("rasl/node-syntax", 10),
        ("rasl/invalid-node", 11),
        ("rasl/connect", 12),
    ]
    assert "its settings: universe, smoothing" in found[1][2]
    assert found[2][2] == "Node 'left': VideoView has no input ports"
