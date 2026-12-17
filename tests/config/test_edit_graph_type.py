"""Edits of a graph type's graph (rasl-e1a.6): a batch sent with ``graph_type``.

The type is written in an included file and its nodes in two files, so ripples into
other files show in the preview. The running graph has a node ``wave`` and so does the
type's graph: a batch on the type must never touch the running one.
"""

from __future__ import annotations

from pathlib import Path

import pytest

from rasl.config import ConfigSession
from rasl.config.build import load_config
from rasl.config.edit import (
    AddNode,
    AddPort,
    ConfigEditor,
    Connect,
    Detach,
    Disconnect,
    EditRefused,
    EditResult,
    RemoveGraphType,
    RemoveNode,
    RemoveParam,
    RemovePort,
    RemoveSetting,
    RenameGraphType,
    RenameNode,
    RenamePort,
    SetNodeValues,
    SetParam,
    SetSetting,
)
from rasl.config.view import describe_config

TYPES = """\
graph Glow {
    param rate wave.fps;
    param period smooth.smooth_period;
    input level;
    node Waveform wave { output_channels 3; fps 10; }
    node Smooth smooth { smooth_period 1s; connect wave input; connect level reset; }
    node Smooth halo { smooth_period 3s; connect smooth input; }
    node Color tint srgb { connect wave; }
    output out smooth;
    output raw wave;
}
"""

ROOT = """\
@include "types.conf";
graph {
    node Waveform wave { output_channels 1; }
    node Glow left { rate 30; period 2s; connect wave; }
    node ConsoleSink sink { connect left dmx[0~3]; connect left.raw dmx[3~6]; }
    @include "room.conf";
}
"""

ROOM = """\
node Glow right { rate 20; connect wave level; }
node ConsoleSink sink2 { connect right.raw; }
"""


@pytest.fixture
def root(tmp_path: Path) -> Path:
    (tmp_path / "types.conf").write_text(TYPES)
    (tmp_path / "room.conf").write_text(ROOM)
    path = tmp_path / "rasl.conf"
    path.write_text(ROOT)
    return path


def _apply(path: Path, *edits, graph_type: str | None = "Glow") -> EditResult:
    editor = ConfigEditor(path)
    return editor.apply(list(edits), base_version=editor.version(), graph_type=graph_type)


def _preview(path: Path, *edits, graph_type: str | None = "Glow") -> EditResult:
    editor = ConfigEditor(path)
    return editor.preview(list(edits), base_version=editor.version(), graph_type=graph_type)


def _types(root: Path) -> str:
    return (root.parent / "types.conf").read_text()


def _room(root: Path) -> str:
    return (root.parent / "room.conf").read_text()


