"""HueHistogram: one picture in, its hue table out, stamped with the picture's timestamp."""

from __future__ import annotations

import numpy as np
import pytest

from rasl.color import OklchColorPayload, RgbColorPayload, convert
from rasl.color.hue_table import HueTablePayload, measure
from rasl.graph.node import TickContext
from rasl.nodes.color import hue_histogram
from rasl.nodes.color.hue_histogram import HueHistogramNode
from rasl.signal import Frame, MatrixPayload
from tests.color.test_hue_table import _cells

RED, GREEN, BLUE, BLACK = (1.0, 0.0, 0.0), (0.0, 1.0, 0.0), (0.0, 0.0, 1.0), (0.0, 0.0, 0.0)


def _node(**settings: object) -> HueHistogramNode:
    return HueHistogramNode(HueHistogramNode.Config(id="hist", **settings))


async def _pull(node: HueHistogramNode, payload: object | None, stamp: float, tick: int = 0) -> Frame | None:
    """Feed ``payload`` stamped ``stamp`` (or nothing new), pull, and return what ``out`` published."""
    if payload is not None:
        node.inputs.input._write(Frame(topic="t", timestamp=stamp, payload=payload))  # type: ignore[arg-type]
    await node.pull(TickContext(tick=tick, t=float(tick), dt=0.025, wall_time=100.0 + tick))
    return node.outputs.out._publish()


async def test_nothing_before_a_picture_then_the_newest_tables_stamped_with_their_pictures() -> None:
    node = _node()
    assert await _pull(node, None, 0.0) is None
    picture = _cells((RED, 100), (BLUE, 30), (BLACK, 14))
    frame = await _pull(node, RgbColorPayload(picture), 2.5, 1)
    assert frame is not None and isinstance(frame.payload, HueTablePayload)
    assert frame.timestamp == 2.5  # the picture's timestamp, not the tick's
    np.testing.assert_array_equal(frame.payload.data, measure(picture, 0.07).data)
    later = _cells((GREEN, 144))
    frame = await _pull(node, RgbColorPayload(later), 2.75, 2)
    assert frame is not None and frame.timestamp == 2.75
    np.testing.assert_array_equal(np.asarray(frame.payload), measure(later, 0.07).data)


async def test_a_re_read_recomputes_nothing_and_writes_the_same_table_over_its_own_array(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls = []
    real = hue_histogram.measure
    monkeypatch.setattr(hue_histogram, "measure", lambda *a: calls.append(a) or real(*a))
    node = _node()
    first = await _pull(node, RgbColorPayload(_cells((RED, 100), (BLUE, 44))), 1.0)
    assert first is not None and len(calls) == 1
    seen = [np.asarray(first.payload)]
    for n in range(5):
        again = await _pull(node, None, 0.0, n + 1)  # the input still holds the same picture
        assert again is not None and again.timestamp == 1.0
        assert np.array_equal(np.asarray(again.payload), seen[0])
        assert not any(np.shares_memory(np.asarray(again.payload), s) for s in seen)
        seen.append(np.asarray(again.payload))
    assert len(calls) == 1


async def test_a_plain_matrix_is_clipped_with_nan_read_as_0_and_another_shape_is_refused() -> None:
    clean = _cells((GREEN, 100), (BLUE, 40), (BLACK, 4))
    dirty = clean.copy()
    dirty[:100, 1] = 1.7  # brighter than full green
    dirty[100:140, 0] = -0.3
    dirty[140:] = np.nan
    want = await _pull(_node(), MatrixPayload(clean), 0.0)
    got = await _pull(_node(), MatrixPayload(dirty), 0.0)
    assert want is not None and got is not None
    np.testing.assert_allclose(np.asarray(got.payload), np.asarray(want.payload), atol=1e-7)
    with pytest.raises(ValueError, match="N x 3"):
        await _pull(_node(), MatrixPayload(np.zeros((10, 4), dtype=np.float32)), 0.0)


async def test_a_colour_of_any_model_is_read_as_its_srgb() -> None:
    picture = _cells((RED, 100), (BLUE, 44))
    frame = await _pull(_node(), OklchColorPayload(convert(picture, "srgb", "oklch")), 0.0)
    assert frame is not None
    np.testing.assert_allclose(np.asarray(frame.payload), measure(picture, 0.07).data, atol=1e-5)


async def test_an_empty_picture_changes_nothing() -> None:
    node = _node()
    first = await _pull(node, RgbColorPayload(_cells((RED, 144))), 1.0)
    empty = await _pull(node, MatrixPayload(np.zeros((0, 3), np.float32)), 2.0, 1)
    assert first is not None and empty is not None
    assert empty.timestamp == 1.0 and np.array_equal(np.asarray(empty.payload), np.asarray(first.payload))
    assert await _pull(_node(), MatrixPayload(np.zeros((0, 3), np.float32)), 2.0) is None


async def test_a_reload_takes_a_new_min_saturation_from_the_next_picture_on() -> None:
    bluish = (0.45, 0.5, 0.55)  # chroma over lightness 0.042
    node = _node()
    first = await _pull(node, RgbColorPayload(_cells((bluish, 10))), 1.0)
    node.update_config(HueHistogramNode.Config(id="hist", min_saturation=0.02))
    again = await _pull(node, None, 0.0, 1)  # the same picture: the held table
    assert first is not None and again is not None
    assert np.array_equal(np.asarray(again.payload), np.asarray(first.payload))
    assert float(np.asarray(again.payload)[360, 0]) == pytest.approx(1.0)  # neutral
    later = await _pull(node, RgbColorPayload(_cells((bluish, 10))), 2.0, 2)
    assert later is not None and float(np.asarray(later.payload)[360, 0]) == 0.0  # now coloured
