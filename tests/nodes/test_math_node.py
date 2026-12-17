"""MathNode, pulled as the runtime pulls it."""

from __future__ import annotations

import numpy as np
import pytest

from rasl.color import ColorPayload, HslColorPayload, OklabColorPayload, RgbColorPayload
from rasl.config.build import parse_config
from rasl.config.document import ConfigError
from rasl.graph import CycleWarning, InputSize
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, PortGroup
from rasl.nodes.effects.math import MathNode
from rasl.runtime import Runtime
from rasl.signal import Frame, MatrixPayload
from tests.runtime.ticking import ticking

TICK = TickContext(tick=0, t=0.0, dt=0.0, wall_time=0.0)


def _frame(payload) -> Frame:
    return Frame(topic="test", timestamp=0.0, payload=payload)


def _matrix(values) -> Frame:
    return _frame(MatrixPayload(np.asarray(values, dtype=np.float32)))


async def _math(a=None, b=None, **config) -> np.ndarray | None:
    node = MathNode(MathNode.Config(id="m", **config))
    node.inputs.a._write(None if a is None else _matrix(a))
    node.inputs.b._write(None if b is None else _matrix(b))
    await node.pull(TICK)
    out = node.outputs.out._publish()
    node.inputs.a._clear()
    node.inputs.b._clear()
    return None if out is None else np.asarray(out.payload)


class TestMathNodePull:
    async def test_two_inputs_of_one_shape(self) -> None:
        out = await _math([[0.2], [0.4]], [[0.5], [0.5]], operation="multiply")
        np.testing.assert_allclose(out, [[0.1], [0.2]], atol=1e-6)

    async def test_a_constant_stands_in_for_a_missing_input(self) -> None:
        out = await _math([[0.2, 0.4], [0.6, 0.8]], operation="multiply", constant_b=0.5)
        np.testing.assert_allclose(out, [[0.1, 0.2], [0.3, 0.4]], atol=1e-6)

    async def test_one_column_is_applied_to_every_column(self) -> None:
        out = await _math([[0.2, 0.4, 0.6], [1.0, 1.0, 1.0]], [[0.5], [0.1]], operation="multiply")
        np.testing.assert_allclose(out, [[0.1, 0.2, 0.3], [0.1, 0.1, 0.1]], atol=1e-6)

    async def test_one_value_scales_every_row_and_column(self) -> None:
        # A light string (N x 3) times a 1 x 1 level, as Palette's brightness dims the lights
        lights = np.random.default_rng(0).random((530, 3), dtype=np.float32)
        out = await _math(lights, [[0.25]], operation="multiply")
        np.testing.assert_allclose(out, lights * 0.25, atol=1e-6)
        sizes = MathNode(MathNode.Config(id="m")).output_counts(
            {"a": InputSize(530, 3), "b": InputSize(1, 1)}
        )
        assert sizes == {"out": InputSize(530, 3)}

    async def test_a_shorter_input_repeats_to_fill_the_longer(self) -> None:
        out = await _math([[0.1], [0.2], [0.3], [0.4]], [[1.0], [0.5]], operation="multiply")
        np.testing.assert_allclose(out, [[0.1], [0.1], [0.3], [0.2]], atol=1e-6)

    async def test_the_result_is_clamped_unless_told_otherwise(self) -> None:
        assert (await _math([[0.8]], [[0.7]], operation="add")).item() == pytest.approx(1.0)
        assert (await _math([[0.8]], [[0.7]], operation="add", clamp=False)).item() == pytest.approx(1.5)

    async def test_no_input_writes_nothing(self) -> None:
        assert await _math(operation="add", constant_b=0.5) is None

    async def test_a_reload_takes_every_setting_in_place(self) -> None:
        node = MathNode(MathNode.Config(id="m", operation="multiply", constant_b=1.0, clamp=False))
        node.inputs.a._write(_matrix([[0.4], [0.8]]))
        node.update_config(
            MathNode.Config(
                id="m", operation="lerp", constant_b=2.0, mix=0.25, clamp=True, metadata={"k": "v"}
            )
        )
        await node.pull(TICK)
        out = node.outputs.out._publish()
        assert out is not None and node._metadata == {"k": "v"}
        np.testing.assert_allclose(
            np.asarray(out.payload), [[0.8], [1.0]], atol=1e-6
        )  # 0.4 + 1.6 x 0.25; clamped
        node.update_config(MathNode.Config(id="m", operation="subtract", constant_a=0.9, clamp=False))
        node.inputs.a._clear()
        node.inputs.b._write(_matrix([[0.4]]))
        await node.pull(TICK)
        out = node.outputs.out._publish()
        assert out is not None
        np.testing.assert_allclose(np.asarray(out.payload), [[0.5]], atol=1e-6)


