from __future__ import annotations

import math

import numpy as np
import pytest

from rasl.color import (
    ColorPayload,
    HsbkColorPayload,
    HslColorPayload,
    OklabColorPayload,
    OklchColorPayload,
    RgbColorPayload,
)
from rasl.graph.node import TickContext
from rasl.nodes.effects.smooth import SmoothNode
from rasl.signal import BoolPayload, Frame, MatrixPayload


def _frame(payload) -> Frame:
    return Frame(topic="test", timestamp=0.0, payload=payload)


def _tick(dt: float) -> TickContext:
    return TickContext(tick=0, t=0.0, dt=dt, wall_time=0.0)


@pytest.mark.asyncio
async def test_smooth_passes_through_first_frame() -> None:
    node = SmoothNode(SmoothNode.Config(id="smooth"))
    payload = MatrixPayload(np.array([[0.25], [0.75]], dtype=np.float32))

    node.inputs.input._write(_frame(payload))
    await node.pull(_tick(0.0))

    out = node.outputs.output._publish()
    assert out is not None
    np.testing.assert_allclose(out.payload.data, payload.data)


@pytest.mark.asyncio
async def test_smooth_applies_exponential_average() -> None:
    node = SmoothNode(
        SmoothNode.Config(
            id="smooth",
            smooth_period="100ms",
            bypass_epsilon=0.0,
        )
    )

    base = MatrixPayload(np.array([[0.0]], dtype=np.float32))
    node.inputs.input._write(_frame(base))
    await node.pull(_tick(0.0))
    _ = node.outputs.output._publish()

    target = MatrixPayload(np.array([[1.0]], dtype=np.float32))
    node.inputs.input._write(_frame(target))
    dt = 0.05  # 50 ms
    await node.pull(_tick(dt))

    out = node.outputs.output._publish()
    assert out is not None

    tau = 0.1  # seconds
    alpha = 1.0 - math.exp(-dt / tau)
    expected = np.array([[alpha]], dtype=np.float32)
    np.testing.assert_allclose(out.payload.data, expected, atol=1e-6)


@pytest.mark.asyncio
async def test_smooth_slew_period_limits_how_fast_a_value_moves() -> None:
    # A full-scale change may take no less than 2 s: 0.1 s allows a move of 0.05
    node = SmoothNode(SmoothNode.Config(id="smooth", smooth_period="0ms", slew_period="2s"))

    start = MatrixPayload(np.array([[0.0]], dtype=np.float32))
    node.inputs.input._write(_frame(start))
    await node.pull(_tick(0.0))
    _ = node.outputs.output._publish()

    jump = MatrixPayload(np.array([[1.0]], dtype=np.float32))
    node.inputs.input._write(_frame(jump))
    await node.pull(_tick(0.1))

    out = node.outputs.output._publish()
    assert out is not None
    np.testing.assert_allclose(out.payload.data, np.array([[0.05]], dtype=np.float32), atol=1e-6)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "steps",
    [
        [1 / 20] * 20,
        [1 / 30] * 30,
        [1 / 30, 1 / 60, 1 / 60, 1 / 30] * 10,  # shared by a 30 Hz and a 20 Hz sink
        [1.0],
    ],
)
async def test_smooth_slew_does_not_depend_on_the_pull_rate(steps: list[float]) -> None:
    node = SmoothNode(SmoothNode.Config(id="smooth", smooth_period="0ms", slew_period="4s"))

    node.inputs.input._write(_frame(MatrixPayload(np.array([[0.0]], dtype=np.float32))))
    await node.pull(_tick(0.0))
    _ = node.outputs.output._publish()

    node.inputs.input._write(_frame(MatrixPayload(np.array([[1.0]], dtype=np.float32))))
    out = None
    for dt in steps:
        await node.pull(_tick(dt))
        out = node.outputs.output._publish()

    # One second into a four-second full-scale fade, however it was stepped
    assert out is not None
    np.testing.assert_allclose(out.payload.data, np.array([[0.25]], dtype=np.float32), atol=1e-5)


