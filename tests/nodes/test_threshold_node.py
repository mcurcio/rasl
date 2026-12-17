"""Threshold: when ``below`` turns true and false, and what counts as no picture."""

from __future__ import annotations

import numpy as np
import pytest

from rasl.config.build import parse_config
from rasl.graph.node import TickContext
from rasl.nodes.effects.threshold import ThresholdNode
from rasl.signal import BoolPayload, Frame, MatrixPayload

DT = 0.25  # exact in binary, so summed times hit their marks


class _Driver:
    """Pulls one node on a clock that moves by ``DT``, stamping each new frame with it."""

    def __init__(self, **settings: object) -> None:
        self.node = ThresholdNode(ThresholdNode.Config(id="th", **settings))
        self.t = 0.0
        self.pulls = 0

    async def pull(self, *values: float | None) -> bool:
        """One pull: a new frame of ``values``, or none (the input keeps its last frame)."""
        data = None
        if values and values[0] is not None:
            data = np.asarray(values, dtype=np.float32).reshape(-1, 1)
        return await self.pull_matrix(data)

    async def pull_matrix(self, data: np.ndarray | None) -> bool:
        """One pull: a new frame holding ``data``, or none when it is None."""
        if self.pulls:
            self.t += DT
        if data is not None:
            self.node.inputs.input._write(Frame(topic="t", timestamp=self.t, payload=MatrixPayload(data)))
        await self.node.pull(
            TickContext(tick=self.pulls, t=self.t, dt=DT if self.pulls else 0.0, wall_time=self.t)
        )
        self.pulls += 1
        out = self.node.outputs.below._publish()
        assert out is not None and isinstance(out.payload, BoolPayload)
        assert np.asarray(out.payload).shape == (1, 1)
        return bool(np.asarray(out.payload).item())

    async def run(self, seconds: float, *values: float | None) -> list[bool]:
        """Pull for ``seconds`` (after the current pull), a new frame each time unless None."""
        return [await self.pull(*values) for _ in range(int(seconds / DT))]


@pytest.mark.asyncio
async def test_below_for_long_enough_turns_true_and_shorter_stays_false() -> None:
    d = _Driver(level=0.1, below_for="1s")
    assert await d.pull(0.5) is False
    assert await d.pull(0.05) is False  # below from here
    states = await d.run(1.0, 0.05)
    assert states == [False, False, False, True]  # true once 1 s has passed

    short = _Driver(level=0.1, below_for="1s")
    await short.pull(0.5)
    await short.pull(0.05)
    assert await short.run(0.75, 0.05) == [False, False, False]
    assert await short.pull(0.5) is False  # the dip ended before 1 s


@pytest.mark.asyncio
async def test_true_turns_false_only_after_above_for_and_a_short_spike_keeps_it_true() -> None:
    d = _Driver(level=0.1, above_for="1s")
    assert await d.pull(0.0) is False  # the first state is false, even dark with below_for 0s
    assert await d.pull(0.0) is True  # below_for 0s

    await d.pull(0.9)  # a spike: above from here
    assert await d.run(0.5, 0.9) == [True, True]
    assert await d.pull(0.0) is True  # it ended before 1 s
    await d.pull(0.9)
    states = await d.run(1.0, 0.9)
    assert states == [True, True, True, False]


@pytest.mark.asyncio
async def test_level_itself_counts_as_above() -> None:
    d = _Driver(level=0.5)
    await d.pull(0.5)
    assert await d.pull(0.5) is False


@pytest.mark.asyncio
async def test_max_and_mean_differ_on_one_bright_channel() -> None:
    frame = (0.9, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0)  # mean 0.09
    by_max = _Driver(level=0.1, measure="max")
    by_mean = _Driver(level=0.1, measure="mean")
    for d in (by_max, by_mean):
        await d.pull(*frame)
    assert await by_max.pull(*frame) is False
    assert await by_mean.pull(*frame) is True


@pytest.mark.asyncio
async def test_no_new_frames_count_as_below_and_resumed_frames_turn_it_false() -> None:
    d = _Driver(level=0.1, below_for="1s", above_for="0.5s")
    assert await d.pull(0.9) is False
    # The input keeps its last (bright) frame, but nothing new arrives
    assert await d.run(1.0, None) == [False, False, False, True]
    assert await d.run(1.0, None) == [True] * 4

    await d.pull(0.9)  # frames resume, bright
    assert await d.run(0.5, 0.9) == [True, False]


