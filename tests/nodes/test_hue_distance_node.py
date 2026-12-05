"""HueDistance: the distance between the newest picture's table and the one shown."""

from __future__ import annotations

import numpy as np
import pytest

from rasl.color import hue_table as ht
from rasl.graph.node import TickContext
from rasl.nodes.color.hue_distance import HueDistanceNode
from rasl.signal import Frame, MatrixPayload
from tests.color.test_hue_table import _cells

RED, BLUE, BLACK = (1.0, 0.0, 0.0), (0.0, 0.0, 1.0), (0.0, 0.0, 0.0)


async def test_out_is_the_distance_stamped_with_input_and_0_while_shown_has_no_frame() -> None:
    node = HueDistanceNode(HueDistanceNode.Config(id="change"))

    async def pull() -> Frame | None:
        await node.pull(TickContext(tick=0, t=0.0, dt=0.025, wall_time=9.0))
        return node.outputs.out._publish()

    x = ht.measure(_cells((RED, 100), (BLACK, 44)), 0.07)
    y = ht.measure(_cells((BLUE, 100), (BLACK, 44)), 0.07)
    node.inputs.shown._write(Frame(topic="t", timestamp=1.0, payload=y))
    assert await pull() is None  # nothing before input has a frame

    node = HueDistanceNode(HueDistanceNode.Config(id="change"))
    node.inputs.input._write(Frame(topic="t", timestamp=2.0, payload=x))
    frame = await pull()
    assert frame is not None and frame.timestamp == 2.0 and isinstance(frame.payload, MatrixPayload)
    assert np.asarray(frame.payload).tolist() == [[0.0]]  # shown has no frame yet
    node.inputs.shown._write(Frame(topic="t", timestamp=1.5, payload=y))
    frame = await pull()
    assert frame is not None and frame.timestamp == 2.0
    assert np.asarray(frame.payload).shape == (1, 1)
    assert float(np.asarray(frame.payload)[0, 0]) == pytest.approx(ht.distance(x, y), rel=1e-6)
    assert ht.distance(x, y) > 0.0
