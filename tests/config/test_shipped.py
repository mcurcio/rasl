"""Graph files shipped with rasl: ``@include "rasl:<name>";`` reads them, and nothing writes them.

Every test points ``rasl.config.document.SHIPPED_DIR`` at a temporary folder of its own
shipped files, so the tests hold apart from the files the package ships.
"""

from __future__ import annotations

from pathlib import Path

import pytest
from knobly import LoadContext, memory_source

from rasl.config.build import build_plan, load_config, parse_config
from rasl.config.document import (
    ConfigError,
    config_text,
    is_shipped,
    load_document,
    load_written,
    parse_document,
    render_written,
    save_written,
    shipped_source,
)
from rasl.config.edit import (
    AddNode,
    ConfigEditor,
    EditRefused,
    EditResult,
    RenameNode,
    SetParam,
    SetSetting,
)
from rasl.config.locks import statement_lock
from rasl.config.view import describe_config

GLOW = """\
graph Glow {
    param rate wave.fps;
    input level;
    node Waveform wave { output_channels 3; fps 10; }
    node Smooth smooth { smooth_period 1s; connect wave input; connect level reset; }
    output out smooth;
}
"""
"""A shipped graph type."""

LAMP = """\
graph {
    node Waveform lamp { output_channels 1; }
    node ConsoleSink lampsink { connect lamp; }
}
"""
"""A shipped file with nodes of its own (a frame in the editor)."""

ROOT = """\
@include "rasl:glow";
graph {
    node Waveform wave { output_channels 1; }
    node Glow left { rate 30; connect wave; }
    node ConsoleSink sink { connect left; }
}
"""

LOCKED = "a graph file shipped with rasl"


