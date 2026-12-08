"""PadRows: a matrix with rows of one value appended, keeping its type where the type takes the data."""

from __future__ import annotations

import numpy as np
import pytest

from rasl.color import OklabColorPayload
from rasl.color.hue_table import measure
from rasl.config.build import parse_config
from rasl.config.document import ConfigError
from rasl.graph import InputSize
from rasl.graph.node import TickContext
from rasl.nodes.effects.pad_rows import PadRowsNode
from rasl.signal import Frame, FramePayload, MatrixPayload
from tests.color.test_hue_table import _cells


async def _pad(payload: FramePayload, **settings: object) -> Frame:
    node = PadRowsNode(PadRowsNode.Config(id="pad", **settings))
    node.inputs.input._write(Frame(topic="t", timestamp=6.0, payload=payload))
    await node.pull(TickContext(tick=0, t=0.0, dt=0.0, wall_time=0.0))
    frame = node.outputs.out._publish()
    assert frame is not None
    return frame


async def test_oklab_in_gives_oklab_out_with_a_black_last_row() -> None:
    colours = np.float32([[0.6, 0.1, 0.05], [0.4, -0.1, 0.0]])
    frame = await _pad(OklabColorPayload(colours))
    assert isinstance(frame.payload, OklabColorPayload) and frame.timestamp == 6.0
    out = np.asarray(frame.payload)
    assert out.shape == (3, 3) and np.array_equal(out[:2], colours) and np.array_equal(out[2], np.zeros(3))
    assert not np.shares_memory(out, colours)


async def test_rows_and_value_set_what_is_appended() -> None:
    frame = await _pad(MatrixPayload(np.float32([[1.0], [2.0]])), rows=3, value=-0.5)
    assert np.asarray(frame.payload)[:, 0].tolist() == [1.0, 2.0, -0.5, -0.5, -0.5]


async def test_a_hue_table_in_gives_a_plain_matrix_out() -> None:
    frame = await _pad(measure(_cells(((1.0, 0.0, 0.0), 4)), 0.07), value=1.0)  # n no longer sums to 1
    assert type(frame.payload) is MatrixPayload and np.asarray(frame.payload).shape == (363, 7)


def test_the_count_is_the_inputs_plus_rows_when_the_plan_is_built() -> None:
    node = PadRowsNode(PadRowsNode.Config(id="pad", rows=2))
    assert node.output_counts({"input": InputSize(4, 3)}) == {"out": InputSize(6, 3)}
    assert node.output_counts({"input": InputSize(None, 3)}) == {"out": InputSize(None, 3)}
    plan = parse_config(
        "graph { node literal c color:oklab [[0.5, 0.1, 0], [0.4, 0, 0.1], [0.3, 0, 0]];"
        " node PadRows pad { rows 2; connect c; } node Lift lift { connect pad; }"
        " node ConsoleSink out { fps 1; connect lift; } }"
    )
    assert plan.output_counts[("pad", "out")] == 5 and plan.input_counts[("lift", "input")] == 5


def test_the_output_keeps_the_inputs_type_when_the_plan_is_built() -> None:
    # The colour passes on (same_as), as the literal's own model: a hue-table port refuses it by name
    with pytest.raises(ConfigError, match=r"pad\.out passes on OklabColorPayload"):
        parse_config(
            "graph { node literal c color:oklab [[0.5, 0.1, 0]]; node PadRows pad { rows 361; connect c; }"
            " node HueStats stats { connect pad; } }"
        )


def test_rows_is_1_to_4096_and_value_finite() -> None:
    assert PadRowsNode.Config(id="p").rows == 1 and PadRowsNode.Config(id="p").value == 0.0
    for bad in ({"rows": 0}, {"rows": 4097}, {"value": float("nan")}, {"value": float("inf")}):
        with pytest.raises(ValueError):
            PadRowsNode.Config(id="p", **bad)
    assert not hasattr(PadRowsNode, "update_config")
