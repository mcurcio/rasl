"""HueStats: each measurement of a hue table on its own output."""

from __future__ import annotations

import numpy as np
import pytest

from rasl.color import hue_table as ht
from rasl.color.hue_table import Col, HueTablePayload
from rasl.graph.node import TickContext
from rasl.nodes.color.hue_stats import HueStatsNode
from rasl.signal import Frame, MatrixPayload
from tests.color.test_hue_table import _cells

RED, BLUE, GREY, BLACK = (1.0, 0.0, 0.0), (0.0, 0.0, 1.0), (0.5, 0.5, 0.5), (0.0, 0.0, 0.0)
_SINGLES = ("brightness", "dark", "neutral", "dark_depth", "saturation")


async def _pull(node: HueStatsNode, table: HueTablePayload | None, stamp: float = 0.0) -> dict[str, Frame | None]:
    if table is not None:
        node.inputs.input._write(Frame(topic="t", timestamp=stamp, payload=table))
    await node.pull(TickContext(tick=0, t=0.0, dt=0.025, wall_time=50.0))
    return {port: getattr(node.outputs, port)._publish() for port in (*_SINGLES, "hues")}


async def test_each_output_is_the_tables_reading_stamped_with_its_timestamp() -> None:
    node = HueStatsNode(HueStatsNode.Config(id="stats"))
    assert all(frame is None for frame in (await _pull(node, None)).values())  # nothing before a table
    table = ht.measure(_cells((RED, 36), (BLUE, 36), (GREY, 36), ((0.05, 0.0, 0.0), 36)), 0.07)
    for _ in range(3):  # written on every pull once a table has come
        out = await _pull(node, table, 3.25)
        for port in _SINGLES:
            frame = out[port]
            assert frame is not None and frame.timestamp == 3.25 and isinstance(frame.payload, MatrixPayload)
            assert np.asarray(frame.payload).shape == (1, 1)
            assert float(np.asarray(frame.payload)[0, 0]) == pytest.approx(getattr(ht, port)(table), abs=1e-6), port
        hues = out["hues"]
        assert hues is not None and hues.timestamp == 3.25
        np.testing.assert_allclose(np.asarray(hues.payload)[:, 0], ht.hues(table), atol=1e-7)
        assert np.asarray(hues.payload).shape == (360, 1)


async def test_every_output_is_clipped_to_0_to_1() -> None:
    # A fully coloured table, one hue holding all the chroma, as saturated as chroma twice its lightness
    data = np.zeros((362, 7), np.float32)
    data[10, Col.N], data[10, Col.L], data[10, Col.CHROMA], data[10, Col.SATW] = 1.0, 0.15, 0.3, 0.6
    table = HueTablePayload(data)
    assert ht.saturation(table) == pytest.approx(2.0)
    out = await _pull(HueStatsNode(HueStatsNode.Config(id="stats")), table)
    frame = out["saturation"]
    assert frame is not None and float(np.asarray(frame.payload)[0, 0]) == 1.0
    hues = out["hues"]
    assert hues is not None
    assert float(np.asarray(hues.payload).max()) == pytest.approx(1.0) and float(np.asarray(hues.payload).min()) == 0.0


async def test_the_brightness_of_the_lit_cells_undoes_the_lift() -> None:
    node = HueStatsNode(HueStatsNode.Config(id="stats"))
    for picture, level in (
        (_cells((RED, 144)), 1.0),
        (_cells((GREY, 144)), 0.5),
        (_cells((GREY, 72), (BLACK, 72)), 0.5),  # half black: half the lights off, not dimmer
        (_cells((GREY, 72), ((1.0, 1.0, 1.0), 72)), 0.75),
        (_cells(((0.0, 0.0, 0.4), 72), ((0.0, 0.0, 0.8), 72)), 0.6),
        (_cells((BLACK, 144)), 0.0),  # no lit cell
    ):
        out = await _pull(node, ht.measure(picture, 0.07))
        frame = out["brightness"]
        assert frame is not None and float(np.asarray(frame.payload)[0, 0]) == pytest.approx(level, abs=1e-6)
