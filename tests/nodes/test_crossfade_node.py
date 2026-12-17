from __future__ import annotations

import numpy as np
import pytest

from rasl.color import (
    ColorPayload,
    HslColorPayload,
    OklabColorPayload,
    RgbColorPayload,
    color_rows,
)
from rasl.config.build import parse_config
from rasl.graph.node import TickContext
from rasl.nodes.effects.crossfade import CrossfadeNode
from rasl.runtime import Runtime
from rasl.signal import BoolPayload, Frame
from tests.runtime.ticking import ticking


def _tick(*, tick: int = 0, t: float = 0.0, dt: float = 0.0, wall_time: float = 0.0) -> TickContext:
    return TickContext(tick=tick, t=t, dt=dt, wall_time=wall_time)


def _frame(payload) -> Frame:
    return Frame(topic="test", timestamp=0.0, payload=payload)


@pytest.mark.asyncio
async def test_crossfade_initial_false_outputs_input0() -> None:
    node = CrossfadeNode(CrossfadeNode.Config(id="x", seconds=1.0))

    c0 = ColorPayload(np.array([[0.1, 0.2, 0.3]], dtype=np.float32), model="hsl")
    c1 = ColorPayload(np.array([[0.9, 0.8, 0.7]], dtype=np.float32), model="hsl")

    node.inputs.input0._write(_frame(c0))
    node.inputs.input1._write(_frame(c1))
    node.inputs.selector._write(_frame(BoolPayload(np.array([[0]], dtype=np.float32))))

    await node.pull(_tick(dt=0.1))

    out = node.outputs.out._publish()
    assert out is not None
    assert isinstance(out.payload, ColorPayload)
    assert out.payload.model == "hsl"
    np.testing.assert_allclose(np.asarray(out.payload), np.asarray(c0))


@pytest.mark.asyncio
async def test_crossfade_initial_true_outputs_input1() -> None:
    node = CrossfadeNode(CrossfadeNode.Config(id="x", seconds=1.0))

    c0 = ColorPayload(np.array([[0.1, 0.2, 0.3]], dtype=np.float32), model="hsl")
    c1 = ColorPayload(np.array([[0.9, 0.8, 0.7]], dtype=np.float32), model="hsl")

    node.inputs.input0._write(_frame(c0))
    node.inputs.input1._write(_frame(c1))
    node.inputs.selector._write(_frame(BoolPayload(np.array([[1]], dtype=np.float32))))

    await node.pull(_tick(dt=0.1))

    out = node.outputs.out._publish()
    assert out is not None
    assert isinstance(out.payload, ColorPayload)
    assert out.payload.model == "hsl"
    np.testing.assert_allclose(np.asarray(out.payload), np.asarray(c1))


@pytest.mark.asyncio
async def test_crossfade_progresses_over_seconds() -> None:
    node = CrossfadeNode(CrossfadeNode.Config(id="x", seconds=1.0))

    c0 = ColorPayload(np.array([[0.0, 0.0, 0.0]], dtype=np.float32), model="hsl")
    c1 = ColorPayload(np.array([[0.5, 1.0, 1.0]], dtype=np.float32), model="hsl")

    node.inputs.input0._write(_frame(c0))
    node.inputs.input1._write(_frame(c1))

    # Start at false
    node.inputs.selector._write(_frame(BoolPayload(np.array([[0]], dtype=np.float32))))
    await node.pull(_tick(dt=0.1))
    node.outputs.out._publish()

    # Switch true: after 0.5s we should be halfway
    node.inputs.selector._write(_frame(BoolPayload(np.array([[1]], dtype=np.float32))))
    await node.pull(_tick(dt=0.5))
    out = node.outputs.out._publish()
    assert out is not None
    np.testing.assert_allclose(np.asarray(out.payload), np.array([[0.75, 0.5, 0.5]], dtype=np.float32))

    # Another 0.5s should reach fully true
    await node.pull(_tick(dt=0.5))
    out = node.outputs.out._publish()
    assert out is not None
    np.testing.assert_allclose(np.asarray(out.payload), np.asarray(c1))


