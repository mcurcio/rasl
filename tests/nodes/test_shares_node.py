"""Shares: k parts of a whole and its off part as k + 1 shares summing to 1, and the part counted nowhere."""

from __future__ import annotations

import numpy as np
import pytest

from rasl.config.build import parse_config
from rasl.graph import InputSize
from rasl.graph.node import TickContext
from rasl.nodes.effects.shares import SharesNode, shares_of
from rasl.signal import Frame, MatrixPayload


def _tick(n: int = 0) -> TickContext:
    return TickContext(tick=n, t=float(n), dt=0.025, wall_time=float(n))


# --- shares_of -------------------------------------------------------------------------------------


def test_spread_scales_the_parts_to_fill_the_lit_part() -> None:
    shares, uncounted = shares_of(np.array([0.5, 0.2]), 0.1, spread=True)
    assert shares == pytest.approx([0.5 * 0.9 / 0.7, 0.2 * 0.9 / 0.7, 0.1])
    assert uncounted == pytest.approx(0.2)


def test_off_gives_the_uncounted_part_to_the_off_row() -> None:
    shares, uncounted = shares_of(np.array([0.5, 0.2]), 0.1, spread=False)
    assert shares == pytest.approx([0.5, 0.2, 0.3]) and uncounted == pytest.approx(0.2)


def test_spread_with_no_part_counted_falls_back_to_off() -> None:
    shares, uncounted = shares_of(np.array([0.0, 0.0]), 0.4, spread=True)
    assert shares == pytest.approx([0.0, 0.0, 1.0]) and uncounted == pytest.approx(0.6)
    shares, _ = shares_of(np.array([1e-10]), 0.4, spread=True)  # 1e-9 or less is none
    assert shares[-1] == pytest.approx(1.0)
    shares, uncounted = shares_of(np.zeros(0), 0.0, spread=True)  # no parts at all, nothing dark
    assert shares.tolist() == [1.0] and uncounted == 1.0


def test_shares_always_sum_to_1_even_when_parts_overlap_the_off_part() -> None:
    for spread in (True, False):
        shares, uncounted = shares_of(np.array([0.5]), 0.9, spread=spread)  # a literal slot also summing dark
        assert float(shares.sum()) == pytest.approx(1.0) and float(shares.min()) >= 0.0
        assert uncounted == 0.0
        shares, _ = shares_of(np.array([0.7, 0.6]), 0.0, spread=spread)  # overlapping parts over 1
        assert float(shares.sum()) == pytest.approx(1.0)


def test_a_90_percent_black_picture_gives_its_tenth_to_its_one_part() -> None:
    for spread in (True, False):
        shares, uncounted = shares_of(np.array([0.1, 0.0, 0.0, 0.0]), 0.9, spread=spread)
        assert shares == pytest.approx([0.1, 0.0, 0.0, 0.0, 0.9]) and uncounted == pytest.approx(0.0)


# --- The node --------------------------------------------------------------------------------------


async def test_shares_and_uncounted_are_written_once_both_have_a_frame_stamped_with_the_newer() -> None:
    node = SharesNode(SharesNode.Config(id="shares", rest="off"))
    node.inputs.parts._write(
        Frame(topic="p", timestamp=4.0, payload=MatrixPayload(np.float32([[0.5], [0.2]])))
    )
    await node.pull(_tick(0))
    assert node.outputs.shares._publish() is None and node.outputs.uncounted._publish() is None
    node.inputs.off._write(Frame(topic="o", timestamp=2.0, payload=MatrixPayload(np.float32([[0.1]]))))
    for n in (1, 2):
        await node.pull(_tick(n))
        shares, uncounted = node.outputs.shares._publish(), node.outputs.uncounted._publish()
        assert shares is not None and uncounted is not None
        assert shares.timestamp == 4.0 and uncounted.timestamp == 4.0
        assert np.asarray(shares.payload)[:, 0] == pytest.approx([0.5, 0.2, 0.3])
        assert np.asarray(uncounted.payload).tolist() == [[pytest.approx(0.2)]]
        assert type(shares.payload) is MatrixPayload and type(uncounted.payload) is MatrixPayload


def test_shares_has_one_row_more_than_parts_when_the_plan_is_built() -> None:
    node = SharesNode(SharesNode.Config(id="shares"))
    assert node.output_counts({"parts": InputSize(4, 1), "off": InputSize(1, 1)})["shares"] == InputSize(5, 1)
    assert node.output_counts({"parts": InputSize(None, 1), "off": InputSize(1, 1)})["shares"].count is None
    plan = parse_config(
        "graph { node literal p matrix [[0.2], [0.3], [0.1]]; node literal o matrix [[0.4]];"
        " node Shares s { connect p parts; connect o off; }"
        " node ConsoleSink a { fps 1; connect s.shares; } node ConsoleSink b { fps 1; connect s.uncounted; } }"
    )
    assert plan.input_counts[("a", "dmx")] == 4 and plan.input_counts[("b", "dmx")] == 1


async def test_wrong_shapes_raise_at_run_time() -> None:
    node = SharesNode(SharesNode.Config(id="shares"))
    node.inputs.parts._write(
        Frame(topic="p", timestamp=0.0, payload=MatrixPayload(np.zeros((2, 2), np.float32)))
    )
    node.inputs.off._write(Frame(topic="o", timestamp=0.0, payload=MatrixPayload(np.float32([[0.1]]))))
    with pytest.raises(ValueError, match=r"Shares shares: parts are k x 1"):
        await node.pull(_tick())
    node.inputs.parts._write(
        Frame(topic="p", timestamp=0.0, payload=MatrixPayload(np.zeros((2, 1), np.float32)))
    )
    node.inputs.off._write(
        Frame(topic="o", timestamp=0.0, payload=MatrixPayload(np.zeros((2, 1), np.float32)))
    )
    with pytest.raises(ValueError, match=r"Shares shares: off is 1 x 1"):
        await node.pull(_tick())


def test_rest_is_spread_or_off_and_a_change_rebuilds_the_node() -> None:
    assert SharesNode.Config(id="s").rest == "spread"
    with pytest.raises(ValueError):
        SharesNode.Config(id="s", rest="all")
    assert not hasattr(SharesNode, "update_config")
