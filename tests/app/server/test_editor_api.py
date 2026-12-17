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
        self.state = AppState(
            runtime=Runtime(session.plan), plan=session.plan, session=session if watched else None
        )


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
    assert graph["nodes"][0]["outputs"] == [
        {"name": "out", "types": ["bool"], "default": True, "components": None}
    ]
    assert graph["edges"] == [
        {
            "target": "sink",
            "source": "minute",
            "sourceNode": "minute",
            "sourcePort": "out",
            "targetPort": "dmx",
            "place": {"line": 5},
        }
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


def test_a_new_node_goes_in_the_frame_it_is_added_in(tmp_path: Path) -> None:
    """rasl-e1a.14: ``addNode.frame`` takes a ``Frame.id`` the graph lists."""
    room = tmp_path / "room.conf"
    room.write_text("graph {\n    node cron tick * * * * *;\n}\n")
    root = tmp_path / "rasl.conf"
    root.write_text('@include "room.conf";\n' + CONFIG)
    client = Client(ConfigSession(root))
    graph = _gql(client, "{ configGraph { version frames { id } } }")["configGraph"]
    [frame] = [f["id"] for f in graph["frames"]]
    outcome = _gql(
        client,
        APPLY,
        v=graph["version"],
        edits=[{"addNode": {"type": "cron", "id": "hour", "values": "0 * * * *", "frame": frame}}],
    )["applyEdits"]
    assert outcome["ok"] and outcome["saved"] == [str(room)]
    assert room.read_text().endswith("    node cron hour 0 * * * *;\n}\n")


def test_a_batch_that_does_not_build_names_the_connection(client: Client, config: Path) -> None:
    version = _gql(client, GRAPH)["configGraph"]["version"]
    outcome = _gql(client, APPLY, v=version, edits=[{"connect": {"source": "minute", "target": "sink"}}])[
        "applyEdits"
    ]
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
    graph = _gql(
        client,
        "{ configGraph { version nodes { settings { key index values written definition { kind name uses } } } } }",
    )
    assert graph["configGraph"]["nodes"][0]["settings"] == [
        {
            "key": "fps",
            "index": 0,
            "values": "2",
            "written": "$rate",
            "definition": {"kind": "variable", "name": "rate", "uses": 1},
        }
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
    types = {
        t["name"]: t
        for t in _gql(client, "{ payloadTypes { name components takes coercesFrom } }")["payloadTypes"]
    }
    assert "matrix" in types["bool"]["coercesFrom"] and "matrix" not in types["bool"]["takes"]
    assert types["color:hsbk"]["components"] == 4
    assert "color:hsl" not in types["color:hsbk"]["takes"] + types["color:hsbk"]["coercesFrom"]
    # What the editor's hints (model.ts accepts()) judge by: a colour port takes its model as is and a plain matrix
    # only retyped; levels are a matrix, never a colour
    assert "color:oklab" in types["color:oklab"]["takes"] and "matrix" in types["color:oklab"]["coercesFrom"]
    assert "levels" in types["matrix"]["takes"]
    assert all(
        "levels" not in t["takes"] + t["coercesFrom"] for name, t in types.items() if name.startswith("color")
    )
    assert "color:hsbk" in types["color"]["takes"]


def test_ports_carry_what_the_connection_hints_judge_by(client: Client) -> None:
    """The fields model.ts accepts() reads: a union's members, what a port refuses, and a port's own width."""

    def ports(node_type: str, settings: str = "") -> dict:
        found = _gql(
            client,
            f'{{ previewNode(type: "{node_type}", settings: [{settings}]) '
            "{ inputs { name types refuses components requiredComponents } outputs { name types } error } }",
        )["previewNode"]
        assert found["error"] is None, found["error"]
        return found

    lift = ports("Lift")["inputs"][0]
    assert sorted(lift["types"]) == [
        "color:linear",
        "color:oklab",
        "color:oklch",
        "color:rec709_rgb_prime",
        "color:srgb",
    ]
    color = ports("Color", '{key: "model", values: "oklab"}')["inputs"][0]
    assert color["types"] == ["matrix"] and color["refuses"] == ["levels"]
    assert ports("ColorCorrection")["outputs"][0]["types"] == ["levels"]
    lifx = ports("LifxSink", '{key: "target", values: "10.0.0.1"}')["inputs"][0]
    assert lifx["types"] == ["color"] and lifx["components"] == 3 and lifx["requiredComponents"] is None
    parts = ports("Shares")["inputs"][0]
    assert parts["name"] == "parts" and parts["requiredComponents"] == 1 and parts["refuses"] == []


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


GRAPH_TYPES = """
{ configGraph { version graphTypes {
    name place { line } locked usedBy error
    params { name targets { node key } place { line } locked required }
    inputs { name default } outputs { name default types }
    nodes { id type planNodes }
    edges { target source sourceNode }
} } }
"""


def test_a_param_feeding_a_required_inner_setting_is_required(tmp_path: Path) -> None:
    """rasl-e1a.13: SacnUniverse requires universe; with the inner line's own value gone,
    the param feeding it is required, and the type reports no error for it."""
    path = tmp_path / "rasl.conf"
    path.write_text(
        TYPED.replace(
            "node SacnUniverse receive { universe 1; channels 3; }",
            "node SacnUniverse receive { channels 3; }",
        )
    )
    (video,) = _gql(Client(ConfigSession(path)), GRAPH_TYPES)["configGraph"]["graphTypes"]
    assert [(p["name"], p["required"]) for p in video["params"]] == [("universe", True), ("smoothing", False)]
    assert video["error"] is None


def test_a_fan_out_params_targets_are_listed_in_order(tmp_path: Path) -> None:
    """J10: one param line, two targets, both in written order."""
    # Mutation probe: mapping only the first target in editor_api._graph_type drops b
    path = tmp_path / "rasl.conf"
    path.write_text(
        "graph Pick {\n"
        "    param ms a.min_saturation b.min_saturation;\n"
        "    node HueHistogram a;\n"
        "    node Accent b;\n"
        "    output table a;\n"
        "}\n"
        "graph { node Pick p { ms 0.2; } }\n"
    )
    (pick,) = _gql(Client(ConfigSession(path)), GRAPH_TYPES)["configGraph"]["graphTypes"]
    assert [(p["name"], p["targets"]) for p in pick["params"]] == [
        ("ms", [{"node": "a", "key": "min_saturation"}, {"node": "b", "key": "min_saturation"}])
    ]


TYPE_EDITS = """
mutation($v: String!, $edits: [EditInput!]!, $t: String) {
  previewEdits(baseVersion: $v, edits: $edits, graphType: $t) {
    ok nodesOfType refused { index message } changes { path diff }
  }
}
"""


def test_graph_types_are_listed_and_edited_through_their_graph(tmp_path: Path) -> None:
    """rasl-e1a.6, acceptance 7: graphTypes; a batch sent with graphType edits that graph."""
    path = tmp_path / "rasl.conf"
    path.write_text(TYPED.replace("graph {\n", 'graph {\n    @include "room.conf";\n'))
    (tmp_path / "room.conf").write_text(
        "node VideoView right { universe 8; }\nnode ConsoleSink sink2 { connect right.raw; }\n"
    )
    client = Client(ConfigSession(path))

    graph = _gql(client, GRAPH_TYPES)["configGraph"]
    (video,) = graph["graphTypes"]
    assert {k: video[k] for k in ("name", "place", "locked", "usedBy", "error")} == {
        "name": "VideoView",
        "place": {"line": 1},
        "locked": None,
        "usedBy": ["right", "left"],
        "error": None,
    }
    assert video["params"] == [
        {
            "name": "universe",
            "targets": [{"node": "receive", "key": "universe"}],
            "place": {"line": 2},
            "locked": None,
            "required": False,
        },
        {
            "name": "smoothing",
            "targets": [{"node": "smooth", "key": "smooth_period"}],
            "place": {"line": 3},
            "locked": None,
            "required": False,
        },
    ]
    assert video["inputs"] == []
    assert video["outputs"] == [
        {"name": "out", "default": True, "types": ["matrix"]},
        {"name": "raw", "default": False, "types": ["matrix"]},
    ]
    assert video["nodes"] == [
        {"id": "receive", "type": "SacnUniverse", "planNodes": []},
        {"id": "smooth", "type": "Smooth", "planNodes": []},
    ]
    assert video["edges"] == [{"target": "smooth", "source": "receive", "sourceNode": "receive"}]

    outcome = _gql(
        client,
        TYPE_EDITS,
        v=graph["version"],
        t="VideoView",
        edits=[{"renamePort": {"name": "raw", "newName": "direct"}}],
    )["previewEdits"]
    assert outcome["ok"] and outcome["refused"] is None
    assert outcome["nodesOfType"] == ["right", "left"]
    assert [Path(c["path"]).name for c in outcome["changes"]] == ["rasl.conf", "room.conf"]
    assert "+    output direct receive;" in outcome["changes"][0]["diff"]
    assert "+node ConsoleSink sink2 { connect right.direct; }" in outcome["changes"][1]["diff"]


def test_a_type_edit_needs_graph_type_and_removing_a_used_type_is_refused(tmp_path: Path) -> None:
    path = tmp_path / "rasl.conf"
    path.write_text(TYPED)
    client = Client(ConfigSession(path))
    version = _gql(client, "{ configGraph { version } }")["configGraph"]["version"]

    unscoped = _gql(client, TYPE_EDITS, v=version, t=None, edits=[{"removeParam": {"name": "smoothing"}}])
    assert unscoped["previewEdits"]["refused"] == {
        "index": 0,
        "message": "RemoveParam works on a graph type: send it with graphType",
    }
    used = _gql(client, TYPE_EDITS, v=version, t="VideoView", edits=[{"removeGraphType": True}])
    assert "graph VideoView is the type of 'left'" in used["previewEdits"]["refused"]["message"]
    added = _gql(
        client,
        TYPE_EDITS,
        v=version,
        t="VideoView",
        edits=[
            {"addPort": {"kind": "OUTPUT", "name": "calm", "source": "smooth"}},
            {"setParam": {"name": "channels", "node": "receive", "key": "channels"}},
            {"renameGraphType": {"newName": "CameraView"}},
        ],
    )["previewEdits"]
    assert added["ok"] and added["nodesOfType"] == ["left"]
    assert "+    output calm smooth;" in added["changes"][0]["diff"]
    assert "+    param channels receive.channels;" in added["changes"][0]["diff"]
    assert "+    node CameraView left { universe 7; smoothing 250ms; }" in added["changes"][0]["diff"]


FRAMES = "{ configGraph { nodes { id frame } frames { id label path parent } } }"


def test_frames_are_the_included_files_that_hold_nodes(tmp_path: Path) -> None:
    """rasl-e1a.3: configGraph.frames, and each node's frame; a file of snippets only is none."""
    path = tmp_path / "rasl.conf"
    path.write_text('@include "lib.conf";\n' + CONFIG + '@include "floor/hall.conf";\n')
    (tmp_path / "lib.conf").write_text(
        "@snippet tap $name { node ConsoleSink $name { fps 1; connect minute; } }\n"
    )
    (tmp_path / "floor").mkdir()
    (tmp_path / "floor/hall.conf").write_text('@include "lamp.conf";\ngraph { @use tap hall; }\n')
    (tmp_path / "floor/lamp.conf").write_text("graph { node ConsoleSink lamp { fps 1; connect minute; } }\n")
    hall = str((tmp_path / "floor/hall.conf").resolve())
    lamp = str((tmp_path / "floor/lamp.conf").resolve())

    graph = _gql(Client(ConfigSession(path)), FRAMES)["configGraph"]

    assert graph["frames"] == [
        {"id": hall, "label": "hall.conf", "path": hall, "parent": None},
        {"id": f"{hall}|{lamp}", "label": "lamp.conf", "path": lamp, "parent": hall},
    ]
    assert graph["nodes"] == [
        {"id": "minute", "frame": None},
        {"id": "sink", "frame": None},
        {"id": "lamp", "frame": f"{hall}|{lamp}"},
        {"id": "hall", "frame": hall},
    ]


NESTED = """\
graph Fade {
    param period smooth.smooth_period;
    input level;
    node Smooth smooth { smooth_period 1s; connect level input; }
    output out smooth;
}
graph Pair {
    input level;
    node Fade first { connect level; }
    output out first;
}
graph {
    node Waveform wave { output_channels 3; fps 2; }
    node Fade near { period 250ms; connect wave; }
    node Fade far { connect wave; }
    node Pair pair { connect wave; }
    node ConsoleSink sink { connect near; }
}
"""

INNER = """
{ configGraph { nodes { id within inner {
    nodes { id type within locked planNodes settings { key values locked } inputs { name } outputs { name } }
    edges { target sourceNode sourcePort targetPort locked }
    ports { within kind name node port }
} } } }
"""


def test_each_node_of_a_graph_type_has_its_own_inner_graph(tmp_path: Path) -> None:
    """rasl-e1a.7: what the editor expands in place, per node, every depth in flat lists."""
    path = tmp_path / "rasl.conf"
    path.write_text(NESTED)
    nodes = {n["id"]: n for n in _gql(Client(ConfigSession(path)), INNER)["configGraph"]["nodes"]}

    assert nodes["wave"]["inner"] is None and nodes["sink"]["inner"] is None
    assert nodes["near"]["within"] is None
    near = nodes["near"]["inner"]
    lock = "is inside near (graph type Fade): edit the type's graph"
    assert near["nodes"] == [
        {
            "id": "near/level",
            "type": "input",
            "within": "near",
            "locked": lock,
            "planNodes": ["near/level"],
            "settings": [],
            "inputs": [{"name": "in"}],
            "outputs": [{"name": "out"}],
        },
        {
            "id": "near/smooth",
            "type": "Smooth",
            "within": "near",
            "locked": lock,
            "planNodes": ["near/smooth"],
            # this node's own setting, applied through the type's param line
            "settings": [{"key": "smooth_period", "values": "250ms", "locked": lock}],
            "inputs": [{"name": "input"}, {"name": "reset"}, {"name": "rate"}],
            "outputs": [{"name": "output"}],
        },
    ]
    assert near["edges"] == [
        {
            "target": "near/smooth",
            "sourceNode": "near/level",
            "sourcePort": "out",
            "targetPort": "input",
            "locked": lock,
        }
    ]
    assert near["ports"] == [
        {"within": "near", "kind": "INPUT", "name": "level", "node": "near/level", "port": "in"},
        {"within": "near", "kind": "OUTPUT", "name": "out", "node": "near/smooth", "port": "output"},
    ]
    # Another node of the same type: its own ids and its own values
    far = nodes["far"]["inner"]
    assert [n["id"] for n in far["nodes"]] == ["far/level", "far/smooth"]
    assert far["nodes"][1]["settings"] == [
        {
            "key": "smooth_period",
            "values": "1s",
            "locked": "is inside far (graph type Fade): edit the type's graph",
        }
    ]

    pair = nodes["pair"]["inner"]
    assert [(n["id"], n["within"]) for n in pair["nodes"]] == [
        ("pair/level", "pair"),
        ("pair/first", "pair"),
        ("pair/first/level", "pair/first"),
        ("pair/first/smooth", "pair/first"),
    ]
    assert pair["nodes"][1]["planNodes"] == ["pair/first/level", "pair/first/smooth"]
    assert [(e["sourceNode"], e["target"], e["targetPort"]) for e in pair["edges"]] == [
        ("pair/first/level", "pair/first/smooth", "input"),
        ("pair/level", "pair/first", "level"),
    ]
    # An output reads an inner node of a graph type: its port leads one level further in
    assert {"within": "pair", "kind": "OUTPUT", "name": "out", "node": "pair/first", "port": "out"} in pair[
        "ports"
    ]