@pytest.mark.asyncio
@pytest.mark.parametrize("steps", [[1 / 20] * 20, [1 / 30, 1 / 60, 1 / 60, 1 / 30] * 10, [1.0]])
async def test_smooth_period_does_not_depend_on_the_pull_rate(steps: list[float]) -> None:
    node = SmoothNode(SmoothNode.Config(id="smooth", smooth_period="500ms"))

    node.inputs.input._write(_frame(MatrixPayload(np.array([[0.0]], dtype=np.float32))))
    await node.pull(_tick(0.0))
    _ = node.outputs.output._publish()

    node.inputs.input._write(_frame(MatrixPayload(np.array([[1.0]], dtype=np.float32))))
    out = None
    for dt in steps:
        await node.pull(_tick(dt))
        out = node.outputs.output._publish()

    assert out is not None
    np.testing.assert_allclose(out.payload.data, [[1 - np.exp(-2.0)]], atol=1e-5)


@pytest.mark.parametrize(
    ("field", "value", "message"),
    [
        ("slew_period", "-1s", "a duration cannot be negative"),
        ("smooth_period", 30, "a duration needs a unit, such as 30ms or 30s"),
        ("smooth_period", "30hz", "a duration takes a time, such as 50ms or 2s, not a frequency"),
    ],
)
def test_smooth_periods_are_durations(field: str, value, message: str) -> None:
    with pytest.raises(ValueError, match=message) as caught:
        SmoothNode.Config(id="smooth", **{field: value})
    assert field in str(caught.value)


@pytest.mark.asyncio
async def test_smooth_reset_bypasses_accumulator() -> None:
    node = SmoothNode(SmoothNode.Config(id="smooth", smooth_period="200ms"))

    start = MatrixPayload(np.array([[0.0]], dtype=np.float32))
    node.inputs.input._write(_frame(start))
    await node.pull(_tick(0.0))
    _ = node.outputs.output._publish()

    mid = MatrixPayload(np.array([[0.5]], dtype=np.float32))
    node.inputs.input._write(_frame(mid))
    await node.pull(_tick(0.05))
    _ = node.outputs.output._publish()

    reset_payload = BoolPayload(np.array([[1.0]], dtype=np.float32))
    target = MatrixPayload(np.array([[0.9]], dtype=np.float32))
    node.inputs.input._write(_frame(target))
    node.inputs.reset._write(_frame(reset_payload))
    await node.pull(_tick(0.05))

    out = node.outputs.output._publish()
    assert out is not None
    np.testing.assert_allclose(out.payload.data, target.data)


@pytest.mark.asyncio
async def test_smooth_preserves_color_payload_type() -> None:
    node = SmoothNode(SmoothNode.Config(id="smooth", smooth_period="50ms"))
    first = ColorPayload(np.array([[0.1, 0.2, 0.3]], dtype=np.float32), model="srgb")

    node.inputs.input._write(_frame(first))
    await node.pull(_tick(0.0))
    _ = node.outputs.output._publish()

    second = ColorPayload(np.array([[0.3, 0.4, 0.5]], dtype=np.float32), model="srgb")
    node.inputs.input._write(_frame(second))
    await node.pull(_tick(0.05))

    out = node.outputs.output._publish()
    assert out is not None
    assert isinstance(out.payload, ColorPayload)
    assert out.payload.model == "srgb"


def _at(payload, timestamp: float) -> Frame:
    return Frame(topic="test", timestamp=timestamp, payload=payload)


def _col(*values: float) -> MatrixPayload:
    return MatrixPayload(np.asarray(values, dtype=np.float32).reshape(-1, 1))


async def _step(node: SmoothNode, data, dt: float, *, timestamp: float = 0.0, rate=None) -> np.ndarray:
    node.inputs.input._write(_at(data, timestamp))
    if rate is not None:
        node.inputs.rate._write(_frame(rate))
    await node.pull(_tick(dt))
    out = node.outputs.output._publish()
    assert out is not None
    return np.asarray(out.payload, dtype=np.float32)


