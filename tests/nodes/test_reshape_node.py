"""Reshape: regroups a matrix's values row-major into rows of ``components``."""

from __future__ import annotations

import numpy as np
import pytest
from pydantic import Field

from rasl.color import OklabColorPayload, RgbColorPayload
from rasl.config.build import parse_config
from rasl.config.document import ConfigError
from rasl.graph import ConnectProblem
from rasl.graph.node import (
    BaseNode,
    SourceNodeConfig,
    TickContext,
    TransformNodeConfig,
    get_inputs,
    get_outputs,
    node,
)
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.nodes.effects.reshape import ReshapeNode
from rasl.runtime import Runtime
from rasl.signal import BoolPayload, Frame, MatrixPayload
from tests.runtime.ticking import ticking


class _FixedRowsConfig(SourceNodeConfig):
    """Rows and columns of the matrix the source declares."""

    rows: int | None = Field(None, ge=1)
    columns: int = Field(1, ge=1)


@node("TestFixedRowsSource")
class _FixedRowsSource(BaseNode):
    """Declares an output of ``rows`` (None: unknown) rows of ``columns``; never runs."""

    Config = _FixedRowsConfig

    def __init__(self, config: _FixedRowsConfig) -> None:
        super().__init__(config)
        self.outputs = PortGroup.outputs(
            out=OutputPortSpec(MatrixPayload, count=config.rows, components=config.columns)
        )

    async def pull(self, tick: TickContext) -> None:
        """Do nothing."""


def _tick() -> TickContext:
    return TickContext(tick=0, t=0.0, dt=0.0, wall_time=0.0)


async def _pull(node: ReshapeNode, data: np.ndarray) -> Frame | None:
    node.inputs.input._write(Frame(topic="t", timestamp=0.0, payload=MatrixPayload(data)))
    await node.pull(_tick())
    return node.outputs.output._publish()


def test_the_ports_follow_components() -> None:
    node = ReshapeNode(ReshapeNode.Config(id="r", components=3))
    assert get_inputs(node).get("input").spec.values_multiple_of == 3
    assert get_outputs(node).get("output").spec.known_components == 3


async def test_six_values_into_three_components_are_two_rows() -> None:
    node = ReshapeNode(ReshapeNode.Config(id="r", components=3))
    data = np.arange(6, dtype=np.float32).reshape(6, 1)
    out = await _pull(node, data)
    assert out is not None
    assert out.payload.data.tolist() == [[0.0, 1.0, 2.0], [3.0, 4.0, 5.0]]
    data[0, 0] = 99.0
    assert out.payload.data[0, 0] == 0.0  # a new array, not the input's


async def test_rows_are_read_row_major() -> None:
    node = ReshapeNode(ReshapeNode.Config(id="r", components=1))
    out = await _pull(node, np.array([[1, 2, 3], [4, 5, 6]], dtype=np.float32))
    assert out is not None
    assert out.payload.data.reshape(-1).tolist() == [1, 2, 3, 4, 5, 6]


async def test_seven_values_fail_at_pull() -> None:
    node = ReshapeNode(ReshapeNode.Config(id="r", components=3))
    with pytest.raises(ValueError, match="7 values is not a multiple of 3"):
        await _pull(node, np.zeros((7, 1), dtype=np.float32))


async def test_no_frame_writes_nothing() -> None:
    node = ReshapeNode(ReshapeNode.Config(id="r", components=3))
    await node.pull(_tick())
    assert node.outputs.output._publish() is None


def _graph(*lines: str) -> str:
    return "graph {\n" + "\n".join(f"    {line}" for line in lines) + "\n}\n"


