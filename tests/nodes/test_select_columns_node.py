"""SelectColumns: chosen columns of a matrix, as a plain matrix (numpy ``take(axis=1)``)."""

from __future__ import annotations

import numpy as np
import pytest

from rasl.color import OklabColorPayload
from rasl.config.build import parse_config
from rasl.config.document import ConfigError
from rasl.graph import InputCountError, InputSize
from rasl.graph.node import TickContext, get_outputs
from rasl.nodes.effects.select_columns import SelectColumnsNode
from rasl.signal import Frame, FramePayload, MatrixPayload
from tests.color.test_hue_table import _cells, _measure


def _tick() -> TickContext:
    return TickContext(tick=0, t=0.0, dt=0.0, wall_time=0.0)


async def _select(payload: FramePayload, columns: list[int], timestamp: float = 3.0) -> Frame:
    node = SelectColumnsNode(SelectColumnsNode.Config(id="pick", columns=columns))
    node.inputs.input._write(Frame(topic="t", timestamp=timestamp, payload=payload))
    await node.pull(_tick())
    frame = node.outputs.out._publish()
    assert frame is not None
    return frame


async def test_the_chosen_columns_in_order_repeats_allowed() -> None:
    data = np.arange(12, dtype=np.float32).reshape(3, 4)
    frame = await _select(MatrixPayload(data), [3, 0, 0])
    assert np.asarray(frame.payload).tolist() == data[:, [3, 0, 0]].tolist()
    assert frame.timestamp == 3.0
    assert not np.shares_memory(np.asarray(frame.payload), data)  # a fresh payload


async def test_a_hue_table_in_gives_a_plain_matrix_out() -> None:
    table = _measure(_cells(((1.0, 0.0, 0.0), 3), ((0.0, 0.0, 0.0), 1)), 0.07)
    frame = await _select(table, [0])
    assert type(frame.payload) is MatrixPayload and np.asarray(frame.payload).shape == (362, 1)
    assert float(np.asarray(frame.payload)[361, 0]) == pytest.approx(0.25)
    colour = await _select(OklabColorPayload(np.float32([[0.5, 0.1, 0.0]])), [0])
    assert type(colour.payload) is MatrixPayload  # a colour's column is no colour


def test_the_output_is_len_columns_wide_when_the_plan_is_built() -> None:
    node = SelectColumnsNode(SelectColumnsNode.Config(id="pick", columns=[0, 5]))
    assert get_outputs(node).get("out").spec.known_components == 2
    assert get_outputs(node).get("out").spec.same_as is None  # its own type: a new layout
    assert node.output_counts({"input": InputSize(362, 7)}) == {"out": InputSize(362, 2)}
    plan = parse_config(
        "graph { node literal m matrix [[1, 2, 3], [4, 5, 6]]; node SelectColumns pick { columns [2]; connect m; }"
        " node Reshape back { components 1; connect pick; } node ConsoleSink out { fps 1; connect back; } }"
    )
    assert plan.output_counts[("pick", "out")] == 2 and plan.output_counts[("back", "output")] == 2  # 2 x 1


def test_a_column_past_the_inputs_width_is_a_load_error_on_its_connection() -> None:
    node = SelectColumnsNode(SelectColumnsNode.Config(id="pick", columns=[0, 7]))
    with pytest.raises(InputCountError) as caught:
        node.output_counts({"input": InputSize(362, 7)})
    assert caught.value.port == "input"
    with pytest.raises(ConfigError, match=r"columns \[3\] reach past the input's 3 columns") as error:
        parse_config(
            "graph {\n    node literal m matrix [[1, 2, 3]];\n    node SelectColumns pick { columns [3]; connect m; }\n}"
        )
    assert error.value.line == 3  # the connect line's statement


async def test_a_column_past_a_width_known_only_at_run_time_raises() -> None:
    with pytest.raises(
        ValueError, match=r"SelectColumns pick: columns \[0, 3\] reach past the input's 2 columns"
    ):
        await _select(MatrixPayload(np.zeros((2, 2), np.float32)), [0, 3])


def test_columns_are_required_and_at_least_zero() -> None:
    for bad in ({}, {"columns": []}, {"columns": [-1]}):
        with pytest.raises(ValueError):
            SelectColumnsNode.Config(id="pick", **bad)
    assert not hasattr(SelectColumnsNode, "update_config")