class TestRate:
    """The ``rate`` input: an extra follow rate per second, added to 1 / smooth_period."""

    async def test_a_single_rate_adds_to_one_over_the_period_for_every_value(self) -> None:
        node = SmoothNode(SmoothNode.Config(id="s", smooth_period="1s"))
        await _step(node, _col(0.0, 0.0, 0.0), 0.0)
        out = await _step(node, _col(1.0, 0.5, -1.0), 0.02, rate=_col(40.0))
        alpha = 1.0 - math.exp(-0.02 * (1.0 + 40.0))
        np.testing.assert_allclose(out[:, 0], [alpha, 0.5 * alpha, -alpha], rtol=1e-5)

    async def test_one_rate_per_value_applies_per_value(self) -> None:
        node = SmoothNode(SmoothNode.Config(id="s", smooth_period="500ms"))
        await _step(node, _col(0.0, 0.0, 0.0), 0.0)
        out = await _step(node, _col(1.0, 1.0, 1.0), 0.1, rate=_col(0.0, 8.0, 18.0))
        expected = [1.0 - math.exp(-0.1 * (2.0 + r)) for r in (0.0, 8.0, 18.0)]
        np.testing.assert_allclose(out[:, 0], expected, rtol=1e-5)

    @pytest.mark.parametrize("bad", [math.nan, -5.0])
    async def test_a_nan_or_negative_rate_reads_as_zero(self, bad: float) -> None:
        node = SmoothNode(SmoothNode.Config(id="s", smooth_period="100ms"))
        await _step(node, _col(0.0, 0.0), 0.0)
        out = await _step(node, _col(1.0, 1.0), 0.05, rate=_col(bad, 10.0))
        np.testing.assert_allclose(
            out[:, 0], [1.0 - math.exp(-0.5), 1.0 - math.exp(-0.05 * 20.0)], rtol=1e-5
        )

    async def test_with_no_rate_frame_the_rate_is_zero(self) -> None:
        node = SmoothNode(SmoothNode.Config(id="s", smooth_period="100ms"))
        await _step(node, _col(0.0), 0.0)
        out = await _step(node, _col(1.0), 0.05)
        np.testing.assert_allclose(out, [[1.0 - math.exp(-0.5)]], rtol=1e-5)

    async def test_a_rate_of_another_size_fails_the_pull(self) -> None:
        node = SmoothNode(SmoothNode.Config(id="s"))
        await _step(node, _col(0.0, 0.0, 0.0), 0.0)
        node.inputs.input._write(_frame(_col(1.0, 1.0, 1.0)))
        node.inputs.rate._write(_frame(_col(1.0, 2.0)))
        with pytest.raises(ValueError, match="rate has 2 values"):
            await node.pull(_tick(0.02))

    def test_rate_is_a_feedback_port_and_the_others_are_not(self) -> None:
        inputs = SmoothNode.inputs
        assert inputs.rate.spec.feedback
        assert not inputs.input.spec.feedback and not inputs.reset.spec.feedback


