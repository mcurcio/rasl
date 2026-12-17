"""Pass-through nodes fed a hue table emit a plain matrix when their rows break its invariant.

A pass-through output (``OutputPortSpec.same_as``) keeps its input's type while the rows
it writes are still of that type; a node whose settings break a hue table's ``n`` column
sum emits the nearest base, a plain ``MatrixPayload`` (``clone_payload_like``), and the
reader that needs a table refuses it at its port (``CoercionError``).
"""

from __future__ import annotations

import numpy as np
import pytest

from rasl.color import HueTablePayload
from rasl.color.hue_table import COLUMNS, ROWS, Col
from rasl.config.build import parse_config
from rasl.graph.errors import CoercionError
from rasl.graph.node import BaseNode, TickContext
from rasl.nodes.effects.matrix_multiply import MatrixMultiplyNode
from rasl.nodes.effects.propagate import PropagateNode
from rasl.nodes.effects.random_map import RandomMapNode
from rasl.nodes.effects.range_map import RangeMapNode
from rasl.nodes.effects.smooth import SmoothNode
from rasl.signal import Frame, MatrixPayload


def _table(row: int) -> HueTablePayload:
    """A valid hue table: every cell in ``row``."""
    data = np.zeros((ROWS, COLUMNS), np.float32)
    data[row, Col.N] = 1.0
    data[row, Col.PEAK] = data[row, Col.L] = 0.5
    return HueTablePayload(data)


def _rates() -> MatrixPayload:
    """One follow rate per value of a table: values in even rows follow at once, the rest barely."""
    rates = np.zeros((ROWS, COLUMNS), np.float32)
    rates[::2] = 1000.0
    return MatrixPayload(rates.reshape(-1, 1))


async def _feed(node: BaseNode, port: str, tables: list[HueTablePayload], extra: dict | None = None) -> Frame:
    """Pull ``node`` once per table (0.1 s apart), with ``extra`` frames written to its other inputs."""
    inputs = node.inputs  # type: ignore[attr-defined]
    for n, table in enumerate(tables):
        inputs.input._write(Frame(topic="t", timestamp=float(n), payload=table))
        for name, payload in (extra or {}).items():
            getattr(inputs, name)._write(Frame(topic="x", timestamp=float(n), payload=payload))
        await node.pull(TickContext(tick=n, t=n * 0.1, dt=0.1 if n else 0.0, wall_time=n * 0.1))
    out = getattr(node.outputs, port)._publish()  # type: ignore[attr-defined]
    assert out is not None
    return out


def _smooth() -> SmoothNode:
    return SmoothNode(SmoothNode.Config(id="calm", smooth_period="10s"))


@pytest.mark.asyncio
async def test_smooth_with_a_rate_per_value_emits_a_plain_matrix() -> None:
    out = await _feed(_smooth(), "output", [_table(1), _table(2)], {"rate": _rates()})
    assert type(out.payload) is MatrixPayload
    assert abs(float(np.asarray(out.payload)[:, Col.N].sum()) - 1.0) > 0.1  # the n column no longer sums to 1


@pytest.mark.asyncio
async def test_smooth_with_one_rate_keeps_the_hue_table() -> None:
    rate = MatrixPayload(np.full((1, 1), 3.0, np.float32))
    out = await _feed(_smooth(), "output", [_table(1), _table(2)], {"rate": rate})
    assert type(out.payload) is HueTablePayload


@pytest.mark.asyncio
async def test_range_map_that_halves_n_emits_a_plain_matrix() -> None:
    ranges = [[0.0, 2.0]] + [[0.0, 1.0]] * (COLUMNS - 1)
    out = await _feed(RangeMapNode(RangeMapNode.Config(id="rm", ranges=ranges)), "out", [_table(3)])
    assert type(out.payload) is MatrixPayload


@pytest.mark.asyncio
async def test_matrix_multiply_that_scales_n_emits_a_plain_matrix() -> None:
    matrix = np.eye(COLUMNS)
    matrix[Col.N, Col.N] = 3.0
    node = MatrixMultiplyNode(MatrixMultiplyNode.Config(id="mm", matrix=matrix.tolist()))
    out = await _feed(node, "out", [_table(3)])
    assert type(out.payload) is MatrixPayload


@pytest.mark.asyncio
async def test_random_map_to_fewer_rows_emits_a_plain_matrix() -> None:
    node = RandomMapNode(RandomMapNode.Config(id="shuffle", channel_count=100, seed=7))
    out = await _feed(node, "out", [_table(3)])
    assert type(out.payload) is MatrixPayload and np.asarray(out.payload).shape == (100, COLUMNS)


@pytest.mark.asyncio
async def test_propagate_mixing_two_moments_emits_a_plain_matrix() -> None:
    node = PropagateNode(PropagateNode.Config(id="wave", spread="1s"))
    # Row 0 has no delay and shows the second table; row 300 the first: two cells counted
    out = await _feed(node, "out", [_table(300), _table(0)])
    assert type(out.payload) is MatrixPayload


@pytest.mark.asyncio
async def test_in_a_plan_hue_distance_refuses_the_smooth_output_naming_both_ends() -> None:
    plan = parse_config(
        """
graph {
    node literal pic color:srgb [[1, 0, 0]];
    node HueHistogram hist { connect pic; }
    node Smooth calm { smooth_period 10s; connect hist input; }
    node HueDistance distance { connect calm a; connect hist b; }
}
"""
    )
    smooth = plan.nodes["calm"]
    assert isinstance(smooth, SmoothNode)
    out = await _feed(smooth, "output", [_table(1), _table(2)], {"rate": _rates()})
    program = plan.input_programs[("distance", "a")]
    with pytest.raises(CoercionError, match=r"calm\.output into distance\.a") as caught:
        program.populate(
            tick=0, resolve=lambda node, port, back, tick: out if (node, port) == ("calm", "output") else None
        )
    assert (caught.value.target.node, caught.value.target.port) == ("distance", "a")
    assert (caught.value.source.node, caught.value.source.port) == ("calm", "output")