@pytest.mark.asyncio
async def test_crossfade_seconds_zero_is_instant() -> None:
    node = CrossfadeNode(CrossfadeNode.Config(id="x", seconds=0.0))

    c0 = ColorPayload(np.array([[0.2, 0.2, 0.2]], dtype=np.float32), model="hsl")
    c1 = ColorPayload(np.array([[0.8, 0.8, 0.8]], dtype=np.float32), model="hsl")

    node.inputs.input0._write(_frame(c0))
    node.inputs.input1._write(_frame(c1))

    node.inputs.selector._write(_frame(BoolPayload(np.array([[0]], dtype=np.float32))))
    await node.pull(_tick(dt=0.1))
    node.outputs.out._publish()

    node.inputs.selector._write(_frame(BoolPayload(np.array([[1]], dtype=np.float32))))
    await node.pull(_tick(dt=0.0001))

    out = node.outputs.out._publish()
    assert out is not None
    np.testing.assert_allclose(np.asarray(out.payload), np.asarray(c1))


@pytest.mark.asyncio
async def test_crossfade_hue_wrap_shortest_path() -> None:
    node = CrossfadeNode(CrossfadeNode.Config(id="x", seconds=1.0))

    # Hue should travel shortest path: 0.1 -> 0.9 goes "backwards" across wrap.
    c0 = ColorPayload(np.array([[0.1, 0.5, 0.5]], dtype=np.float32), model="hsl")
    c1 = ColorPayload(np.array([[0.9, 0.5, 0.5]], dtype=np.float32), model="hsl")

    node.inputs.input0._write(_frame(c0))
    node.inputs.input1._write(_frame(c1))

    node.inputs.selector._write(_frame(BoolPayload(np.array([[0]], dtype=np.float32))))
    await node.pull(_tick(dt=0.0))
    node.outputs.out._publish()

    # Halfway (mix=0.5) should wrap to 0.0, not 0.5.
    node.inputs.selector._write(_frame(BoolPayload(np.array([[1]], dtype=np.float32))))
    await node.pull(_tick(dt=0.5))

    out = node.outputs.out._publish()
    assert out is not None
    arr = np.asarray(out.payload)
    # Hue can land at 1.0 instead of 0.0 due to float modulo when the value is a tiny negative.
    hue = float(arr.reshape(-1)[0])
    assert min(abs(hue - 0.0), abs(hue - 1.0)) <= 1e-6
    np.testing.assert_allclose(arr[:, 1:], np.array([[0.5, 0.5]], dtype=np.float32), atol=1e-6)


@pytest.mark.asyncio
async def test_crossfade_count_mismatch_is_error() -> None:
    node = CrossfadeNode(CrossfadeNode.Config(id="x", seconds=0.0))

    c0 = ColorPayload(np.array([[0.1, 0.2, 0.3]], dtype=np.float32), model="hsl")
    c1 = ColorPayload(np.array([[0.9, 0.8, 0.7], [0.8, 0.7, 0.6]], dtype=np.float32), model="hsl")

    node.inputs.input0._write(_frame(c0))
    node.inputs.input1._write(_frame(c1))
    node.inputs.selector._write(_frame(BoolPayload(np.array([[1]], dtype=np.float32))))

    with pytest.raises(ValueError, match="matching count"):
        await node.pull(_tick(dt=0.1))


async def _halfway(c0, c1, *, at: float = 0.5) -> Frame:
    """Crossfade's output ``at`` of the way from ``c0`` to ``c1`` (a 1 s fade)."""
    node = CrossfadeNode(CrossfadeNode.Config(id="x", seconds=1.0))
    node.inputs.input0._write(_frame(c0))
    node.inputs.input1._write(_frame(c1))
    node.inputs.selector._write(_frame(BoolPayload(np.array([[0]], dtype=np.float32))))
    await node.pull(_tick(dt=0.0))
    node.outputs.out._publish()
    node.inputs.selector._write(_frame(BoolPayload(np.array([[1]], dtype=np.float32))))
    await node.pull(_tick(dt=at))
    out = node.outputs.out._publish()
    assert out is not None
    return out