class TestStepsFrame:
    """``steps frame``: the output moves only when the input frame is new."""

    async def test_the_output_moves_only_on_a_new_frame_by_the_time_since_the_last(self) -> None:
        node = SmoothNode(SmoothNode.Config(id="s", smooth_period="100ms", steps="frame"))
        np.testing.assert_allclose(await _step(node, _col(0.0), 0.0, timestamp=0.0), [[0.0]])
        # The same frame re-read: the state is held, whatever the tick time
        first = node.outputs.output
        node.inputs.input._write(_at(_col(1.0), 0.0))
        await node.pull(_tick(0.02))
        held = first._publish()
        assert held is not None and held.timestamp == 0.0
        np.testing.assert_allclose(np.asarray(held.payload), [[0.0]])
        # A new frame: one step by the 0.02 + 0.03 s since the last new one
        out = await _step(node, _col(1.0), 0.03, timestamp=0.05)
        np.testing.assert_allclose(out, [[1.0 - math.exp(-0.5)]], rtol=1e-5)

    async def test_a_held_pull_writes_the_state_with_the_input_frames_timestamp(self) -> None:
        node = SmoothNode(SmoothNode.Config(id="s", smooth_period="100ms", steps="frame"))
        await _step(node, _col(0.0), 0.0, timestamp=1.0)
        moved = await _step(node, _col(1.0), 0.05, timestamp=1.05)
        node.inputs.input._write(_at(_col(1.0), 1.05))
        await node.pull(_tick(0.01))
        out = node.outputs.output._publish()
        assert out is not None and out.timestamp == 1.05
        np.testing.assert_array_equal(np.asarray(out.payload), moved)

    async def test_the_first_frame_and_a_change_of_shape_pass_through(self) -> None:
        node = SmoothNode(SmoothNode.Config(id="s", smooth_period="1s", steps="frame"))
        np.testing.assert_allclose(await _step(node, _col(0.3), 0.5, timestamp=0.0), [[0.3]])
        out = await _step(node, _col(0.9, 0.1), 0.5, timestamp=0.5)
        np.testing.assert_allclose(out[:, 0], [0.9, 0.1])

    async def test_reset_still_takes_the_input(self) -> None:
        node = SmoothNode(SmoothNode.Config(id="s", smooth_period="1s", steps="frame"))
        await _step(node, _col(0.0), 0.0, timestamp=0.0)
        node.inputs.input._write(_at(_col(0.8), 0.1))
        node.inputs.reset._write(_frame(BoolPayload(np.array([[1.0]], dtype=np.float32))))
        await node.pull(_tick(0.1))
        out = node.outputs.output._publish()
        assert out is not None
        np.testing.assert_allclose(np.asarray(out.payload), [[0.8]])

    async def test_slew_limits_a_frame_step_by_its_elapsed_time(self) -> None:
        node = SmoothNode(SmoothNode.Config(id="s", smooth_period="0ms", slew_period="2s", steps="frame"))
        await _step(node, _col(0.0), 0.0, timestamp=0.0)
        await _step(node, _col(1.0), 0.05, timestamp=0.0)  # held: no move, time counts
        out = await _step(node, _col(1.0), 0.05, timestamp=0.1)
        np.testing.assert_allclose(out, [[0.05]], atol=1e-6)  # 0.1 s of a 2 s full-scale slew


@pytest.mark.parametrize("steps", ["tick", "frame"])
async def test_a_single_rate_keeps_a_column_that_sums_to_one_summing_to_one(steps: str) -> None:
    """One share per step: the output is a weighted average of past inputs."""
    rng = np.random.default_rng(3)
    node = SmoothNode(SmoothNode.Config(id="s", smooth_period="1s", steps=steps))

    def picture() -> MatrixPayload:
        data = rng.random((362, 7), dtype=np.float32)
        data[:, 0] /= data[:, 0].sum()
        return MatrixPayload(data)

    for n in range(40):
        rate = _col(float(rng.uniform(0.0, 60.0)))
        out = await _step(node, picture(), 0.0 if n == 0 else 1 / 60, timestamp=n / 40, rate=rate)
        assert out.shape == (362, 7)
        assert float(out[:, 0].astype(np.float64).sum()) == pytest.approx(1.0, abs=1e-5)


async def test_the_output_keeps_a_subclass_payload_type() -> None:
    class Table(MatrixPayload):
        pass

    node = SmoothNode(SmoothNode.Config(id="s", smooth_period="100ms", steps="frame"))
    await _step(node, Table(np.zeros((2, 1), dtype=np.float32)), 0.0, timestamp=0.0)
    node.inputs.input._write(_at(Table(np.ones((2, 1), dtype=np.float32)), 0.1))
    node.inputs.rate._write(_frame(_col(3.0)))
    await node.pull(_tick(0.1))
    out = node.outputs.output._publish()
    assert out is not None and type(out.payload) is Table


RATE_PLAN = """\
graph {{
    node Waveform x {{ output_channels 1; }}
    node Waveform source {{ output_channels 4; }}
    node Smooth soft {{ smooth_period {period}; connect source input;{rate} }}
}}
"""