# --- Math in a graph: its colour operands' model is kept (the plan fixes it once) ---


@node("TestMathRgbOrOklabSink")
class _RgbOrOklabSink(BaseNode):
    """A node whose input takes sRGB or OKLab colours (rgb|oklab) and does nothing."""

    class Config(TransformNodeConfig):
        """No settings."""

    inputs = PortGroup.inputs(input=InputPortSpec((RgbColorPayload, OklabColorPayload)))
    outputs = PortGroup.outputs()

    async def pull(self, tick: TickContext) -> None:
        """Read nothing."""


LAB = "node literal lab color:oklab [[0.5, -0.1, 0.2], [0.7, 0.1, -0.05]];"
ONE = "node literal one matrix [[1]];"


def _graph(*lines: str) -> str:
    return "graph {\n" + "\n".join(f"    {line}" for line in lines) + "\n}\n"


def _math_node(operation: str = "multiply", a: str = "lab", b: str = "one", **settings: object) -> str:
    extra = "".join(f" {key} {str(value).lower()};" for key, value in settings.items())
    return f"node Math m {{ operation {operation};{extra} connect {a} a; connect {b} b; }}"


async def _run_graph(*lines: str) -> tuple[Runtime, ColorPayload | MatrixPayload]:
    """Tick the graph twice; return the runtime and Math's last frame payload."""
    runtime = Runtime(parse_config(_graph(*lines, "node ConsoleSink out { fps 10; connect m; }")))
    async with ticking(runtime) as ticker:
        await ticker.tick(0.0)
        await ticker.tick(0.1)
    return runtime, runtime.executor.latest[("m", "out")].payload


def _built_type_is_the_run_type(runtime: Runtime, payload: object) -> None:
    assert runtime.plan.output_types[("m", "out")] is type(payload)