@pytest.fixture
def shipped(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    folder = tmp_path / "shipped"
    folder.mkdir()
    (folder / "glow.conf").write_text(GLOW)
    (folder / "lamp.conf").write_text(LAMP)
    monkeypatch.setattr("rasl.config.document.SHIPPED_DIR", folder)
    return folder


@pytest.fixture
def root(tmp_path: Path, shipped: Path) -> Path:
    folder = tmp_path / "user"
    folder.mkdir()
    path = folder / "rasl.conf"
    path.write_text(ROOT)
    return path


def _resolve(spec: str, root: Path, files: dict[str, str] | None = None) -> tuple[str, ...]:
    source = shipped_source(memory_source(files or {}), root)
    return source.resolve(spec, LoadContext("/user/rasl.conf"))


class TestResolution:
    """Acceptance 1: ``rasl:<name>`` names ``<name>.conf`` in the shipped folder, one spelling only."""

    def test_a_shipped_name_resolves_to_its_file(self, shipped: Path) -> None:
        assert _resolve("rasl:glow", shipped) == (str(shipped / "glow.conf"),)

    def test_a_missing_shipped_file_resolves_to_nothing(self, shipped: Path) -> None:
        assert _resolve("rasl:nothing", shipped) == ()

    @pytest.mark.parametrize(
        "spec", ["rasl:glow.conf", "rasl:../glow", "rasl:a/b", "rasl:*", "rasl:", "rasl:gl?w", "rasl:Glow"]
    )
    def test_any_other_spelling_is_refused(self, shipped: Path, spec: str) -> None:
        (shipped / "a").mkdir()
        (shipped / "a" / "b.conf").write_text(GLOW)
        (shipped / "Glow.conf").write_text(GLOW)
        with pytest.raises(ValueError, match="lower-case letters, digits, _ and -"):
            _resolve(spec, shipped / "a" if spec == "rasl:../glow" else shipped)

    def test_never_joins_the_including_files_folder(self, shipped: Path) -> None:
        # A file named like the shipped one next to the including file is not it
        assert _resolve("rasl:local", shipped, {"/user/local.conf": GLOW, "/user/rasl:local": GLOW}) == ()

    def test_every_other_spec_goes_to_inner_unchanged(self, shipped: Path) -> None:
        assert _resolve("types.conf", shipped, {"/user/types.conf": GLOW}) == ("/user/types.conf",)
        assert _resolve("*.conf", shipped, {"/user/types.conf": GLOW}) == ("/user/types.conf",)

    def test_a_missing_one_is_e3001_at_the_include_line_naming_the_spec(self, shipped: Path) -> None:
        with pytest.raises(ConfigError) as caught:
            parse_document('graph {}\n@include "rasl:nothing";\n')
        assert caught.value.line == 2
        assert caught.value.diagnostics[0].code == "E3001"
        assert "rasl:nothing" in caught.value.message

    @pytest.mark.parametrize("spec", ["rasl:glow.conf", "rasl:gl*", "rasl:Glow"])
    def test_a_misspelt_one_fails_the_load_at_the_include_line_naming_the_spec(
        self, shipped: Path, spec: str
    ) -> None:
        # A glob too: never knobly's warning W3005, which would load the config without the file
        with pytest.raises(ConfigError) as caught:
            parse_document(f'graph {{}}\n@include "{spec}";\n')
        assert caught.value.line == 2
        assert caught.value.diagnostics[0].code == "E3004"
        assert spec in caught.value.message


class TestLoading:
    """Acceptances 2 and 3: every loader reads shipped files, from disk, whatever its own source."""

    def test_a_root_file_on_disk_uses_a_shipped_graph_type(self, root: Path) -> None:
        assert {"left/wave", "left/smooth"} <= set(load_config(root).nodes)
        assert build_plan(load_document(root)) is not None
        assert build_plan(render_written(load_written(root))) is not None

    def test_a_text_uses_a_shipped_graph_type(self, shipped: Path) -> None:
        # parse_document's source is in memory: the shipped file is still read from disk
        assert build_plan(parse_document(ROOT)) is not None
        assert {"left/wave", "left/smooth"} <= set(parse_config(ROOT).nodes)

    def test_the_folder_is_read_when_called(self, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
        other = tmp_path / "other"
        other.mkdir()
        monkeypatch.setattr("rasl.config.document.SHIPPED_DIR", other)
        with pytest.raises(ConfigError, match="rasl:glow"):
            parse_document(ROOT)
        (other / "glow.conf").write_text(GLOW)
        assert build_plan(parse_document(ROOT)) is not None

    def test_a_shipped_file_includes_another_by_its_shipped_name(self, shipped: Path) -> None:
        (shipped / "both.conf").write_text('@include "rasl:glow";\n')
        assert build_plan(parse_document(ROOT.replace("rasl:glow", "rasl:both"))) is not None

    def test_a_shipped_file_never_reads_beside_itself_by_a_plain_path(self, shipped: Path) -> None:
        (shipped / "both.conf").write_text('@include "glow.conf";\n')
        with pytest.raises(ConfigError, match="glow.conf"):
            parse_document(ROOT.replace("rasl:glow", "rasl:both"))


class TestIsShipped:
    """Acceptance 4: a path under the shipped folder, at call time."""

    def test_paths_under_the_folder(self, shipped: Path) -> None:
        assert is_shipped(str(shipped / "glow.conf"))
        assert is_shipped(str(shipped / "sub" / ".." / "glow.conf"))
        assert not is_shipped(str(shipped.parent / "user" / "rasl.conf"))
        assert not is_shipped(str(shipped) + "-not" + "/glow.conf")
        assert not is_shipped(str(shipped / ".." / "glow.conf"))
        assert not is_shipped("config")

    def test_a_link_into_the_folder_is_followed(self, shipped: Path, tmp_path: Path) -> None:
        link = tmp_path / "link"
        link.symlink_to(shipped, target_is_directory=True)
        assert is_shipped(str(link / "glow.conf"))
        (tmp_path / "user").mkdir()
        root = tmp_path / "user" / "rasl.conf"
        root.write_text(ROOT.replace('"rasl:glow"', f'"{link}/glow.conf"'))
        graph = load_written(root)
        _shipped_statement(graph).insert_after(config_text("node Waveform extra;"))
        with pytest.raises(ConfigError, match="rasl:glow"):
            save_written(graph)
        assert (shipped / "glow.conf").read_text() == GLOW


def _shipped_statement(graph, name: str = "glow.conf"):
    document = next(d for path, d in graph.documents.items() if path.endswith(name))
    return next(s for s in document.block.walk() if s.name == "node")


class TestSave:
    """Acceptance 5: ``save_written`` writes nothing when a shipped file was edited."""

    def test_an_edited_shipped_file_is_refused_and_nothing_is_written(
        self, root: Path, shipped: Path
    ) -> None:
        graph = load_written(root)
        statement = _shipped_statement(graph)
        statement.insert_after(config_text("node Waveform extra;"))
        user = next(s for s in graph.documents[str(root)].block.walk() if s.name == "node")
        user.insert_after(config_text("node Waveform mine;"))
        with pytest.raises(ConfigError, match="rasl:glow"):
            save_written(graph)
        assert (shipped / "glow.conf").read_text() == GLOW
        assert root.read_text() == ROOT

    def test_the_users_own_files_still_save(self, root: Path) -> None:
        graph = load_written(root)
        user = next(s for s in graph.documents[str(root)].block.walk() if s.name == "node")
        user.insert_after(config_text("node Waveform mine;"))
        assert save_written(graph) == [str(root)]
        assert "node Waveform mine;" in root.read_text()


class TestLocks:
    """Acceptance 6: every line of a shipped file is locked, the shipped reason first."""

    def test_statement_lock_names_the_shipped_file(self, root: Path) -> None:
        graph = load_written(root)
        assert statement_lock(_shipped_statement(graph)) == f"is in rasl:glow, {LOCKED}"
        user = next(s for s in graph.documents[str(root)].block.walk() if s.name == "node")
        assert statement_lock(user) is None

    def test_the_shipped_reason_comes_before_a_file_read_twice(self, root: Path) -> None:
        root.write_text('@include "rasl:glow";\n@include "rasl:glow";\n' + ROOT.split("\n", 1)[1])
        graph = load_written(root)
        statement = _shipped_statement(graph)
        assert len(statement.copies()) == 2
        assert statement_lock(statement) == f"is in rasl:glow, {LOCKED}"

    def test_the_editors_view_shows_the_reason_on_shipped_lines(self, root: Path, shipped: Path) -> None:
        root.write_text(ROOT.replace("rasl:glow", 'rasl:glow";\n@include "rasl:lamp'))
        view = describe_config(root)
        nodes = {node.id: node for node in view.nodes}
        assert nodes["lamp"].locked == f"is in rasl:lamp, {LOCKED}"
        assert nodes["left"].locked is None


def _edit(path: Path, *edits, graph_type: str | None = None, preview: bool = False) -> EditResult:
    editor = ConfigEditor(path)
    call = editor.preview if preview else editor.apply
    return call(list(edits), base_version=editor.version(), graph_type=graph_type)


class TestEdits:
    """Acceptance 7: the editor refuses every edit that would change a shipped file."""

    @pytest.fixture
    def with_lamp(self, root: Path) -> Path:
        root.write_text(ROOT.replace("rasl:glow", 'rasl:glow";\n@include "rasl:lamp'))
        return root

    @pytest.mark.parametrize("preview", [False, True])
    def test_a_setting_of_a_node_in_a_shipped_file_is_refused(
        self, with_lamp: Path, shipped: Path, preview: bool
    ) -> None:
        with pytest.raises(EditRefused, match=f"rasl:lamp, {LOCKED}; it is locked") as caught:
            _edit(with_lamp, SetSetting("lamp", "output_channels", "2"), preview=preview)
        assert caught.value.index == 0
        assert (shipped / "lamp.conf").read_text() == LAMP

    def test_a_new_node_in_a_shipped_files_frame_is_refused(self, with_lamp: Path, shipped: Path) -> None:
        frame = str(shipped / "lamp.conf")
        assert frame in {f.id for f in describe_config(with_lamp).frames}
        with pytest.raises(EditRefused, match="rasl:lamp") as caught:
            _edit(
                with_lamp,
                SetSetting("wave", "output_channels", "2"),
                AddNode("Waveform", "extra", frame=frame),
            )
        assert caught.value.index == 1
        assert (shipped / "lamp.conf").read_text() == LAMP
        assert with_lamp.read_text() == ROOT.replace("rasl:glow", 'rasl:glow";\n@include "rasl:lamp')

    @pytest.mark.parametrize(
        "edit",
        [SetParam("speed", "wave", "fps"), RenameNode("smooth", "soft"), SetSetting("wave", "fps", "20")],
    )
    def test_a_graph_type_edit_is_refused(self, root: Path, shipped: Path, edit) -> None:
        with pytest.raises(EditRefused, match="rasl:glow") as caught:
            _edit(root, edit, graph_type="Glow")
        assert caught.value.index == 0
        assert (shipped / "glow.conf").read_text() == GLOW
        assert root.read_text() == ROOT

    def test_an_edit_that_reaches_a_shipped_file_past_the_lock_rule_is_still_refused(
        self, with_lamp: Path, shipped: Path, monkeypatch: pytest.MonkeyPatch
    ) -> None:
        # The lock rule blind to shipped files: the editor's own check refuses the changed file
        monkeypatch.setattr("rasl.config.locks.is_shipped", lambda path: False)
        with pytest.raises(
            EditRefused, match="It would change rasl:lamp, a graph file shipped with rasl"
        ) as caught:
            _edit(with_lamp, SetSetting("lamp", "output_channels", "2"))
        assert caught.value.index == 0
        assert (shipped / "lamp.conf").read_text() == LAMP

    def test_edits_to_the_users_own_file_still_apply_and_save(self, with_lamp: Path, shipped: Path) -> None:
        result = _edit(with_lamp, SetSetting("left", "rate", "20"), AddNode("Waveform", "extra"))
        assert result.ok, result.error
        assert result.saved == (str(with_lamp),)
        assert "rate 20;" in with_lamp.read_text() and "node Waveform extra;" in with_lamp.read_text()
        assert (shipped / "lamp.conf").read_text() == LAMP
        assert (shipped / "glow.conf").read_text() == GLOW
