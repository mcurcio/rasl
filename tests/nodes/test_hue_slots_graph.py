"""HueSlots, the graph type in ``rasl:palette``: which slices of the hue wheel (and whether the neutral cells) a hue
table's main colours take.

Tested through its public ports only (``table`` in, ``slots`` out), as a config uses it: a picture's
``HueHistogram`` on ``table``. The expected slots were recorded from the ``HueSlots`` node of a577c2b (degrees,
float64 scores), written here in turns. The decision rules are tested on the nodes inside
(``test_slot_picker_node.py``, ``tests/signal/test_bins.py``).
"""

from __future__ import annotations

from pathlib import Path

import numpy as np
import pytest

from rasl.color import convert
from rasl.config.build import parse_config
from rasl.config.document import parse_document
from rasl.config.expand import expand
from rasl.config.reload import ConfigSession
from rasl.config.structure import read_graph_lines
from rasl.graph.node import ensure_nodes_loaded
from rasl.runtime import Runtime
from rasl.signal.bins import SlotKind
from tests.color.test_hue_table import _cells, _edge_gap
from tests.runtime.ticking import ticking

RED = (1.0, 0.0, 0.0)
GREEN = (0.0, 1.0, 0.0)
BLUE = (0.0, 0.0, 1.0)
YELLOW = (1.0, 1.0, 0.0)
CYAN = (0.0, 1.0, 1.0)
MAGENTA = (1.0, 0.0, 1.0)
GREY = (0.5, 0.5, 0.5)


def _sunset(n: int = 141) -> np.ndarray:
    """A sunset gradient of ``n`` cells: OKLCH hue 20.25 to 90.25 degrees (0.5 degrees apart, so every cell sits a
    quarter degree from a bin edge), lightness 0.55 to 0.85."""
    k = np.linspace(0.0, 1.0, n)
    h = np.radians(20.25 + 70.0 * k)
    chroma = 0.17 - 0.03 * k
    lab = np.column_stack([0.55 + 0.3 * k, chroma * np.cos(h), chroma * np.sin(h)])
    return np.clip(convert(lab.astype(np.float32), "oklab", "srgb"), 0.0, 1.0)


PICTURES = {
    # name: (picture, settings, a577c2b's slots: (centre degree, width degrees) a hue slot, "N" the neutral slot)
    "rainbow": (
        _cells((CYAN, 10), (RED, 40), (BLUE, 20), (GREEN, 30), (MAGENTA, 15), (YELLOW, 25)),
        "count 6;",
        [(29, 22), (142, 22), (109, 22), (264, 22), (328, 22), (194, 22)],
    ),
    "sunset": (_sunset(), "count 4;", [(31, 22), (53, 22), (75, 22), (97, 22)]),
    "red, grey and blue": (_cells((RED, 60), (GREY, 50), (BLUE, 34)), "count 3;", [(29, 22), (264, 22), "N"]),
}


def _literal(rows: np.ndarray) -> str:
    """A matrix literal of ``rows``, each value exactly (float32 values written as Python floats)."""
    return "[" + ", ".join("[" + ", ".join(repr(float(v)) for v in row) + "]" for row in rows) + "]"


def _config(picture: np.ndarray, settings: str) -> str:
    return f"""@include "rasl:palette";
graph {{
    node literal pic color:srgb {_literal(picture)};
    node HueHistogram hist {{ connect pic; }}
    node HueSlots slots {{ {settings} connect hist; }}
    node SelectColumns kinds {{ columns [0]; connect slots; }}
    node ConsoleSink show {{ fps 1; connect kinds; }}
}}
"""


def _slots_port(config: str) -> tuple[str, str]:
    """HueSlots ``slots``' public ``slots`` output: the plan node and port it reads (``Expansion.of_type``)."""
    target = expand(read_graph_lines(parse_document(config))).of_type["slots"].outputs["slots"]
    return target.path_id, target.port or "slots"


def _expected(rows: list[tuple[int, int] | str]) -> np.ndarray:
    """a577c2b's slots in turns: a hue slot ``[1, (centre + 0.5) / 360, width / 360]``, the neutral ``[2, 0, NaN]``."""
    out = np.full((len(rows), 3), np.nan, dtype=np.float32)
    for j, row in enumerate(rows):
        if isinstance(row, tuple):
            out[j] = (SlotKind.RANGE, (row[0] + 0.5) / 360, row[1] / 360)
        else:
            out[j, :2] = (SlotKind.EXTRA, 0.0)
    return out


@pytest.mark.parametrize("name", sorted(PICTURES))
async def test_slots_are_the_ones_a577c2b_decided(name: str) -> None:
    picture, settings, recorded = PICTURES[name]
    config = _config(picture, settings)
    plan = parse_config(config)
    assert plan.input_counts[("show", "dmx")] == len(recorded)  # count rows (their kinds), known at build
    runtime = Runtime(plan)
    async with ticking(runtime) as ticker:
        for n in range(3):
            await ticker.tick(n / 40)
    slots = np.asarray(runtime.executor.latest[_slots_port(config)].payload)
    np.testing.assert_array_equal(slots, _expected(recorded))


@pytest.mark.parametrize("name", sorted(PICTURES))
def test_no_picture_puts_a_cell_on_a_bin_edge(name: str) -> None:
    # The slots are asserted exactly, so no cell may sit where float32 noise picks its bin (CI's CPUs differ)
    assert _edge_gap(PICTURES[name][0]) > 0.01


def test_a_reload_of_vividness_or_stickiness_is_taken_in_place(tmp_path: Path) -> None:
    ensure_nodes_loaded()
    path = tmp_path / "rasl.conf"
    path.write_text(_config(_cells((RED, 4), (GREY, 4)), "count 2;"))
    session = ConfigSession(path)
    path.write_text(
        path.read_text().replace("count 2;", "count 2; vividness 2; stickiness 1.5; slice_width 0.1;")
    )
    update = session.reload()
    assert update is not None and update.restarted == ()
    assert sorted(update.updated) == ["slots/boost", "slots/pick"]


def test_the_docs_hue_slots_example_builds() -> None:
    docs = (Path(__file__).parents[2] / "docs" / "nodes.md").read_text()
    section = docs.split("## Graph types shipped with rasl", 1)[1].split("### HueSlots", 1)[1]
    example = section.split("```nginx", 1)[1].split("```", 1)[0]
    assert example.lstrip().startswith('@include "rasl:palette";')
    plan = parse_config(example)
    assert plan.input_counts[("show", "dmx")] == 5  # four slots and the off row
