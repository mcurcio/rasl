"""HueDistance: the distance between two hue tables, a and b, stamped with the newer of their timestamps."""

from __future__ import annotations

import numpy as np
import pytest

from rasl.color import hue_table as ht
from rasl.graph.node import TickContext
from rasl.nodes.color.hue_distance import HueDistanceNode
from rasl.signal import Frame, MatrixPayload
from tests.color.test_hue_table import _cells, _measure

RED, BLUE, BLACK = (1.0, 0.0, 0.0), (0.0, 0.0, 1.0), (0.0, 0.0, 0.0)


async def test_out_is_the_distance_and_0_while_b_has_no_frame() -> None:
    node = HueDistanceNode(HueDistanceNode.Config(id="change"))

    async def pull() -> Frame | None:
        await node.pull(TickContext(tick=0, t=0.0, dt=0.025, wall_time=9.0))
        return node.outputs.out._publish()

    x = _measure(_cells((RED, 100), (BLACK, 44)), 0.07)
    y = _measure(_cells((BLUE, 100), (BLACK, 44)), 0.07)
    node.inputs.b._write(Frame(topic="t", timestamp=1.0, payload=y))
    assert await pull() is None  # nothing before a has a frame

    node = HueDistanceNode(HueDistanceNode.Config(id="change"))
    node.inputs.a._write(Frame(topic="t", timestamp=2.0, payload=x))
    frame = await pull()
    assert frame is not None and frame.timestamp == 2.0 and isinstance(frame.payload, MatrixPayload)
    assert np.asarray(frame.payload).tolist() == [[0.0]]  # b has no frame yet
    node.inputs.b._write(Frame(topic="t", timestamp=1.5, payload=y))
    frame = await pull()
    assert frame is not None and frame.timestamp == 2.0
    assert np.asarray(frame.payload).shape == (1, 1)
    assert float(np.asarray(frame.payload)[0, 0]) == pytest.approx(ht.distance(x, y), rel=1e-6)
    assert ht.distance(x, y) > 0.0


async def test_the_distance_is_the_same_with_a_and_b_swapped_and_stamped_with_the_newer_frame() -> None:
    x = _measure(_cells((RED, 100), (BLACK, 44)), 0.07)
    y = _measure(_cells((BLUE, 60), (RED, 40), (BLACK, 44)), 0.07)

    async def run(a: tuple[ht.HueTablePayload, float], b: tuple[ht.HueTablePayload, float]) -> Frame:
        node = HueDistanceNode(HueDistanceNode.Config(id="change"))
        node.inputs.a._write(Frame(topic="t", timestamp=a[1], payload=a[0]))
        node.inputs.b._write(Frame(topic="t", timestamp=b[1], payload=b[0]))
        await node.pull(TickContext(tick=0, t=0.0, dt=0.025, wall_time=9.0))
        frame = node.outputs.out._publish()
        assert frame is not None
        return frame

    forward, backward = await run((x, 2.0), (y, 3.5)), await run((y, 2.0), (x, 3.5))
    assert float(np.asarray(forward.payload)[0, 0]) == float(np.asarray(backward.payload)[0, 0]) > 0.0
    assert forward.timestamp == backward.timestamp == 3.5  # b's frame is the newer
    assert (await run((x, 4.0), (y, 3.5))).timestamp == 4.0  # a's frame is the newer