class TestNodeEditsInsideAType:
    """Acceptance 1: every existing edit kind works in a type's graph, by local id."""

    def test_add_and_connect_place_the_node_in_the_types_graph(self, root: Path) -> None:
        result = _apply(
            root,
            AddNode("Smooth", "calm", settings=(("smooth_period", "4s"),)),
            Connect("halo", "calm", "input"),
        )
        assert result.ok, result.error
        assert (
            "    node Smooth halo { smooth_period 3s; connect smooth input; }\n    node Smooth calm {\n"
            in _types(root)
        )
        assert root.read_text() == ROOT and _room(root) == ROOM
        assert {"left/calm", "right/calm"} <= set(load_config(root).nodes)
        assert result.nodes_of_type == ("left", "right")

    def test_a_node_with_no_neighbour_goes_at_the_end_of_the_types_block(self, root: Path) -> None:
        result = _apply(root, AddNode("Waveform", "spare"))
        assert result.ok, result.error
        assert _types(root).endswith("    output raw wave;\n    node Waveform spare;\n}\n")

    def test_remove_takes_the_nodes_readers_in_the_types_graph(self, root: Path) -> None:
        result = _apply(root, RemoveNode("halo"))
        assert result.ok, result.error
        assert "halo" not in _types(root)

    def test_a_node_a_setting_or_port_names_is_not_removed(self, root: Path) -> None:
        with pytest.raises(
            EditRefused,
            match="setting 'period', output 'out' of graph Glow: remove the setting or port first",
        ):
            _apply(root, RemoveNode("smooth"))

    def test_rename_rewrites_the_connect_param_and_output_lines(self, root: Path) -> None:
        result = _apply(root, RenameNode("smooth", "soft"))
        assert result.ok, result.error
        text = _types(root)
        assert "param period soft.smooth_period;" in text
        assert "node Smooth soft {" in text and "connect soft input;" in text
        assert "output out soft;" in text
        assert "left/soft" in load_config(root).nodes

    def test_a_node_only_a_params_second_target_names_is_not_removed(self, root: Path) -> None:
        # Mutation probe: looking at targets[0] only would remove halo
        (root.parent / "types.conf").write_text(
            TYPES.replace(
                "param period smooth.smooth_period;", "param period smooth.smooth_period halo.smooth_period;"
            )
        )
        with pytest.raises(EditRefused, match="Node 'halo' is named by the setting 'period' of graph Glow"):
            _apply(root, RemoveNode("halo"))

    def test_rename_rewrites_a_params_second_target_and_leaves_the_first(self, root: Path) -> None:
        (root.parent / "types.conf").write_text(
            TYPES.replace(
                "param period smooth.smooth_period;", "param period smooth.smooth_period halo.smooth_period;"
            )
        )
        result = _apply(root, RenameNode("halo", "glow"))
        assert result.ok, result.error
        assert "param period smooth.smooth_period glow.smooth_period;" in _types(root)
        assert "left/glow" in load_config(root).nodes

    def test_setting_a_fan_out_param_writes_the_one_target_given(self, root: Path) -> None:
        (root.parent / "types.conf").write_text(
            TYPES.replace(
                "param period smooth.smooth_period;", "param period smooth.smooth_period halo.smooth_period;"
            )
        )
        result = _apply(root, SetParam("period", "halo", "smooth_period"))
        assert result.ok, result.error
        assert "param period halo.smooth_period;" in _types(root)

    def test_a_batch_on_a_type_never_touches_the_running_graphs_node_of_that_id(self, root: Path) -> None:
        # Mutation probe (c): the running graph also has a node 'wave', read by 'left' and 'right'
        result = _apply(root, RenameNode("wave", "osc"))
        assert result.ok, result.error
        assert root.read_text() == ROOT and _room(root) == ROOM
        text = _types(root)
        assert "node Waveform osc {" in text and "param rate osc.fps;" in text and "output raw osc;" in text
        assert "connect osc input;" in text and "node Color tint srgb { connect osc; }" in text

    def test_connect_disconnect_settings_and_values(self, root: Path) -> None:
        result = _apply(
            root,
            Disconnect("smooth", "halo", "input"),
            Connect("wave", "halo", "input"),
            SetSetting("halo", "smooth_period", "5s"),
            RemoveSetting("wave", "fps"),
            SetNodeValues("tint", "hsl"),
        )
        assert result.ok, result.error
        text = " ".join(_types(root).split())  # a line added to a one-line block starts a new line
        assert "node Smooth halo { smooth_period 5s; connect wave input; }" in text
        assert "node Waveform wave { output_channels 3; }" in text
        assert "node Color tint hsl { connect wave; }" in text
        assert root.read_text() == ROOT

    def test_an_unknown_node_is_named_in_the_types_graph(self, root: Path) -> None:
        with pytest.raises(EditRefused, match="No node 'sink' in graph Glow"):
            _apply(root, RemoveNode("sink"))


