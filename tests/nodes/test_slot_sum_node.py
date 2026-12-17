"""SlotSum: a binned table's rows summed over slots, column by column (the segment sum)."""

from __future__ import annotations

import math

import numpy as np
import pytest

from rasl.config.build import parse_config
from rasl.config.document import ConfigError
from rasl.graph import InputCountError, InputSize
from rasl.graph.node import TickContext
from rasl.nodes.effects.slot_sum import SlotSumNode
from rasl.signal import Frame, MatrixPayload
from tests.color.test_hue_table import _cells, _lch, _measure

NAN = math.nan
RED = (1.0, 0.0, 0.0)


def _tick(n: int = 0) -> TickContext:
    return TickContext(tick=n, t=float(n), dt=0.025, wall_time=float(n))


async def _sum(
    table: np.ndarray | MatrixPayload,
    slots: list[list[float]] | np.ndarray,
    *,
    stamps: tuple[float, float] = (1.0, 0.5),
    **settings: object,
) -> Frame:
    """``table`` summed over ``slots`` by a new SlotSum node (``extras 2`` unless set): the written frame."""
    node = SlotSumNode(SlotSumNode.Config(id="sums", **{"extras": 2, **settings}))
    payload = table if isinstance(table, MatrixPayload) else MatrixPayload(np.asarray(table, np.float32))
    node.inputs.table._write(Frame(topic="t", timestamp=stamps[0], payload=payload))
    node.inputs.slots._write(
        Frame(topic="s", timestamp=stamps[1], payload=MatrixPayload(np.asarray(slots, np.float32)))
    )
    await node.pull(_tick())
    frame = node.outputs.sums._publish()
    assert frame is not None
    return frame


async def test_each_slot_sums_its_window_or_its_extra_row_and_an_empty_or_malformed_slot_sums_zeros() -> None:
    table = _measure(
        _cells((_lch(0.75, 0.12, np.arange(0.5, 360.0, 1.0)), 1), ((0.5, 0.5, 0.5), 40), ((0, 0, 0), 20)),
        0.07,
    )
    values = table.data.astype(np.float64)
    frame = await _sum(
        table, [[1, 100.5 / 360, 22 / 360], [2, 0, NAN], [2, 1, NAN], [0, NAN, NAN], [1, 29, 40]]
    )
    sums = np.asarray(frame.payload, dtype=np.float64)
    assert sums.shape == (5, 7) and type(frame.payload) is MatrixPayload  # a plain matrix: sums are no table
    np.testing.assert_allclose(sums[0], values[89:111].sum(axis=0), rtol=1e-6)  # 22 bins round bin 100
    np.testing.assert_allclose(sums[1], values[360], rtol=1e-6)  # the neutral row
    np.testing.assert_allclose(sums[2], values[361], rtol=1e-6)  # the dark row, summable from a literal
    assert np.array_equal(sums[3:], np.zeros((2, 7)))  # empty, and an old degree literal: nothing


async def test_overlapping_slots_count_a_row_in_each() -> None:
    table = np.ones((10, 2))  # 8 bins, 2 extra rows
    sums = np.asarray((await _sum(table, [[1, 2.5 / 8, 3 / 8], [1, 3.5 / 8, 3 / 8]])).payload)
    assert sums[:, 0].tolist() == [3.0, 3.0]  # bins 1..3 and 2..4: bins 2 and 3 in both


async def test_linear_and_extras_settings_read_any_binned_table() -> None:
    table = np.arange(9.0).reshape(9, 1)  # 8 bins and one extra row
    out = await _sum(table, [[1, 0.5 / 8, 3 / 8], [2, 0, NAN], [2, 1, NAN]], extras=1, circular=False)
    assert np.asarray(out.payload)[:, 0].tolist() == [
        0.0 + 1.0,
        8.0,
        0.0,
    ]  # bin -1 cut; extra 1 does not exist
    out = await _sum(table, [[1, 0.5 / 9, 3 / 9]], extras=0, circular=True)
    assert np.asarray(out.payload)[:, 0].tolist() == [8.0 + 0.0 + 1.0]  # 9 bins, wrapping


