from __future__ import annotations

import numpy as np
import pytest

from rasl.color import ColorPayload
from rasl.graph.node import TickContext
from rasl.nodes.effects.random_map import RandomMapNode
from rasl.signal import Frame, MatrixPayload


def _frame(payload) -> Frame:
    return Frame(topic="test", timestamp=0.0, payload=payload)


def _tick() -> TickContext:
    return TickContext(tick=0, t=0.0, dt=0.0, wall_time=0.0)


@pytest.mark.asyncio
async def test_random_map_preserves_mapping_between_frames() -> None:
    node = RandomMapNode(RandomMapNode.Config(id="rm", seed=1234))
    payload = MatrixPayload(np.array([[1.0], [2.0], [3.0], [4.0]], dtype=np.float32))

    node.inputs.input._write(_frame(payload))
    await node.pull(_tick())
    out = node.outputs.out._publish()
    assert out is not None

    mapping = node._mapping
    assert mapping is not None

    payload2 = MatrixPayload(np.array([[10.0], [20.0], [30.0], [40.0]], dtype=np.float32))
    node.inputs.input._write(_frame(payload2))
    await node.pull(_tick())
    out2 = node.outputs.out._publish()
    assert out2 is not None
    np.testing.assert_allclose(out2.payload.data, payload2.data[mapping])


@pytest.mark.asyncio
async def test_random_map_channel_override() -> None:
    node = RandomMapNode(RandomMapNode.Config(id="rm_override", channel_count=2, seed=5))
    payload = MatrixPayload(
        np.array(
            [
                [0.0, 1.0],
                [2.0, 3.0],
                [4.0, 5.0],
                [6.0, 7.0],
            ],
            dtype=np.float32,
        )
    )

    node.inputs.input._write(_frame(payload))
    await node.pull(_tick())
    out = node.outputs.out._publish()
    assert out is not None
    assert out.payload.data.shape == (2, 2)

    mapping = node._mapping
    assert mapping is not None
    np.testing.assert_allclose(out.payload.data, payload.data[mapping])


@pytest.mark.asyncio
async def test_random_map_detects_input_channel_change() -> None:
    node = RandomMapNode(RandomMapNode.Config(id="rm_change"))

    payload = MatrixPayload(np.array([[0.0, 1.0]], dtype=np.float32))
    node.inputs.input._write(_frame(payload))
    await node.pull(_tick())
    assert node.outputs.out._publish() is not None

    payload_mismatch = MatrixPayload(np.array([[0.0, 1.0], [2.0, 3.0]], dtype=np.float32))
    node.inputs.input._write(_frame(payload_mismatch))
    with pytest.raises(ValueError, match="input channel count changed"):
        await node.pull(_tick())


@pytest.mark.asyncio
async def test_random_map_preserves_color_payload_type() -> None:
    node = RandomMapNode(RandomMapNode.Config(id="rm_color", seed=99))
    payload = ColorPayload(
        np.array([[0.1, 0.4, 0.7]], dtype=np.float32),
        model="srgb",
    )

    node.inputs.input._write(_frame(payload))
    await node.pull(_tick())

    out = node.outputs.out._publish()
    assert out is not None
    assert isinstance(out.payload, ColorPayload)
    assert out.payload.model == "srgb"


async def _mapping(input_count: int, **config) -> np.ndarray:
    """The rows a RandomMap picks for an input of ``input_count`` rows (each row holds its own index)."""
    node = RandomMapNode(RandomMapNode.Config(id="rm", **config))
    rows = MatrixPayload(np.arange(input_count, dtype=np.float32).reshape(-1, 1))
    node.inputs.input._write(_frame(rows))
    await node.pull(_tick())
    out = node.outputs.out._publish()
    assert out is not None
    return np.asarray(out.payload.data)[:, 0].astype(int)


@pytest.mark.asyncio
async def test_random_map_shuffles_every_row_once_when_the_counts_match() -> None:
    picked = await _mapping(530, seed=7)
    assert sorted(picked) == list(range(530))  # a permutation: each input row once
    assert not np.array_equal(picked, np.arange(530))  # and shuffled
    assert np.array_equal(await _mapping(530, seed=7), picked)  # a seed repeats it


@pytest.mark.asyncio
async def test_random_map_with_fewer_outputs_uses_each_row_at_most_once() -> None:
    for seed in range(20):
        picked = await _mapping(10, channel_count=9, seed=seed)
        assert picked.size == 9 and len(set(picked)) == 9


@pytest.mark.asyncio
async def test_random_map_with_more_outputs_than_inputs_repeats_rows() -> None:
    picked = await _mapping(4, channel_count=50, seed=3)
    assert picked.size == 50 and set(picked) <= {0, 1, 2, 3}


@pytest.mark.asyncio
async def test_random_map_keeps_band_proportions_exactly() -> None:
    # Bands-like input: 3/4 of the rows one value, 1/4 another; a shuffle keeps the count of each
    node = RandomMapNode(RandomMapNode.Config(id="rm", seed=11))
    bands = np.array([[1.0]] * 300 + [[2.0]] * 100, dtype=np.float32)
    seen = []
    for _ in range(3):  # drawn once: the same lights on every frame
        node.inputs.input._write(_frame(MatrixPayload(bands)))
        await node.pull(_tick())
        out = np.asarray(node.outputs.out._publish().payload.data)[:, 0]
        assert int((out == 1.0).sum()) == 300 and int((out == 2.0).sum()) == 100
        seen.append(out)
    assert all(np.array_equal(out, seen[0]) for out in seen)
