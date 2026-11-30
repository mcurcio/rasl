"""Propagate: a change travels along the rows, delayed by tick time."""

from __future__ import annotations

import time
import warnings

import numpy as np
import pytest

from rasl.color import ColorPayload, OklabColorPayload, RgbColorPayload
from rasl.graph.node import TickContext
from rasl.nodes.effects.propagate import PropagateNode
from rasl.signal import Frame, MatrixPayload

DT = 0.25  # exact in binary, so summed times hit their marks


class _Driver:
    """Pulls one node on a clock that moves by ``dt`` per pull."""

    def __init__(self, dt: float = DT, **settings: object) -> None:
        self.node = PropagateNode(PropagateNode.Config(id="pr", **settings))
        self.dt = dt
        self.pulls = 0

    async def pull(self, data: np.ndarray, payload_type: type = MatrixPayload) -> np.ndarray:
        """One pull with ``data`` as the input; returns the output matrix."""
        payload = payload_type(np.asarray(data, dtype=np.float32))
        self.node.inputs.input._write(Frame(topic="t", timestamp=float(self.pulls), payload=payload))
        dt = self.dt if self.pulls else 0.0
        await self.node.pull(TickContext(tick=self.pulls, t=self.pulls * self.dt, dt=dt, wall_time=0.0))
        self.pulls += 1
        out = self.node.outputs.out._publish()
        assert out is not None
        assert type(out.payload) is MatrixPayload or isinstance(out.payload, ColorPayload)
        self.last = out
        return np.asarray(out.payload)

    def held(self) -> int:
        """Frames in the history."""
        return self.node._end - self.node._start


def _level(rows: int, value: float) -> np.ndarray:
    return np.full((rows, 1), value, dtype=np.float32)


@pytest.mark.asyncio
async def test_step_reaches_row_zero_at_once_and_last_row_after_spread() -> None:
    d = _Driver(spread="1s")  # 4 pulls; 5 rows, so a row every 0.25 s
    for _ in range(3):
        await d.pull(_level(5, 0.0))
    outs = [await d.pull(_level(5, 1.0))]
    outs += [await d.pull(_level(5, 1.0)) for _ in range(4)]
    assert outs[0][:, 0].tolist() == [1, 0, 0, 0, 0]
    assert outs[1][:, 0].tolist() == [1, 1, 0, 0, 0]
    assert outs[2][:, 0].tolist() == [1, 1, 1, 0, 0]
    assert outs[3][:, 0].tolist() == [1, 1, 1, 1, 0]
    assert outs[4][:, 0].tolist() == [1, 1, 1, 1, 1]


@pytest.mark.asyncio
async def test_reverse_flips_the_direction() -> None:
    d = _Driver(spread="1s", reverse=True)
    for _ in range(3):
        await d.pull(_level(5, 0.0))
    first = await d.pull(_level(5, 1.0))
    second = await d.pull(_level(5, 1.0))
    assert first[:, 0].tolist() == [0, 0, 0, 0, 1]
    assert second[:, 0].tolist() == [0, 0, 0, 1, 1]


@pytest.mark.asyncio
async def test_rows_keep_their_own_values_and_components() -> None:
    d = _Driver(spread="0.5s")
    a = np.array([[1, 2, 3], [4, 5, 6], [7, 8, 9]], dtype=np.float32)
    b = a + 10
    await d.pull(a)
    out = await d.pull(b)
    # Row 0 now, row 1 a pull ago, row 2 two pulls ago (the oldest held: a).
    np.testing.assert_array_equal(out[0], b[0])
    np.testing.assert_array_equal(out[1], a[1])
    np.testing.assert_array_equal(out[2], a[2])


@pytest.mark.asyncio
async def test_single_row_has_no_delay() -> None:
    d = _Driver(spread="2s")
    with warnings.catch_warnings():
        warnings.simplefilter("error")  # no division by N - 1 = 0
        await d.pull(_level(1, 0.0))
        out = await d.pull(_level(1, 1.0))
    assert out.shape == (1, 1)
    assert out[0, 0] == 1.0


@pytest.mark.asyncio
async def test_before_history_exists_shows_the_oldest_frame() -> None:
    d = _Driver(spread="10s")
    out = await d.pull(_level(3, 0.5))
    assert out[:, 0].tolist() == [0.5, 0.5, 0.5]
    out = await d.pull(_level(3, 0.75))
    assert out[:, 0].tolist() == [0.75, 0.5, 0.5]


@pytest.mark.asyncio
async def test_shape_change_clears_the_history() -> None:
    d = _Driver(spread="1s")
    for _ in range(4):
        await d.pull(_level(5, 0.0))
    out = await d.pull(_level(3, 1.0))
    assert out.shape == (3, 1)
    assert out[:, 0].tolist() == [1, 1, 1]  # nothing older than the new frame
    assert d.held() == 1


@pytest.mark.asyncio
async def test_shorter_spread_on_reload_trims_the_history() -> None:
    d = _Driver(spread="4s")
    for _ in range(20):
        await d.pull(_level(5, 0.0))
    assert d.held() == 17  # 4 s of pulls plus one, plus the frame at its edge
    d.node.update_config(PropagateNode.Config(id="pr", spread="1s"))
    assert d.held() == 5
    out = await d.pull(_level(5, 1.0))
    assert out[:, 0].tolist() == [1, 0, 0, 0, 0]
    assert d.held() == 5