async def test_written_on_every_pull_once_both_have_a_frame_stamped_with_the_newer_and_recomputed() -> None:
    node = SlotSumNode(SlotSumNode.Config(id="sums", extras=2))
    node.inputs.table._write(Frame(topic="t", timestamp=2.0, payload=_measure(_cells((RED, 10)), 0.07)))
    await node.pull(_tick(0))
    assert node.outputs.sums._publish() is None  # no slots yet
    node.inputs.slots._write(
        Frame(topic="s", timestamp=5.0, payload=MatrixPayload(np.float32([[1, 29.5 / 360, 22 / 360]])))
    )
    seen = []
    for n in range(1, 4):
        await node.pull(_tick(n))
        frame = node.outputs.sums._publish()
        assert frame is not None and frame.timestamp == 5.0  # the newer of the two
        assert not any(
            np.shares_memory(np.asarray(frame.payload), s) for s in seen
        )  # a fresh payload each pull
        seen.append(np.asarray(frame.payload))
    node.inputs.table._write(
        Frame(topic="t", timestamp=7.0, payload=_measure(_cells((RED, 5), ((0, 0, 0), 5)), 0.07))
    )
    await node.pull(_tick(4))
    frame = node.outputs.sums._publish()
    assert frame is not None and frame.timestamp == 7.0
    assert float(np.asarray(frame.payload)[0, 0]) == pytest.approx(0.5)


def test_the_sums_are_k_by_the_tables_width_when_the_plan_is_built() -> None:
    node = SlotSumNode(SlotSumNode.Config(id="sums", extras=2))
    assert node.output_counts({"table": InputSize(362, 7), "slots": InputSize(4, 3)}) == {
        "sums": InputSize(4, 7)
    }
    assert node.output_counts({"table": InputSize(None, None), "slots": InputSize(None, 3)}) == {
        "sums": InputSize(None, None)
    }
    plan = parse_config(
        "graph { node literal t matrix [[1, 2], [3, 4], [5, 6]]; node literal s matrix [[1, 0.5, 1], [2, 0, 0]];"
        " node SlotSum sums { extras 1; connect t table; connect s slots; }"
        " node ConsoleSink out { fps 1; connect sums; } }"
    )
    assert plan.output_counts[("sums", "sums")] == 2 and plan.input_counts[("out", "dmx")] == 2


def test_a_table_with_no_bin_is_a_load_error_on_its_connection() -> None:
    node = SlotSumNode(SlotSumNode.Config(id="sums", extras=2))
    with pytest.raises(InputCountError) as caught:
        node.output_counts({"table": InputSize(2, 7), "slots": InputSize(1, 3)})
    assert caught.value.port == "table"
    with pytest.raises(ConfigError, match="leaves no bin"):
        parse_config(
            "graph { node literal t matrix [[1], [2]]; node literal s matrix [[2, 0, 0]];"
            " node SlotSum sums { extras 2; connect t table; connect s slots; } }"
        )


async def test_shapes_the_plan_could_not_check_raise_at_run_time() -> None:
    with pytest.raises(ValueError, match=r"SlotSum sums: slots are k x 3"):
        await _sum(np.ones((10, 1)), np.ones((3, 1)))
    with pytest.raises(ValueError, match=r"SlotSum sums: .*leaves no bin"):
        await _sum(np.ones((2, 1)), [[2, 0, NAN]])


def test_settings_have_their_ranges_and_no_update_config() -> None:
    assert SlotSumNode.Config(id="s").extras == 0 and SlotSumNode.Config(id="s").circular is True
    with pytest.raises(ValueError):
        SlotSumNode.Config(id="s", extras=-1)
    assert not hasattr(SlotSumNode, "update_config")  # a setting change rebuilds it (no state)


@pytest.mark.parametrize("literal", ["[[1], [0.08], [0.11]]", "[[1, 0.08, 0.11, 5]]"])
def test_slots_of_another_width_are_refused_when_the_config_loads(literal: str) -> None:
    """The port takes rows of 3: a flat 3 x 1 matrix is not regrouped into one slot (that is Reshape's job)."""
    table = "node literal t matrix [[1], [2], [3]];"
    with pytest.raises(ConfigError, match=r"sums\.slots takes rows of 3"):
        parse_config(
            f"graph {{ {table} node literal s matrix {literal}; node SlotSum sums {{ connect t table; connect s slots; }} }}"
        )
    parse_config(
        f"graph {{ {table} node literal s matrix [[1, 0.08, 0.11]]; node SlotSum sums {{ connect t table; connect s slots; }} }}"
    )