@pytest.mark.asyncio
async def test_between_frames_the_last_value_holds_when_pulled_faster_than_the_source() -> None:
    d = _Driver(level=0.1, below_for="2s", above_for="1s")
    dark = [await d.pull(0.0 if n % 2 == 0 else None) for n in range(12)]  # a new frame every other pull
    assert dark.index(True) == 8  # 2 s after the first dark frame
    bright = [await d.pull(0.9 if n % 2 == 0 else None) for n in range(8)]
    assert bright == [True] * 4 + [False] * 4  # the pulls between bright frames count as bright


@pytest.mark.asyncio
async def test_an_empty_matrix_and_an_all_nan_matrix_count_as_dark() -> None:
    for data in (np.zeros((0, 1), dtype=np.float32), np.full((3, 1), np.nan, dtype=np.float32)):
        d = _Driver(level=0.1)
        await d.pull(0.9)
        assert await d.pull_matrix(data) is True


@pytest.mark.asyncio
async def test_nan_values_are_left_out_of_the_measure() -> None:
    d = _Driver(level=0.1)
    await d.pull(0.0)
    assert await d.pull_matrix(np.array([[np.nan], [0.9]], dtype=np.float32)) is False
    m = _Driver(level=0.5, measure="mean")
    await m.pull(0.0)
    assert await m.pull_matrix(np.array([[np.nan], [0.9], [0.8]], dtype=np.float32)) is False


@pytest.mark.asyncio
async def test_a_new_level_applies_to_the_held_frame_without_a_new_one() -> None:
    d = _Driver(level=0.9)
    await d.pull(0.5)
    assert await d.pull(0.5) is True
    d.node.update_config(ThresholdNode.Config(id="th", level=0.1, below_for="10s"))
    assert await d.pull(None) is False  # the held 0.5 is now above level


@pytest.mark.asyncio
async def test_before_the_first_frame_the_input_is_dark() -> None:
    d = _Driver(level=0.1, below_for="1s")
    assert await d.pull(None) is False  # the first state is false
    assert await d.run(1.0, None) == [False, False, False, True]


@pytest.mark.asyncio
async def test_a_frame_with_the_same_timestamp_is_not_new() -> None:
    d = _Driver(level=0.1, below_for="0.5s")
    await d.pull(0.9)
    stale = d.node.inputs.input.read()
    assert stale is not None
    d.node.inputs.input._write(stale.with_payload(stale.payload))  # passed on unchanged
    assert await d.pull(None) is False
    d.node.inputs.input._write(stale.with_payload(stale.payload))
    assert await d.pull(None) is True  # 0.5 s without a new frame


@pytest.mark.asyncio
async def test_update_config_keeps_the_state() -> None:
    d = _Driver(level=0.1)
    await d.pull(0.0)
    assert await d.pull(0.0) is True
    d.node.update_config(ThresholdNode.Config(id="th", level=0.1, above_for="10s"))
    assert await d.run(1.0, 0.9) == [True] * 4


def test_a_threshold_drives_a_crossfade_selector() -> None:
    plan = parse_config(
        """
graph {
    node SacnUniverse capture { universe 1; channels 30; }
    node Reshape pixels { components 3; connect capture; }
    node Color picture rgb { connect pixels; }
    node literal white color:srgb [[1, 1, 1], [1, 1, 1], [1, 1, 1], [1, 1, 1], [1, 1, 1], [1, 1, 1], [1, 1, 1], [1, 1, 1], [1, 1, 1], [1, 1, 1]];
    node TwinkleEffect twinkle { mode whiteness; connect white; }
    node Threshold tv_off { level 0.05; below_for 30s; above_for 2s; connect pixels; }
    node Crossfade look {
        seconds 2;
        connect picture input0;
        connect twinkle input1;
        connect tv_off selector;
    }
    node ConsoleSink sink { fps 1; connect look; }
}
"""
    )
    tv_off = plan.nodes["tv_off"]
    assert isinstance(tv_off, ThresholdNode)
    assert (tv_off._level, tv_off._below_for, tv_off._above_for) == pytest.approx((0.05, 30.0, 2.0))
    assert [(e.target, e.target_port) for e in plan.adjacency["tv_off"]] == [("look", "selector")]


def test_level_is_required_and_bounded() -> None:
    with pytest.raises(ValueError):
        ThresholdNode.Config(id="th")  # type: ignore[call-arg]
    with pytest.raises(ValueError):
        ThresholdNode.Config(id="th", level=1.5)
