"""HueColor: k summed hue-table rows as k OKLab colours, each by its slot's kind."""

from __future__ import annotations

import math

import numpy as np
import pytest

from rasl.color import OklabColorPayload
from rasl.config.build import parse_config
from rasl.config.document import ConfigError
from rasl.graph import InputCountError, InputSize
from rasl.graph.node import TickContext
from rasl.nodes.color.hue_color import HueColorNode
from rasl.signal import Frame, MatrixPayload
from tests.color.test_hue_table import _cells, _lch, _measure

NAN = math.nan
GREY, BLACK = (0.5, 0.5, 0.5), (0.0, 0.0, 0.0)


async def _colors(
    sums: np.ndarray, slots: list[list[float]], stamps: tuple[float, float] = (2.0, 3.0)
) -> Frame:
    node = HueColorNode(HueColorNode.Config(id="color"))
    node.inputs.sums._write(
        Frame(topic="s", timestamp=stamps[0], payload=MatrixPayload(np.asarray(sums, np.float32)))
    )
    node.inputs.slots._write(
        Frame(topic="k", timestamp=stamps[1], payload=MatrixPayload(np.asarray(slots, np.float32)))
    )
    await node.pull(TickContext(tick=0, t=0.0, dt=0.0, wall_time=0.0))
    frame = node.outputs.out._publish()
    assert frame is not None
    return frame


async def test_each_slots_colour_by_its_kind_in_oklab() -> None:
    pastel = (0.6, 0.45, 0.4)
    picture = _cells((pastel, 60), (_lch(0.6, 0.15, 250.0), 30), (GREY, 30), (BLACK, 24))
    table = _measure(picture, 0.07).data.astype(np.float64)
    hue = int(np.argmax(table[:360, 0]))  # the pastel's bin
    sums = np.stack(
        [table[(hue + np.arange(-11, 11)) % 360].sum(axis=0), table[360], np.zeros(7), table[360]]
    )
    frame = await _colors(sums, [[1, (hue + 0.5) / 360, 22 / 360], [2, 0, NAN], [0, NAN, NAN], [0, NAN, NAN]])
    assert isinstance(frame.payload, OklabColorPayload) and frame.timestamp == 3.0  # the newer stamp
    lab = np.asarray(frame.payload, dtype=np.float64)
    inside = sums[0]
    lm, s, h = inside[2] / inside[0], inside[6] / inside[5], math.atan2(inside[4], inside[3])
    np.testing.assert_allclose(
        lab[0], [lm, lm * s * math.cos(h), lm * s * math.sin(h)], atol=1e-6
    )  # range: keeps saturation
    np.testing.assert_allclose(
        lab[1], table[360, 2:5] / table[360, 0], atol=1e-6
    )  # extra: the greys' mean colour
    assert np.array_equal(lab[2:], np.zeros((2, 3)))  # empty rows are black, whatever they sum


async def test_only_the_kind_is_read_so_a_meter_literal_works() -> None:
    table = _measure(_cells((GREY, 10)), 0.07).data.astype(np.float64)
    lab = np.asarray((await _colors(table[360:361], [[2.2, 5, 9]])).payload)  # centre and width ignored
    np.testing.assert_allclose(lab[0], table[360, 2:5] / table[360, 0], atol=1e-6)


def test_the_count_follows_sums_and_a_mismatch_with_slots_is_a_load_error_on_slots() -> None:
    node = HueColorNode(HueColorNode.Config(id="color"))
    assert node.output_counts({"sums": InputSize(4, 7), "slots": InputSize(4, 3)}) == {"out": InputSize(4, 3)}
    with pytest.raises(InputCountError) as caught:
        node.output_counts({"sums": InputSize(4, 7), "slots": InputSize(3, 3)})
    assert caught.value.port == "slots"
    with pytest.raises(ConfigError, match="sums has 2 rows and slots 1"):
        parse_config(
            "graph { node literal s matrix [[1, 1, 1, 1, 1, 1, 1], [1, 1, 1, 1, 1, 1, 1]];"
            " node literal k matrix [[2, 0, 0]]; node HueColor c { connect s sums; connect k slots; } }"
        )


def test_sums_of_another_width_are_a_components_load_error() -> None:
    with pytest.raises(ConfigError, match=r"c\.sums takes rows of 7"):
        parse_config(
            "graph { node literal s matrix [[1, 1, 1, 1, 1, 1]]; node literal k matrix [[2, 0, 0]];"
            " node HueColor c { connect s sums; connect k slots; } }"
        )


async def test_shapes_the_plan_could_not_check_raise_at_run_time() -> None:
    with pytest.raises(ValueError, match=r"HueColor color: slots are k x 3"):
        await _colors(np.ones((2, 7)), [[2, 0, 0]])
    with pytest.raises(ValueError, match=r"HueColor color: slot sums are k x 7"):
        await _colors(np.ones((1, 6)), [[2, 0, 0]])
