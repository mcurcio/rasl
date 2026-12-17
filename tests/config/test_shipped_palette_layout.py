"""The hue table's indices written in ``rasl:palette`` (palette.conf) are the hue table's own.

The ``HueSlots`` and ``HueSlice`` graph types name the table's ``n`` and ``chroma`` columns, its neutral and dark
rows and its extra rows by number, because settings and connect slices are config text; ``HueSlots`` also holds
the chroma scale (``1 / 0.2``) as a Math constant. This test is their guard: each number equals the constant in
``rasl.color.hue_table`` it stands for.
"""

from __future__ import annotations

from typing import Any

from rasl.color.hue_table import DARK_ROW, HUE_ROWS, NEUTRAL_ROW, ROWS, Col
from rasl.config.build import parse_config
from rasl.config.document import parse_document
from rasl.config.expand import expand
from rasl.config.node_directive import node_config
from rasl.config.structure import read_graph_lines

CONFIG = """@include "rasl:palette";
graph {
    node literal pic color:srgb [[1, 0, 0]];
    node HueHistogram table { connect pic; }
    node literal meter matrix [[1, 0.0819, 0.111]];
    node HueSlice x { connect table table; connect meter slots; }
    node HueSlots y { connect table; }
}
"""


def _settings(path: str) -> Any:
    """The validated config of the inner node ``path`` of ``CONFIG``."""
    tree = parse_document(CONFIG)
    planned = {node.path_id: node for node in expand(read_graph_lines(tree)).nodes}
    node = planned[path]
    return node_config(node.type, path, node.directive, tree, node.params, node.supplied)[1]


def test_both_select_columns_of_hue_slice_take_the_n_column() -> None:
    assert _settings("x/parts").columns == [Col.N]
    assert _settings("x/n").columns == [Col.N]


def test_the_off_part_is_the_dark_row_of_n() -> None:
    plan = parse_config(CONFIG)
    off = [
        e
        for edges in plan.adjacency.values()
        for e in edges
        if (e.target, e.target_port) == ("x/shares", "off")
    ]
    assert len(off) == 1 and off[0].source == "x/n" and off[0].source_slice is not None
    assert (off[0].source_slice.start, off[0].source_slice.end) == (DARK_ROW, DARK_ROW + 1)


def test_slot_sum_takes_the_tables_extra_rows() -> None:
    assert _settings("x/sums").extras == ROWS - HUE_ROWS
    assert _settings("x/sums").circular is True


def test_hue_slots_select_columns_take_the_n_and_chroma_columns() -> None:
    assert _settings("y/n").columns == [Col.N]
    assert _settings("y/chroma").columns == [Col.CHROMA]


def test_the_cover_and_score_slices_end_after_the_neutral_row_leaving_dark_out() -> None:
    plan = parse_config(CONFIG)
    edges = {e.target_port: e for edges in plan.adjacency.values() for e in edges if e.target == "y/pick"}
    assert sorted(edges) == ["cover", "part", "score"]
    assert edges["cover"].source == "y/n" and edges["score"].source == "y/score"
    for port in ("cover", "score"):
        edge = edges[port]
        assert edge.source_slice is not None
        assert (edge.source_slice.start, edge.source_slice.end) == (0, NEUTRAL_ROW + 1)


def test_the_part_slot_picker_holds_to_part_eps_is_1_minus_the_dark_row_of_n() -> None:
    plan = parse_config(CONFIG)
    part = [
        e
        for edges in plan.adjacency.values()
        for e in edges
        if (e.target, e.target_port) == ("y/pick", "part")
    ]
    assert len(part) == 1 and part[0].source == "y/lit"
    dark = [
        e for edges in plan.adjacency.values() for e in edges if (e.target, e.target_port) == ("y/lit", "b")
    ]
    assert len(dark) == 1 and dark[0].source == "y/n" and dark[0].source_slice is not None
    assert (dark[0].source_slice.start, dark[0].source_slice.end) == (DARK_ROW, DARK_ROW + 1)
    lit = _settings("y/lit")
    assert (lit.operation, lit.constant_a, lit.clamp) == ("subtract", 1.0, False)


def test_slot_picker_takes_the_neutral_row_as_its_one_extra_row_on_a_circle() -> None:
    assert _settings("y/pick").extras == NEUTRAL_ROW + 1 - HUE_ROWS
    assert _settings("y/pick").circular is True


def test_per_scale_divides_chroma_by_its_scale_0_2() -> None:
    assert _settings("y/per_scale").constant_b == 1 / 0.2
    assert _settings("y/per_scale").operation == "multiply" and _settings("y/boost").operation == "multiply"
    assert _settings("y/score").operation == "add"