class TestPorts:
    def test_renaming_an_output_rewrites_its_readers_in_every_file(self, root: Path) -> None:
        """Acceptance 2; mutation probe (a): a reader in an included file left behind."""
        result = _preview(root, RenamePort("raw", "direct"))
        assert result.ok, result.error
        assert [Path(change.path).name for change in result.changes] == [
            "rasl.conf",
            "types.conf",
            "room.conf",
        ]
        assert (
            "+    node ConsoleSink sink { connect left dmx[0~3]; connect left.direct dmx[3~6]; }"
            in result.diff
        )
        assert "+node ConsoleSink sink2 { connect right.direct; }" in result.diff
        assert "+    output direct wave;" in result.diff
        assert result.nodes_of_type == ("left", "right")
        assert root.read_text() == ROOT  # a preview writes nothing

    def test_renaming_an_input_rewrites_the_lines_into_it_and_the_inner_readers(self, root: Path) -> None:
        result = _apply(root, RenamePort("level", "gate"))
        assert result.ok, result.error
        assert "    input gate;\n" in _types(root) and "connect gate reset;" in _types(root)
        assert "node Glow right { rate 20; connect wave gate; }" in _room(root)
        assert root.read_text() == ROOT  # `connect wave;` names no port

    def test_removing_the_default_output_removes_its_plain_readers(self, root: Path) -> None:
        result = _apply(root, RemovePort("out"))
        assert result.ok, result.error
        assert "output out" not in _types(root)
        assert "node ConsoleSink sink { connect left.raw dmx[3~6]; }" in root.read_text()
        assert _room(root) == ROOM

    def test_removing_an_input_removes_the_lines_into_it_inside_and_out(self, root: Path) -> None:
        result = _apply(root, RemovePort("level"))
        assert result.ok, result.error
        assert "level" not in _types(root)
        assert "node Glow left { rate 30; period 2s; }" in root.read_text()  # the default input's plain line
        assert "node Glow right { rate 20; }" in _room(root)

    def test_new_ports_are_written_by_their_kind(self, root: Path) -> None:
        result = _apply(root, AddPort("input", "boost"), AddPort("output", "soft", "halo"))
        assert result.ok, result.error
        text = _types(root)
        assert "    input level;\n    input boost;\n" in text
        assert "    output raw wave;\n    output soft halo;\n}" in text

    @pytest.mark.parametrize(
        ("edit", "message"),
        [
            (AddPort("output", "raw", "wave"), "graph Glow already has an output 'raw'"),
            (AddPort("input", "halo"), "graph Glow has a node 'halo'"),
            (AddPort("input", "a/b"), "'a/b' is not a port name"),
            (AddPort("output", "x", "nope"), "No node 'nope' in graph Glow"),
            (RenamePort("raw", "out"), "graph Glow already has an output 'out'"),
            (RemovePort("nope"), "graph Glow has no port 'nope'"),
        ],
    )
    def test_a_bad_or_taken_port_name_is_refused(self, root: Path, edit, message: str) -> None:
        with pytest.raises(EditRefused, match=message):
            _apply(root, edit)


class TestParams:
    def test_removing_a_setting_removes_it_from_every_node_of_the_type(self, root: Path) -> None:
        """Acceptance 3: the nodes are written in two files."""
        result = _apply(root, RemoveParam("rate"))
        assert result.ok, result.error
        assert "param rate" not in _types(root)
        assert "node Glow left { period 2s; connect wave; }" in root.read_text()
        assert "node Glow right { connect wave level; }" in _room(root)
        assert result.nodes_of_type == ("left", "right")

    def test_a_new_setting_goes_after_the_others_and_an_existing_one_is_retargeted(self, root: Path) -> None:
        result = _apply(
            root, SetParam("glow", "halo", "smooth_period"), SetParam("period", "halo", "smooth_period")
        )
        assert result.ok, result.error
        assert _types(root).startswith(
            "graph Glow {\n    param rate wave.fps;\n    param period halo.smooth_period;\n"
            "    param glow halo.smooth_period;\n    input level;\n"
        )

    def test_an_unknown_setting_is_refused(self, root: Path) -> None:
        with pytest.raises(EditRefused, match="graph Glow has no setting 'nope'"):
            _apply(root, RemoveParam("nope"))