@pytest.mark.asyncio
async def test_history_is_bounded_by_spread_and_rate() -> None:
    d = _Driver(spread="1s")
    for _ in range(500):
        await d.pull(_level(5, 0.0))
    assert d.held() <= 6
    assert d.node._times.shape[0] < 64  # storage does not grow with pulls


@pytest.mark.asyncio
async def test_time_comes_from_dt_not_from_pull_count() -> None:
    fast = _Driver(dt=0.125, spread="1s")
    slow = _Driver(dt=0.5, spread="1s")
    for d in (fast, slow):
        for _ in range(2):
            await d.pull(_level(3, 0.0))
    # The step arrives at the middle row 0.5 s after it, and at the last row after 1 s:
    # 4 and 8 pulls at 0.125 s, but 1 and 2 pulls at 0.5 s.
    fast_out = [await fast.pull(_level(3, 1.0)) for _ in range(9)]
    slow_out = [await slow.pull(_level(3, 1.0)) for _ in range(3)]
    assert fast_out[0][:, 0].tolist() == [1, 0, 0]
    assert fast_out[3][:, 0].tolist() == [1, 0, 0]
    assert fast_out[4][:, 0].tolist() == [1, 1, 0]
    assert fast_out[7][:, 0].tolist() == [1, 1, 0]
    assert fast_out[8][:, 0].tolist() == [1, 1, 1]
    assert slow_out[0][:, 0].tolist() == [1, 0, 0]
    assert slow_out[1][:, 0].tolist() == [1, 1, 0]
    assert slow_out[2][:, 0].tolist() == [1, 1, 1]


@pytest.mark.asyncio
@pytest.mark.parametrize("payload_type", [RgbColorPayload, OklabColorPayload, MatrixPayload])
async def test_the_payload_type_is_kept(payload_type: type) -> None:
    d = _Driver(spread="1s")
    await d.pull(np.zeros((4, 3)), payload_type)
    assert type(d.last.payload) is payload_type
    assert np.asarray(d.last.payload).shape == (4, 3)


@pytest.mark.asyncio
async def test_each_written_frame_carries_the_tick_time() -> None:
    node = PropagateNode(PropagateNode.Config(id="pr", spread="1s"))
    node.inputs.input._write(Frame(topic="t", timestamp=6.0, payload=MatrixPayload(_level(5, 1.0))))
    stamps = []
    for n in range(3):  # one input frame held while the wave moves
        await node.pull(TickContext(tick=n, t=n * DT, dt=DT if n else 0.0, wall_time=10.0 + n))
        out = node.outputs.out._publish()
        assert out is not None
        stamps.append(out.timestamp)
    assert stamps == [10.0, 11.0, 12.0]


@pytest.mark.asyncio
async def test_time_passes_while_the_input_has_no_frame() -> None:
    node = PropagateNode(PropagateNode.Config(id="pr", spread="1s"))  # 5 rows: 0.25 s apart
    port = node.inputs.input

    async def pull(n: int, value: float | None) -> list[float]:
        if value is None:
            port._clear()
        else:
            port._write(Frame(topic="t", timestamp=float(n), payload=MatrixPayload(_level(5, value))))
        await node.pull(TickContext(tick=n, t=n * DT, dt=DT if n else 0.0, wall_time=0.0))
        out = node.outputs.out._publish()
        return [] if out is None else np.asarray(out.payload)[:, 0].tolist()

    for n in range(4):
        await pull(n, 0.0)
    await pull(4, 0.5)  # at 1 s
    for n in range(5, 8):  # the source stalls for 0.75 s
        assert await pull(n, None) == []
    # At 2 s every row but the first is 0.25 to 1 s back: all after the 0.5 arrived. With
    # the stall uncounted, 0.5 would be only 0.25 s old and rows 2 to 4 would still be 0.
    assert await pull(8, 1.0) == [1.0, 0.5, 0.5, 0.5, 0.5]


@pytest.mark.asyncio
async def test_no_frame_writes_nothing() -> None:
    node = PropagateNode(PropagateNode.Config(id="pr", spread="1s"))
    await node.pull(TickContext(tick=0, t=0.0, dt=0.0, wall_time=0.0))
    assert node.outputs.out._publish() is None


@pytest.mark.asyncio
async def test_pull_is_well_under_one_millisecond() -> None:
    d = _Driver(dt=0.025, spread="3s")
    data = np.random.default_rng(1).random((530, 3), dtype=np.float32)
    for _ in range(200):  # fill the history: 3 s at 40 Hz is 120 frames
        await d.pull(data)
    node = d.node
    assert d.held() >= 120
    samples = []
    for _ in range(200):
        node.inputs.input._write(Frame(topic="t", timestamp=float(d.pulls), payload=MatrixPayload(data)))
        start = time.perf_counter()
        await node.pull(TickContext(tick=d.pulls, t=0.0, dt=0.025, wall_time=0.0))
        samples.append(time.perf_counter() - start)
        d.pulls += 1
    assert float(np.median(samples)) < 0.001