def _rate_warnings(period: str, rate: str = " connect x rate;") -> list:
    import rasl.nodes  # noqa: F401
    from rasl.config.build import parse_config
    from rasl.graph.node import ensure_nodes_loaded

    ensure_nodes_loaded()
    plan = parse_config(RATE_PLAN.format(period=period, rate=rate))
    return SmoothNode.plan_warnings(plan, ["soft"])


def test_rate_connected_with_smooth_period_0_is_warned() -> None:
    """J18: a warning, not a refusal (a 'no smoothing' setting is legitimate)."""
    # Mutation probe: inverting the period test warns at 50ms and not at 0ms
    [warning] = _rate_warnings("0ms")
    assert (warning.node_id, warning.code) == ("soft", "rasl/smooth-rate-unused")
    assert warning.message == (
        "'soft' has rate connected but smooth_period 0: smoothing is off, so rate does nothing; "
        "give smooth_period a time above 0 for rate to add to 1 / smooth_period"
    )


def test_rate_with_a_smooth_period_or_no_rate_is_not_warned() -> None:
    assert _rate_warnings("50ms") == []
    assert _rate_warnings("0ms", rate="") == []


# A hue column eases the short way round the wheel (rasl.color.difference), in the frame's own
# model: OKLCH column 2, HSL and HSBK column 0. Hue 0.95 easing to 0.05 crosses 0.
HUE_CASES = [
    pytest.param(OklchColorPayload, [0.7, 0.1, 0.95], [0.7, 0.1, 0.05], 2, id="oklch"),
    pytest.param(HslColorPayload, [0.95, 0.8, 0.5], [0.05, 0.8, 0.5], 0, id="hsl"),
    pytest.param(HsbkColorPayload, [0.95, 1.0, 1.0, 0.5], [0.05, 1.0, 1.0, 0.5], 0, id="hsbk"),
]


async def _hues(node: SmoothNode, kind, start, end, column: int, dt: float, pulls: int) -> list[float]:
    """The hue in ``column`` after each of ``pulls`` pulls of ``dt`` towards ``end``, from ``start``."""
    node.inputs.input._write(_frame(kind(np.array([start], dtype=np.float32))))
    await node.pull(_tick(0.0))
    node.outputs.output._publish()
    hues = []
    for _ in range(pulls):
        node.inputs.input._write(_frame(kind(np.array([end], dtype=np.float32))))
        await node.pull(_tick(dt))
        out = node.outputs.output._publish()
        assert out is not None and type(out.payload) is kind
        hues.append(float(out.payload.data[0, column]))
    return hues


@pytest.mark.asyncio
@pytest.mark.parametrize(("kind", "start", "end", "column"), HUE_CASES)
async def test_a_hue_eases_the_short_way_through_0(kind, start, end, column: int) -> None:
    node = SmoothNode(SmoothNode.Config(id="smooth", smooth_period="1s"))
    hues = await _hues(node, kind, start, end, column, dt=0.1, pulls=10)
    for hue in hues:
        assert 0.0 <= hue < 1.0
        assert hue >= 0.95 or hue <= 0.05  # never near 0.5: it went through 0
    # After one smooth_period: 0.95 + (1 - 1/e) * 0.1, back on the wheel
    assert hues[-1] == pytest.approx((0.95 + (1 - math.exp(-1)) * 0.1) % 1.0, abs=1e-5)


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", [RgbColorPayload, OklabColorPayload])
async def test_columns_that_are_not_hues_ease_straight(kind) -> None:
    node = SmoothNode(SmoothNode.Config(id="smooth", smooth_period="1s"))
    start, end = [0.95, 0.0, 0.05], [0.05, 0.0, 0.95]
    node.inputs.input._write(_frame(kind(np.array([start], dtype=np.float32))))
    await node.pull(_tick(0.0))
    node.inputs.input._write(_frame(kind(np.array([end], dtype=np.float32))))
    await node.pull(_tick(1.0))
    out = node.outputs.output._publish()
    k = 1 - math.exp(-1)
    np.testing.assert_allclose(out.payload.data, [[0.95 - k * 0.9, 0.0, 0.05 + k * 0.9]], atol=1e-5)


