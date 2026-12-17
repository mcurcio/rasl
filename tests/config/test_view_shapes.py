"""The editor's view of an output that passes on what feeds it: its type and width follow the graph's connections.

``describe_config`` builds each plan node on its own for its ports. An output with ``same_as`` (``PadRows``,
``Smooth``, a graph type's input) declares only a plain matrix of unknown width; the view follows the connections
(``GraphBuilder.output_shapes``) so it shows what the port carries, as the config builder types it.
"""

from __future__ import annotations

from pathlib import Path

from rasl.config.view import NodeView, PortView, describe_config

PALETTE = """@include "rasl:palette";
graph {
    node literal pic color:srgb [[1, 0, 0], [0, 0, 1]];
    node HueHistogram hist { connect pic; }
    node HueSlots meter { connect hist; }
    node HueSlice slice { connect hist table; connect meter slots; }
    node Lift lift { connect slice.colors; }
    node literal lab color:oklab [[0.7, 0.1, 0.05]];
    node PadRows padded { connect lab; }
    node ConsoleSink level { fps 1; connect lift; }
}
"""


def _port(ports: tuple[PortView, ...], name: str) -> tuple[tuple[str, ...], int | None]:
    port = next(p for p in ports if p.name == name)
    return port.types, port.components


def _node(nodes: tuple[NodeView, ...], node_id: str) -> NodeView:
    return next(n for n in nodes if n.id == node_id)


def test_a_graph_type_nodes_output_through_pad_rows_is_its_colors_type_and_width(tmp_path: Path) -> None:
    path = tmp_path / "rasl.conf"
    path.write_text(PALETTE)
    view = describe_config(path)
    assert view.error is None
    slice_ = _node(view.nodes, "slice")
    assert _port(slice_.outputs, "colors") == (("color:oklab",), 3)  # HueColor's, through PadRows
    assert _port(slice_.outputs, "shares") == (("matrix",), 1)
    assert slice_.inner is not None
    assert _port(_node(slice_.inner.nodes, "slice/colors").outputs, "out") == (("color:oklab",), 3)
    assert _port(_node(slice_.inner.nodes, "slice/sums").outputs, "sums") == (
        ("matrix",),
        7,
    )  # the hook's width
    assert _port(_node(slice_.inner.nodes, "slice/table").outputs, "out") == (
        ("hue_table",),
        7,
    )  # a graph input


def test_a_plain_pass_through_node_shows_what_feeds_it(tmp_path: Path) -> None:
    path = tmp_path / "rasl.conf"
    path.write_text(PALETTE)
    nodes = describe_config(path).nodes
    # A colour literal declares its model's own type, and the pass-through shows it
    assert (
        _port(_node(nodes, "padded").outputs, "out")
        == _port(_node(nodes, "lab").outputs, "out")
        == (("color:oklab",), 3)
    )


def test_a_graph_types_own_outputs_follow_its_inner_connections(tmp_path: Path) -> None:
    path = tmp_path / "rasl.conf"
    path.write_text(PALETTE)
    types = {t.name: t for t in describe_config(path).graph_types}
    assert _port(types["HueSlice"].outputs, "colors") == (("color:oklab",), 3)
    assert _port(types["Palette"].outputs, "table") == (("hue_table",), 7)  # HueSmooth's Smooth passes it on


def test_lift_and_the_palette_types_show_the_model_lift_passes_on(tmp_path: Path) -> None:
    path = tmp_path / "rasl.conf"
    path.write_text(PALETTE)
    view = describe_config(path)
    assert _port(_node(view.nodes, "lift").outputs, "out") == (("color:oklab",), 3)  # HueSlice's model, kept
    types = {t.name: t for t in view.graph_types}
    assert _port(types["Palette"].outputs, "colors") == (("color:oklab",), 3)


def test_a_palette_string_node_shows_oklab_lights(tmp_path: Path) -> None:
    path = tmp_path / "rasl.conf"
    path.write_text(
        PALETTE.replace(
            "    node ConsoleSink level",
            "    node PaletteString tv { count 2; lights 10; connect pic; }\n    node ConsoleSink level",
        )
    )
    view = describe_config(path)
    assert view.error is None
    assert _port(_node(view.nodes, "tv").outputs, "out") == (("color:oklab",), 3)


def test_a_config_that_does_not_build_is_still_described(tmp_path: Path) -> None:
    path = tmp_path / "rasl.conf"
    path.write_text(PALETTE.replace("connect lab;", "connect nowhere;"))
    view = describe_config(path)
    assert view.error is not None
    assert _port(_node(view.nodes, "slice").outputs, "colors") == (("color:oklab",), 3)
    assert _port(_node(view.nodes, "padded").outputs, "out") == (("matrix",), None)  # nothing feeds it
