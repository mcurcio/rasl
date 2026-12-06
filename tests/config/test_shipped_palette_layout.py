"""The hue table's indices written in ``rasl:palette`` (palette.conf) are the hue table's own.

The ``HueSlice`` graph type names the table's ``n`` column, its dark row and its extra rows by number, because
settings and connect slices are config text. This test is their guard: each number equals the constant in
``rasl.color.hue_table`` it stands for.
"""

from __future__ import annotations

from typing import Any

from rasl.color.hue_table import DARK_ROW, HUE_ROWS, ROWS, Col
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
    off = [e for edges in plan.adjacency.values() for e in edges if (e.target, e.target_port) == ("x/shares", "off")]
    assert len(off) == 1 and off[0].source == "x/n" and off[0].source_slice is not None
    assert (off[0].source_slice.start, off[0].source_slice.end) == (DARK_ROW, DARK_ROW + 1)


def test_slot_sum_takes_the_tables_extra_rows() -> None:
    assert _settings("x/sums").extras == ROWS - HUE_ROWS
    assert _settings("x/sums").circular is True