@pytest.mark.asyncio
async def test_a_slew_limited_hue_crosses_0_the_short_way_at_the_slew_rate() -> None:
    # Smoothing off, slew 1 s: at most 0.01 of a turn per 10 ms pull
    node = SmoothNode(SmoothNode.Config(id="smooth", smooth_period="0ms", slew_period="1s"))
    hues = await _hues(node, HslColorPayload, [0.98, 1.0, 0.5], [0.02, 1.0, 0.5], 0, dt=0.01, pulls=5)
    np.testing.assert_allclose(hues, [0.99, 0.0, 0.01, 0.02, 0.02], atol=1e-5)


@pytest.mark.asyncio
async def test_a_frame_of_another_model_restarts_the_state() -> None:
    node = SmoothNode(SmoothNode.Config(id="smooth", smooth_period="1s"))
    node.inputs.input._write(_frame(OklabColorPayload(np.array([[0.5, 0.1, -0.1]], dtype=np.float32))))
    await node.pull(_tick(0.0))
    hsl = HslColorPayload(np.array([[0.3, 0.6, 0.4]], dtype=np.float32))
    node.inputs.input._write(_frame(hsl))
    await node.pull(_tick(0.1))
    out = node.outputs.output._publish()
    assert type(out.payload) is HslColorPayload
    np.testing.assert_array_equal(out.payload.data, hsl.data)  # passed through: not mixed with OKLab
    # and a plain matrix after it counts as no model: it restarts the state too
    plain = MatrixPayload(np.array([[0.9, 0.9, 0.9]], dtype=np.float32))
    node.inputs.input._write(_frame(plain))
    await node.pull(_tick(0.1))
    np.testing.assert_array_equal(node.outputs.output._publish().payload.data, plain.data)


async def test_with_steps_tick_an_output_that_moves_between_input_frames_reads_as_new_downstream() -> None:
    """A node that reads only new stamps (HueHistogram) sees every step of a tick-eased output, not only the first."""
    from rasl.color import RgbColorPayload
    from rasl.nodes.color.hue_histogram import HueHistogramNode

    smooth = SmoothNode(SmoothNode.Config(id="s", smooth_period="200ms", steps="tick"))
    histogram = HueHistogramNode(HueHistogramNode.Config(id="h"))
    red, blue = (RgbColorPayload(np.tile(np.float32(c), (4, 1))) for c in ([1, 0, 0], [0, 0, 1]))
    stamps, tables = [], []
    for n in range(40):  # 40 Hz; the blue picture is written once, at the second tick
        smooth.inputs.input._write(_at(red if n == 0 else blue, 0.0 if n == 0 else 0.025))
        tick = TickContext(tick=n, t=n * 0.025, dt=0.025 if n else 0.0, wall_time=100.0 + n * 0.025)
        await smooth.pull(tick)
        out = smooth.outputs.output._publish()
        assert out is not None
        stamps.append(out.timestamp)
        histogram.inputs.input._write(out)
        await histogram.pull(tick)
        table = histogram.outputs.out._publish()
        assert table is not None
        tables.append(np.asarray(table.payload).tobytes())
    assert stamps[:2] == [0.0, 0.025]  # a new input frame's own stamp
    assert stamps[2:] == [100.0 + n * 0.025 for n in range(2, 40)]  # moved on its own: the tick's time
    assert len(set(tables)) >= 30  # the histogram follows the fade


async def test_an_output_that_holds_keeps_its_stamp() -> None:
    for steps in ("tick", "frame"):
        node = SmoothNode(SmoothNode.Config(id="s", smooth_period="200ms", steps=steps))
        stamps = []
        for n in range(3):
            node.inputs.input._write(_at(_col(0.5), 7.0))  # one frame, nothing to move towards
            await node.pull(TickContext(tick=n, t=n * 0.025, dt=0.025, wall_time=100.0 + n))
            out = node.outputs.output._publish()
            assert out is not None
            stamps.append(out.timestamp)
        assert stamps == [7.0, 7.0, 7.0]