class TestRenameAndRemoveTheType:
    def test_renaming_rewrites_every_node_line_and_restarts_nothing(self, root: Path) -> None:
        """Acceptance 4."""
        session = ConfigSession(root)
        before = dict(session.plan.nodes)
        result = _apply(root, RenameGraphType("Pulse"), SetSetting("halo", "smooth_period", "3s"))
        assert result.ok, result.error
        assert _types(root).startswith("graph Pulse {\n")
        assert "node Pulse left {" in root.read_text() and "node Pulse right {" in _room(root)

        update = session.reload()

        assert update is None or (
            (update.added, update.removed, update.restarted, update.rerouted, dict(update.updated))
            == ((), (), (), (), {})
            and update.plan.nodes == before
        )

    def test_a_node_written_with_a_type_line_is_renamed_too(self, tmp_path: Path) -> None:
        path = tmp_path / "rasl.conf"
        path.write_text("graph G { node Waveform w; output out w; }\ngraph {\n    node solo { type G; }\n}\n")
        result = _apply(path, RenameGraphType("H"), graph_type="G")
        assert result.ok, result.error
        assert (
            path.read_text()
            == "graph H { node Waveform w; output out w; }\ngraph {\n    node solo { type H; }\n}\n"
        )

    @pytest.mark.parametrize(
        ("name", "message"),
        [
            ("Waveform", "'Waveform' is the name of a built-in node type"),
            ("SineSourceNode", "'SineSourceNode' is the name of a built-in node type"),  # an alias counts
            ("2x", "'2x' is not a type name"),
            ("Shine\n", "'Shine\n' is not a type name"),  # $ would match before the newline
            ("Glow", "A graph type 'Glow' already exists"),
        ],
    )
    def test_a_built_in_or_malformed_name_is_refused(self, root: Path, name: str, message: str) -> None:
        with pytest.raises(EditRefused, match=message):
            _apply(root, RenameGraphType(name))

    def test_removing_is_refused_while_a_node_is_of_the_type_then_done(self, root: Path) -> None:
        """Acceptance 5; mutation probe (b): removing it anyway leaves a config that does not build."""
        with pytest.raises(EditRefused, match="graph Glow is the type of 'left', 'right'"):
            _apply(root, RemoveGraphType())
        assert _types(root) == TYPES

        for node in ("left", "right"):
            assert _apply(root, RemoveNode(node), graph_type=None).ok
        result = _apply(root, RemoveGraphType())
        assert result.ok, result.error
        assert _types(root) == ""
        assert result.nodes_of_type == ()
        load_config(root)

    def test_removing_is_refused_while_another_types_graph_holds_a_node_of_it(self, tmp_path: Path) -> None:
        path = tmp_path / "rasl.conf"
        path.write_text(
            "graph G { node Waveform w; output out w; }\n"
            "graph Room { node G inner; output out inner; }\n"
            "graph {\n    node Waveform w;\n}\n"
        )
        with pytest.raises(EditRefused, match="graph G is the type of 'inner' in graph Room"):
            _apply(path, RemoveGraphType(), graph_type="G")

    def test_removing_is_the_only_edit_of_its_batch(self, root: Path) -> None:
        with pytest.raises(EditRefused, match="RemoveGraphType is the only edit of its batch") as caught:
            _apply(root, RemoveNode("halo"), RemoveGraphType())
        assert caught.value.index == 1


