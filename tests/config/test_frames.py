"""Frames (rasl-e1a.3): the included files that hold the running graph's nodes, as the
editor's view reports them, read through the real config files."""

from __future__ import annotations

from pathlib import Path

from rasl.config.frames import FRAME_ID_SEPARATOR, Frame, frame_id, frames_of
from rasl.config.view import describe_config

LIB = """\
@snippet tap $name {
    node ConsoleSink $name { connect wave; }
}
graph Glow {
    node Waveform pulse { output_channels 3; }
    node Smooth soft { connect pulse input; }
    output out soft;
}
"""


def _write(folder: Path, files: dict[str, str]) -> Path:
    for name, text in files.items():
        (folder / name).parent.mkdir(parents=True, exist_ok=True)
        (folder / name).write_text(text)
    return folder / "root.conf"


def _frames_by_node(root: Path) -> dict[str, str | None]:
    view = describe_config(root)
    assert view.error is None, view.error
    return {node.id: node.frame for node in view.nodes}


def test_a_file_with_nodes_is_a_frame_and_one_with_only_types_and_snippets_is_not(tmp_path: Path) -> None:
    root = _write(
        tmp_path,
        {
            "root.conf": '@include "lib.conf";\ngraph { node Waveform wave { output_channels 3; } }\n'
            '@include "a.conf";\n',
            "a.conf": "graph { node Glow glow {} node ConsoleSink sink { connect glow; } }\n",
            "lib.conf": LIB,
        },
    )
    view = describe_config(root)
    a = str((tmp_path / "a.conf").resolve())

    assert view.frames == (Frame(id=a, label="a.conf", path=a, parent=None),)
    assert {n.id: n.frame for n in view.nodes} == {"wave": None, "glow": a, "sink": a}
    # A type's own inner nodes are never framed, wherever its graph is written
    (glow,) = view.graph_types
    assert [n.frame for n in glow.nodes] == [None, None]


def test_nested_includes_give_parent_chains_and_moving_lines_keeps_the_ids(tmp_path: Path) -> None:
    # outer.conf holds no node itself, only the include of a file that does: it is still a frame
    room = "graph {\n    node Waveform lamp { output_channels 3; }\n    node ConsoleSink desk { connect lamp; }\n}\n"
    root = _write(
        tmp_path,
        {
            "root.conf": 'graph { node Waveform wave { output_channels 3; } }\n@include "house/outer.conf";\n',
            "house/outer.conf": '@include "rooms/room.conf";\n',
            "house/rooms/room.conf": room,
        },
    )
    outer = str((tmp_path / "house/outer.conf").resolve())
    inner = str((tmp_path / "house/rooms/room.conf").resolve())
    inner_id = f"{outer}{FRAME_ID_SEPARATOR}{inner}"

    view = describe_config(root)
    assert view.frames == (
        Frame(id=outer, label="outer.conf", path=outer, parent=None),
        Frame(id=inner_id, label="room.conf", path=inner, parent=outer),
    )
    assert _frames_by_node(root) == {"wave": None, "lamp": inner_id, "desk": inner_id}

    (tmp_path / "house/rooms/room.conf").write_text(
        "# moved around\n\ngraph {\n    node ConsoleSink desk { connect lamp; }\n\n\n"
        "    node Waveform lamp { output_channels 3; }\n}\n"
    )
    assert describe_config(root).frames == view.frames
    assert _frames_by_node(root) == {"wave": None, "desk": inner_id, "lamp": inner_id}


def test_a_use_is_framed_where_it_is_read_not_where_its_snippet_is_written(tmp_path: Path) -> None:
    root = _write(
        tmp_path,
        {
            "root.conf": '@include "lib.conf";\ngraph { node Waveform wave { output_channels 3; } }\n'
            '@include "a.conf";\n',
            "a.conf": "graph { @use tap probe; }\n",
            "lib.conf": LIB,
        },
    )
    a = str((tmp_path / "a.conf").resolve())

    assert _frames_by_node(root) == {"wave": None, "probe": a}
    assert [f.id for f in describe_config(root).frames] == [a]


def test_a_root_with_no_includes_has_no_frames(tmp_path: Path) -> None:
    root = _write(tmp_path, {"root.conf": "graph { node Waveform wave { output_channels 3; } }\n"})
    view = describe_config(root)
    assert view.frames == ()
    assert [n.frame for n in view.nodes] == [None]


def test_frames_of_lists_every_prefix_once_parents_first() -> None:
    chains = [
        ("/c/b.conf", "/c/c.conf"),
        (),
        ("/c/a.conf",),
        ("/c/b.conf", "/c/c.conf"),
        ("/c/b.conf", "/c/d.conf"),
    ]
    frames = frames_of(chains)
    assert [(f.id, f.label, f.parent) for f in frames] == [
        ("/c/b.conf", "b.conf", None),
        ("/c/b.conf|/c/c.conf", "c.conf", "/c/b.conf"),
        ("/c/a.conf", "a.conf", None),
        ("/c/b.conf|/c/d.conf", "d.conf", "/c/b.conf"),
    ]
    assert frame_id(()) is None
    assert frame_id(("/c/b.conf", "/c/c.conf")) == "/c/b.conf|/c/c.conf"