class TestAtLoad:
    def test_512_channels_into_reshape_3_is_a_located_multiple_error(self) -> None:
        config = _graph(
            "node TestFixedRowsSource dmx { rows 512; }",
            "node Reshape rgb {",
            "    components 3;",
            "    connect dmx;",
            "}",
        )
        with pytest.raises(ConfigError, match=r"rasl/connect: Node 'rgb': .*512 values") as caught:
            parse_config(config)
        assert caught.value.line == 5
        connection = caught.value.connection
        assert connection is not None
        assert connection.problem is ConnectProblem.MULTIPLE
        assert (connection.supplied, connection.takes) == (512, 3)

    def test_510_channels_load(self) -> None:
        parse_config(
            _graph(
                "node TestFixedRowsSource dmx { rows 510; }",
                "node Reshape rgb { components 3; connect dmx; }",
            )
        )

    def test_fan_in_of_432_and_24_loads(self) -> None:
        parse_config(
            _graph(
                "node TestFixedRowsSource a { rows 432; }",
                "node TestFixedRowsSource b { rows 24; }",
                "node Reshape rgb {",
                "    components 3;",
                "    connect a input[0~432];",
                "    connect b input[432~456];",
                "}",
            )
        )

    def test_a_source_with_no_count_is_a_located_error(self) -> None:
        # Element counts are fixed when the plan is built (rasl-00l)
        with pytest.raises(
            ConfigError, match=r"Element count unknown: dmx\.out has no element count"
        ) as caught:
            parse_config(
                _graph(
                    "node TestFixedRowsSource dmx;",
                    "node Reshape rgb { components 3; connect dmx; }",
                )
            )
        assert caught.value.line == 3

    def test_the_output_count_is_the_values_over_components(self) -> None:
        plan = parse_config(
            _graph(
                "node Waveform dmx { output_channels 12; }",
                "node Reshape rgb { components 3; connect dmx; }",
                "node ConsoleSink sink { fps 1; connect rgb; }",
            )
        )
        assert plan.output_counts[("rgb", "output")] == 4

    def test_components_0_is_a_located_config_error(self) -> None:
        with pytest.raises(
            ConfigError, match="components: Input should be greater than or equal to 1"
        ) as caught:
            parse_config(_graph("node Reshape rgb {", "    components 0;", "}"))
        assert caught.value.line == 3


# --- the colour model survives a reshape that keeps the width ---


@node("TestReshapeBoolRows")
class _BoolRows(BaseNode):
    """Writes a 2 x 3 BoolPayload every tick."""

    class Config(SourceNodeConfig):
        """No settings."""

    outputs = PortGroup.outputs(out=OutputPortSpec(BoolPayload, count=2, components=3))

    async def pull(self, tick: TickContext) -> None:
        """Write the mask."""
        self.outputs.out.write(
            Frame(topic="t", timestamp=0.0, payload=BoolPayload(np.array([[1, 0, 1], [0, 1, 0]])))
        )


@node("TestReshapeRgbIn")
class _RgbIn(BaseNode):
    """A node whose input takes sRGB rows."""

    class Config(TransformNodeConfig):
        """No settings."""

    inputs = PortGroup.inputs(input=InputPortSpec(RgbColorPayload))

    async def pull(self, tick: TickContext) -> None:
        """Read nothing."""


async def _reshaped(components: int, source: str) -> tuple[Runtime, object]:
    config = (
        "graph {\n"
        f"    {source}\n"
        f"    node Reshape r {{ components {components}; connect src; }}\n"
        "    node ConsoleSink out { fps 10; connect r; }\n"
        "}\n"
    )
    runtime = Runtime(parse_config(config))
    async with ticking(runtime) as ticker:
        await ticker.tick(0.0)
        await ticker.tick(0.1)
    return runtime, runtime.executor.latest[("r", "output")].payload


LAB_ROWS = "node literal src color:oklab [[0.5, -0.1, 0.2], [0.7, 0.1, -0.05]];"


async def test_an_oklab_matrix_reshaped_to_its_own_width_stays_oklab() -> None:
    runtime, out = await _reshaped(3, LAB_ROWS)
    assert type(out) is OklabColorPayload and runtime.plan.output_types[("r", "output")] is OklabColorPayload
    np.testing.assert_allclose(np.asarray(out), [[0.5, -0.1, 0.2], [0.7, 0.1, -0.05]], atol=1e-6)


async def test_a_reshape_to_another_width_is_a_plain_matrix() -> None:
    runtime, out = await _reshaped(1, LAB_ROWS)
    assert type(out) is MatrixPayload and runtime.plan.output_types[("r", "output")] is MatrixPayload


async def test_a_mask_reshaped_to_its_own_width_is_a_plain_matrix() -> None:
    runtime, out = await _reshaped(3, "node TestReshapeBoolRows src;")
    assert type(out) is MatrixPayload and runtime.plan.output_types[("r", "output")] is MatrixPayload


def test_a_reshape_to_one_column_into_a_k_x_3_colour_port_is_refused_at_load() -> None:
    config = (
        "graph {\n    " + LAB_ROWS + "\n    node Reshape r { components 1; connect src; }\n"
        "    node TestReshapeRgbIn t { connect r; }\n}\n"
    )
    with pytest.raises(ConfigError, match="Component mismatch"):
        parse_config(config)
