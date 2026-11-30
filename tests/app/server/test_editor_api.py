"""The graph editor's GraphQL: the config as written, node types, and edits."""

from __future__ import annotations

import asyncio
from pathlib import Path

import pytest

from rasl.app.server.graphql_api import RASLContext, schema
from rasl.app.server.state import AppState
from rasl.config import ConfigSession
from rasl.runtime import Runtime

CONFIG = """\
graph {
    node cron minute * * * * *;
    node ConsoleSink sink {
        fps 1;
        connect minute;
    }
}
"""


@pytest.fixture
def config(tmp_path: Path) -> Path:
    path = tmp_path / "rasl.conf"
    path.write_text(CONFIG)
    return path


class Client:
    """Runs GraphQL against the schema with an app state, as the server does."""

    def __init__(self, session: ConfigSession, watched: bool = True) -> None:
        self.state = AppState(runtime=Runtime(session.plan), plan=session.plan, session=session if watched else None)


@pytest.fixture
def client(config: Path) -> Client:
    return Client(ConfigSession(config))


def _gql(client: Client, query: str, **variables) -> dict:
    result = asyncio.run(
        schema.execute(query, variable_values=variables, context_value=RASLContext(state=client.state))
    )
    assert result.errors is None, result.errors
    return result.data


GRAPH = """
{ configGraph { version editable
    nodes { id type place { line } locked outputs { name types default components } inputs { name } }
    edges { target source sourceNode sourcePort targetPort place { line } }
    error { message } } }
"""

APPLY = """
mutation($v: String!, $edits: [EditInput!]!) {
  applyEdits(baseVersion: $v, edits: $edits) {
    ok version saved conflict
    refused { index message }
    changes { diff }
    error { message line connection { problem source { node port } target { node port } } }
  }
}
"""


def test_the_graph_as_written(client: Client) -> None:
    graph = _gql(client, GRAPH)["configGraph"]
    assert graph["editable"] and graph["error"] is None
    assert [(n["id"], n["type"], n["place"]["line"]) for n in graph["nodes"]] == [
        ("minute", "cron", 2),
        ("sink", "ConsoleSink", 3),
    ]
    assert graph["nodes"][0]["outputs"] == [{"name": "out", "types": ["bool"], "default": True, "components": None}]
    assert graph["edges"] == [
        {"target": "sink", "source": "minute", "sourceNode": "minute", "sourcePort": "out",
         "targetPort": "dmx", "place": {"line": 5}}
    ]


def test_node_types_and_a_preview(client: Client) -> None:
    names = [t["name"] for t in _gql(client, "{ nodeTypes { name } }")["nodeTypes"]]
    assert "Waveform" in names and "WaveformNode" not in names
    preview = _gql(
        client,
        '{ previewNode(type: "SacnUniverse", settings: [{key: "universe", values: "1"}]) '
        "{ outputs { name } error } }",
    )["previewNode"]
    assert preview == {"outputs": [{"name": "dmx"}, {"name": "count"}, {"name": "terminated"}], "error": None}


def test_an_applied_batch_is_saved(client: Client, config: Path) -> None:
    version = _gql(client, GRAPH)["configGraph"]["version"]
    outcome = _gql(
        client,
        APPLY,
        v=version,
        edits=[
            {"addNode": {"type": "ConsoleSink", "id": "debug", "settings": [{"key": "fps", "values": "2"}]}},
            {"connect": {"source": "minute", "target": "debug"}},
        ],
    )["applyEdits"]
    assert outcome["ok"] and outcome["saved"] == [str(config)]
    assert "+    node ConsoleSink debug {" in outcome["changes"][0]["diff"]
    assert "connect minute;" in config.read_text().split("debug")[1]
    assert outcome["version"] == _gql(client, GRAPH)["configGraph"]["version"]


def test_a_batch_that_does_not_build_names_the_connection(client: Client, config: Path) -> None:
    version = _gql(client, GRAPH)["configGraph"]["version"]
    outcome = _gql(client, APPLY, v=version, edits=[{"connect": {"source": "minute", "target": "sink"}}])["applyEdits"]
    assert not outcome["ok"] and outcome["saved"] == []
    assert outcome["error"]["line"] == 6
    assert outcome["error"]["connection"] == {
        "problem": "DUPLICATE",
        "source": {"node": "minute", "port": "out"},
        "target": {"node": "sink", "port": "dmx"},
    }
    assert config.read_text() == CONFIG


def test_a_refused_edit_and_a_conflict_are_answers(client: Client, config: Path) -> None:
    version = _gql(client, GRAPH)["configGraph"]["version"]
    refused = _gql(client, APPLY, v=version, edits=[{"removeNode": {"id": "nope"}}])["applyEdits"]
    assert refused["refused"] == {"index": 0, "message": "No node 'nope' in the graph"}
    stale = _gql(client, APPLY, v="old", edits=[{"removeNode": {"id": "sink"}}])["applyEdits"]
    assert stale["conflict"] and not stale["ok"]