class TestMathKeepsColours:
    async def test_oklab_times_a_plain_number_stays_oklab_and_keeps_negative_a_and_b(self) -> None:
        runtime, out = await _run_graph(LAB, ONE, _math_node())
        assert type(out) is OklabColorPayload
        np.testing.assert_allclose(np.asarray(out), [[0.5, -0.1, 0.2], [0.7, 0.1, -0.05]], atol=1e-6)
        _built_type_is_the_run_type(runtime, out)

    async def test_a_constant_a_with_an_hsl_b_is_hsl(self) -> None:
        runtime, out = await _run_graph(
            "node literal hsl color:hsl [[0.2, 0.5, 0.4]];",
            "node Math m { operation multiply; constant_a 0.5; connect hsl b; }",
        )
        assert type(out) is HslColorPayload
        np.testing.assert_allclose(np.asarray(out), [[0.1, 0.25, 0.2]], atol=1e-6)
        _built_type_is_the_run_type(runtime, out)

    async def test_a_plain_literal_a_with_an_hsl_b_is_hsl(self) -> None:
        runtime, out = await _run_graph(
            "node literal hsl color:hsl [[0.2, 0.5, 0.4]];",
            "node literal half matrix [[0.5]];",
            _math_node(a="half", b="hsl"),
        )
        assert type(out) is HslColorPayload
        _built_type_is_the_run_type(runtime, out)

    async def test_a_bool_a_with_an_hsl_b_is_hsl_and_the_colours_are_not_binarised(self) -> None:
        runtime, out = await _run_graph(
            "node literal hsl color:hsl [[0.3, 0.6, 0.4]];",
            "node literal v matrix [[0.2]];",
            "node Threshold th { level 0.5; connect v; }",
            _math_node(a="th", b="hsl"),
        )
        flag = np.asarray(runtime.executor.latest[("th", "below")].payload)
        assert flag.shape == (1, 1) and flag[0, 0] == 1.0  # 0.2 is below 0.5
        assert type(out) is HslColorPayload
        np.testing.assert_allclose(np.asarray(out), np.asarray([[0.3, 0.6, 0.4]]) * flag[0, 0], atol=1e-6)
        _built_type_is_the_run_type(runtime, out)

    async def test_an_hsl_hue_added_past_1_wraps_with_clamp_and_does_not_without(self) -> None:
        lines = ["node literal hsl color:hsl [[0.9, 0.5, 0.5]];", "node literal plus matrix [[0.3, 0, 0]];"]
        _, wrapped = await _run_graph(*lines, _math_node("add", a="hsl", b="plus"))
        _, plain = await _run_graph(*lines, _math_node("add", a="hsl", b="plus", clamp=False))
        np.testing.assert_allclose(np.asarray(wrapped), [[0.2, 0.5, 0.5]], atol=1e-6)
        np.testing.assert_allclose(np.asarray(plain), [[1.2, 0.5, 0.5]], atol=1e-6)

    async def test_lerp_of_hues_0_95_and_0_05_goes_the_short_way_round(self) -> None:
        _, out = await _run_graph(
            "node literal x color:hsl [[0.95, 0.5, 0.5]];",
            "node literal y color:hsl [[0.05, 0.5, 0.5]];",
            _math_node("lerp", a="x", b="y", mix=0.5),
        )
        hue = float(np.asarray(out)[0, 0])
        assert min(hue, 1.0 - hue) < 1e-5  # 0.0 (the short way), not 0.5
        np.testing.assert_allclose(np.asarray(out)[0, 1:], [0.5, 0.5], atol=1e-6)

    async def test_an_srgb_b_is_converted_to_the_oklab_a_on_input(self) -> None:
        runtime, out = await _run_graph(
            "node literal lab color:oklab [[0.6, 0.05, 0.02], [0.7, -0.03, 0.05]];",  # inside sRGB
            "node Color srgb rgb { connect lab; }",
            _math_node("subtract", b="srgb"),
        )
        assert type(out) is OklabColorPayload
        np.testing.assert_allclose(np.asarray(out), 0.0, atol=2e-4)
        _built_type_is_the_run_type(runtime, out)

    async def test_plain_inputs_stay_a_plain_matrix_clipped_to_0_1(self) -> None:
        runtime, out = await _run_graph(
            "node literal x matrix [[0.8, 0.9]];",
            "node literal y matrix [[0.5]];",
            _math_node("add", a="x", b="y"),
        )
        assert type(out) is MatrixPayload
        np.testing.assert_allclose(np.asarray(out), [[1.0, 1.0]], atol=1e-6)
        _built_type_is_the_run_type(runtime, out)

    @pytest.mark.parametrize(
        ("seed", "carried"),
        [("matrix [[0.5, 0.5, 0.5]]", MatrixPayload), ("color:oklab [[0.5, 0.05, 0.02]]", OklabColorPayload)],
        ids=["plain-seed", "oklab-seed"],
    )
    @pytest.mark.parametrize("cycle_port", ["a", "b"], ids=["cycle-into-a", "cycle-into-b"])
    @pytest.mark.parametrize("math_first", [False, True], ids=["smooth-first", "math-first"])
    async def test_an_operand_that_closes_a_cycle_is_passed_over_whichever_port_it_enters(
        self, seed: str, carried: type, cycle_port: str, math_first: bool
    ) -> None:
        # Math's output feeds Smooth, whose output feeds one of Math's operands: that operand's type follows Math's
        # own, so it is passed over as an operand with no source is, and the seed's type is carried, whichever
        # node is built first and whichever operand the cycle enters (add is commutative)
        seed_port = "b" if cycle_port == "a" else "a"
        smooth = "node Smooth s { connect m input; }"
        math = f"node Math m {{ operation add; connect s {cycle_port}; connect seed {seed_port}; }}"
        with pytest.warns(CycleWarning):
            runtime, out = await _run_graph(
                f"node literal seed {seed};", *((math, smooth) if math_first else (smooth, math))
            )
        assert type(out) is carried
        _built_type_is_the_run_type(runtime, out)


class TestMathAtColourPorts:
    def test_oklab_with_a_one_by_one_loads_into_an_rgb_or_oklab_port(self) -> None:
        plan = parse_config(_graph(LAB, ONE, _math_node(), "node TestMathRgbOrOklabSink t { connect m; }"))
        assert plan.output_types[("m", "out")] is OklabColorPayload

    def test_a_bool_a_with_an_hsl_b_is_refused_at_an_rgb_or_oklab_port(self) -> None:
        with pytest.raises(ConfigError, match="does not accept"):
            parse_config(
                _graph(
                    "node literal hsl color:hsl [[0.3, 0.6, 0.4]];",
                    "node literal v matrix [[0.2]];",
                    "node Threshold th { level 0.5; connect v; }",
                    _math_node(a="th", b="hsl"),
                    "node TestMathRgbOrOklabSink t { connect m; }",
                )
            )

    def test_an_oklab_a_with_a_plain_four_wide_b_is_refused_naming_both_widths(self) -> None:
        with pytest.raises(ConfigError, match=r"m\.out carries OklabColorPayload \(3 wide\).*4 wide"):
            parse_config(_graph(LAB, "node literal four matrix [[1, 2, 3, 4]];", _math_node(b="four")))