@pytest.mark.asyncio
async def test_rgb_inputs_blend_in_srgb_and_stay_rgb() -> None:
    a = np.array([[1.0, 0.0, 0.2], [0.0, 0.5, 1.0]], dtype=np.float32)
    b = np.array([[0.0, 1.0, 0.6], [1.0, 0.5, 0.0]], dtype=np.float32)
    out = await _halfway(RgbColorPayload(a), RgbColorPayload(b))
    assert type(out.payload) is RgbColorPayload
    np.testing.assert_allclose(out.payload.data, (a + b) / 2, atol=1e-6)  # the sRGB mean, not an HSL one


@pytest.mark.asyncio
async def test_hsl_hues_095_and_005_meet_at_0_and_stay_hsl() -> None:
    out = await _halfway(
        HslColorPayload(np.array([[0.95, 0.8, 0.5]], dtype=np.float32)),
        HslColorPayload(np.array([[0.05, 0.4, 0.3]], dtype=np.float32)),
    )
    assert type(out.payload) is HslColorPayload
    hue = float(out.payload.data[0, 0])
    assert 0.0 <= hue < 1.0 and min(hue, 1.0 - hue) <= 1e-6
    np.testing.assert_allclose(out.payload.data[:, 1:], [[0.6, 0.4]], atol=1e-6)


@pytest.mark.asyncio
async def test_oklab_input0_takes_srgb_input1_converted_and_ends_at_it_in_oklab() -> None:
    lab = OklabColorPayload(np.array([[0.4, 0.1, -0.05]], dtype=np.float32))
    rgb = RgbColorPayload(np.array([[0.2, 0.9, 0.3]], dtype=np.float32))
    out = await _halfway(lab, rgb, at=1.0)
    assert type(out.payload) is OklabColorPayload
    np.testing.assert_allclose(out.payload.data, color_rows(rgb, OklabColorPayload), atol=1e-6)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("model", "expected"),
    [
        ("hsl", HslColorPayload),
        ("oklab", OklabColorPayload),
        ("rgb", RgbColorPayload),
        ("plain", RgbColorPayload),
    ],
)
async def test_in_a_graph_the_built_output_type_is_the_type_it_writes(model: str, expected: type) -> None:
    a = (
        "node literal a matrix [[1, 0.5, 0], [0.2, 0.2, 0.9]];"
        if model == "plain"
        else f"node Color a {model} {{ connect warm; }}"
    )
    config = f"""
graph {{
    node literal warm color:srgb [[1, 0.5, 0], [0.2, 0.2, 0.9]];
    node literal cool color:srgb [[0, 0.5, 1], [0.9, 0.1, 0.1]];
    {a}
    node Color b {model if model != "plain" else "oklab"} {{ connect cool; }}
    node literal sel matrix [[1]];
    node Crossfade fade {{ seconds 1; connect a input0; connect b input1; connect sel selector; }}
    node ConsoleSink out {{ fps 10; connect fade; }}
}}
"""
    runtime = Runtime(parse_config(config))
    async with ticking(runtime) as ticker:
        await ticker.tick(0.0)
        await ticker.tick(0.1)
    written = runtime.executor.latest[("fade", "out")]
    assert runtime.plan.output_types[("fade", "out")] is expected
    assert type(written.payload) is expected


def test_family_room_feeds_the_srgb_crossfade_to_its_sinks_with_no_color_node() -> None:
    """Both twinkles are in brightness mode, so the crossfade is sRGB and goes to the sinks as it is."""
    from pathlib import Path

    from rasl.config import load_config

    plan = load_config(Path(__file__).resolve().parents[2] / "family_room.conf")
    assert plan.output_types[("minute_crossfade", "out")] is RgbColorPayload
    assert {e.target for e in plan.adjacency["minute_crossfade"]} == {"console", "leds"}