class TestScopeAndLocks:
    def test_an_unknown_type_is_refused(self, root: Path) -> None:
        with pytest.raises(EditRefused, match="No graph type 'Nope' in the config"):
            _apply(root, RemoveNode("halo"), graph_type="Nope")

    def test_a_line_of_the_types_graph_written_in_a_snippet_is_locked(self, tmp_path: Path) -> None:
        """Acceptance 6."""
        path = tmp_path / "rasl.conf"
        path.write_text(
            "@snippet calm $name { node Smooth $name { smooth_period 1s; connect wave input; } }\n"
            "graph G {\n    node Waveform wave { output_channels 3; }\n    @use calm soft;\n    output out soft;\n}\n"
            "graph {\n    node G g;\n}\n"
        )
        with pytest.raises(EditRefused, match="written in @snippet calm; it is locked"):
            _apply(path, SetSetting("soft", "smooth_period", "2s"), graph_type="G")

    def test_detach_in_a_types_graph_writes_the_nodes_of_the_use_in_its_place(self, tmp_path: Path) -> None:
        """The nodes the ``@use`` made are the type's, not the running graph's."""
        path = tmp_path / "rasl.conf"
        path.write_text(
            "@snippet pair $id $sink { node Waveform $id; node ConsoleSink $sink { connect $id; } }\n"
            "graph Glow {\n    @use pair inner inner_sink;\n    node Waveform w2;\n    output out w2;\n}\n"
            "graph {\n    node Glow left;\n    node ConsoleSink sink { connect left; }\n}\n"
        )
        result = _apply(path, Detach("inner"))
        assert result.ok, result.error
        text = path.read_text()
        assert "@use pair inner" not in text
        assert "    node Waveform inner;\n" in text
        assert "    node ConsoleSink inner_sink {\n        connect inner;\n    }\n" in text
        assert {"left/inner", "left/inner_sink", "left/w2"} <= set(load_config(path).nodes)

    def test_a_ripple_onto_a_locked_line_is_refused(self, root: Path) -> None:
        (root.parent / "room.conf").write_text(
            "@snippet reader $name { node ConsoleSink $name { connect right.raw; } }\n"
            "node Glow right { rate 20; connect wave level; }\n@use reader sink2;\n"
        )
        with pytest.raises(EditRefused, match="written in @snippet reader; it is locked"):
            _preview(root, RenamePort("raw", "direct"))

    def test_the_view_lists_the_type_with_its_ports_settings_and_nodes(self, root: Path) -> None:
        """Acceptance 7 (the GraphQL mapping is in tests/app/server/test_editor_api.py)."""
        view = describe_config(root)
        assert view.error is None
        (glow,) = view.graph_types
        assert (glow.name, glow.place.line, glow.locked, glow.used_by, glow.error) == (
            "Glow",
            1,
            None,
            ("left", "right"),
            None,
        )
        assert [(p.name, [(t.node, t.key) for t in p.targets]) for p in glow.params] == [
            ("rate", [("wave", "fps")]),
            ("period", [("smooth", "smooth_period")]),
        ]
        assert [(p.name, p.types, p.default) for p in glow.inputs] == [("level", ("matrix",), True)]
        assert [(p.name, p.default) for p in glow.outputs] == [("out", True), ("raw", False)]
        assert [(n.id, n.plan_nodes) for n in glow.nodes] == [
            ("wave", ()),
            ("smooth", ()),
            ("halo", ()),
            ("tint", ()),
        ]
        assert ("level", "smooth", "reset") in [(e.source_node, e.target, e.target_port) for e in glow.edges]


def test_the_view_of_a_type_follows_the_rules_its_nodes_run_by(tmp_path: Path) -> None:
    """A type's view comes from its graph expanded on its own: an output read through a
    node of another type has that node's port, and a setting that type lacks is the
    type's error even while no node of it runs."""
    path = tmp_path / "rasl.conf"
    path.write_text(
        "graph Blend {\n    input a;\n    param amount mix.mix;\n"
        "    node Math mix { operation lerp; connect a a; }\n    output out mix;\n}\n"
        "graph Room {\n    node Waveform w { output_channels 3; }\n"
        "    node Blend left { amount 0.5; nope 1; connect w; }\n    output out left;\n}\n"
        "graph {\n    node Waveform w;\n}\n"
    )
    view = describe_config(path)
    blend, room = view.graph_types
    assert room.error == "Invalid config for node 'left': Blend has no setting 'nope' (its settings: amount)"
    assert [(p.name, p.types) for p in room.outputs] == [("out", blend.outputs[0].types)]
    assert room.outputs[0].types
    (left,) = [node for node in room.nodes if node.id == "left"]
    assert [p.name for p in left.outputs] == ["out"] and left.plan_nodes == ()