def test_without_a_watched_config_nothing_is_editable(config: Path) -> None:
    client = Client(ConfigSession(config), watched=False)
    assert _gql(client, "{ configGraph { version } }")["configGraph"] is None
    outcome = _gql(client, APPLY, v="x", edits=[{"removeNode": {"id": "sink"}}])["applyEdits"]
    assert "--no-watch" in outcome["refused"]["message"]


def test_settings_carry_where_their_value_comes_from(tmp_path: Path) -> None:
    path = tmp_path / "rasl.conf"
    path.write_text("@set $rate 2;\ngraph {\n    node ConsoleSink sink { fps $rate; }\n}\n")
    client = Client(ConfigSession(path))
    graph = _gql(client, "{ configGraph { version nodes { settings { key index values written definition { kind name uses } } } } }")
    assert graph["configGraph"]["nodes"][0]["settings"] == [
        {"key": "fps", "index": 0, "values": "2", "written": "$rate", "definition": {"kind": "variable", "name": "rate", "uses": 1}}
    ]
    outcome = _gql(
        client,
        APPLY,
        v=graph["configGraph"]["version"],
        edits=[{"setSetting": {"node": "sink", "key": "fps", "values": "4", "scope": "definition"}}],
    )["applyEdits"]
    assert outcome["ok"], outcome
    assert path.read_text().startswith("@set $rate 4;")


def test_payload_types_say_what_a_port_takes(client: Client) -> None:
    types = {t["name"]: t for t in _gql(client, "{ payloadTypes { name components takes } }")["payloadTypes"]}
    assert "matrix" in types["bool"]["takes"]
    assert types["color:hsbk"]["components"] == 4
    assert "color:hsl" not in types["color:hsbk"]["takes"]


def test_the_connection_problems_mirror_the_graphs() -> None:
    from rasl.app.server.editor_api import ConnectionProblem
    from rasl.graph import ConnectProblem

    assert {p.name: p.value for p in ConnectionProblem} == {p.name: p.value for p in ConnectProblem}
    assert {"MULTIPLE", "NOT_SLICEABLE"} <= set(ConnectionProblem.__members__)


def test_a_counter_port_takes_only_counters(client: Client) -> None:
    types = {t["name"]: t for t in _gql(client, "{ payloadTypes { name takes } }")["payloadTypes"]}
    assert types["counter"]["takes"] == ["counter"]
    assert "counter" not in types["matrix"]["takes"]


def test_a_reshape_preview_shows_its_ports(client: Client) -> None:
    preview = _gql(
        client,
        '{ previewNode(type: "Reshape", settings: [{key: "components", values: "3"}]) '
        "{ inputs { name } outputs { name components } error } }",
    )["previewNode"]
    assert preview == {
        "inputs": [{"name": "input"}],
        "outputs": [{"name": "output", "components": 3}],
        "error": None,
    }


TYPED = """\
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

TYPED_GRAPH = """
{ configGraph {
    nodes { id type planNodes settings { key values } inputs { name } outputs { name default } error }
    edges { target source sourceNode sourcePort }
    error { message } } }
"""


def test_a_node_of_a_graph_type_is_one_ordinary_node(tmp_path: Path) -> None:
    path = tmp_path / "rasl.conf"
    path.write_text(TYPED)
    graph = _gql(Client(ConfigSession(path)), TYPED_GRAPH)["configGraph"]

    assert graph["error"] is None
    left, sink = graph["nodes"]
    assert left == {
        "id": "left",
        "type": "VideoView",
        "planNodes": ["left/receive", "left/smooth"],
        "settings": [{"key": "universe", "values": "7"}, {"key": "smoothing", "values": "250ms"}],
        "inputs": [],
        "outputs": [{"name": "out", "default": True}, {"name": "raw", "default": False}],
        "error": None,
    }
    assert sink["planNodes"] == ["sink"]
    assert graph["edges"] == [  # from `left` as written
        {"target": "sink", "source": "left", "sourceNode": "left", "sourcePort": "out"},
        {"target": "sink", "source": "left.raw", "sourceNode": "left", "sourcePort": "raw"},
    ]


def test_an_inner_nodes_error_rolls_up_to_its_node(tmp_path: Path) -> None:
    path = tmp_path / "rasl.conf"
    path.write_text(TYPED)
    session = ConfigSession(path)
    path.write_text(TYPED.replace("universe 7;", "universe lots;"))

    graph = _gql(Client(session), TYPED_GRAPH)["configGraph"]

    left = graph["nodes"][0]
    assert left["error"].startswith("left/receive: Invalid config for node 'left/receive'")
    assert graph["error"] is not None
