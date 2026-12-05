"""Accent: a picture's most colourful cell that is not dark."""

from __future__ import annotations

import numpy as np
import pytest

from rasl.color import OklchColorPayload, RgbColorPayload, convert
from rasl.graph.node import TickContext
from rasl.nodes.color import accent as accent_module
from rasl.nodes.color.accent import AccentNode
from rasl.signal import Frame, MatrixPayload
from tests.color.test_hue_table import _cells

GREY, MAGENTA = (0.5, 0.5, 0.5), (1.0, 0.0, 1.0)


def _chroma(srgb: np.ndarray) -> np.ndarray:
    lab = convert(np.asarray(srgb, dtype=np.float32).reshape(-1, 3), "srgb", "oklab")
    return np.hypot(lab[:, 1], lab[:, 2])


async def _pull(node: AccentNode, payload: object | None, stamp: float = 0.0, tick: int = 0) -> Frame | None:
    if payload is not None:
        node.inputs.input._write(Frame(topic="t", timestamp=stamp, payload=payload))  # type: ignore[arg-type]
    await node.pull(TickContext(tick=tick, t=float(tick), dt=0.025, wall_time=40.0 + tick))
    return node.outputs.out._publish()


async def _accent(cells: np.ndarray) -> np.ndarray:
    frame = await _pull(AccentNode(AccentNode.Config(id="accent")), RgbColorPayload(cells))
    assert frame is not None and isinstance(frame.payload, RgbColorPayload)
    out = np.asarray(frame.payload)
    assert out.shape == (1, 3)
    return out[0]


async def test_accent_is_the_most_saturated_cell_that_is_not_dark() -> None:
    dark_blue = (0.0, 0.0, 0.09)  # very saturated, largest channel under 0.11
    soft_red = (0.8, 0.3, 0.3)
    picture = _cells((GREY, 100), (dark_blue, 30), (soft_red, 13), (MAGENTA, 1))
    assert np.allclose(await _accent(picture), MAGENTA)
    assert np.allclose(await _accent(picture[:-1]), soft_red)
    assert np.allclose(await _accent(_cells(((0.02, 0.02, 0.02), 10), (dark_blue, 1))), dark_blue)  # all dark


async def test_a_dark_cell_loses_the_accent_to_a_duller_bright_one() -> None:
    dark_blue = (0.0, 0.0, 0.1)
    pinkish_grey = (0.55, 0.5, 0.5)
    assert _chroma(np.asarray([dark_blue]))[0] > 2 * _chroma(np.asarray([pinkish_grey]))[0]
    assert np.allclose(await _accent(_cells((GREY, 100), (pinkish_grey, 40), (dark_blue, 4))), pinkish_grey)


async def test_the_accent_is_as_read_clipped_with_nan_as_0_and_any_model_works() -> None:
    cells = np.array([[1.7, -0.2, 0.4], [np.nan, 0.5, 0.5], [0.5, 0.5, 0.5]], np.float32)
    frame = await _pull(AccentNode(AccentNode.Config(id="accent")), MatrixPayload(cells))
    assert frame is not None
    np.testing.assert_allclose(np.asarray(frame.payload), [[1.0, 0.0, 0.4]])
    picture = _cells((GREY, 10), (MAGENTA, 1))
    frame = await _pull(AccentNode(AccentNode.Config(id="accent")), OklchColorPayload(convert(picture, "srgb", "oklch")))
    assert frame is not None
    np.testing.assert_allclose(np.asarray(frame.payload), [MAGENTA], atol=1e-4)
    with pytest.raises(ValueError, match="N x 3"):
        await _pull(AccentNode(AccentNode.Config(id="accent")), MatrixPayload(np.zeros((4, 2), np.float32)))


async def test_stamped_with_the_picture_written_every_pull_and_a_re_read_recomputes_nothing(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls = []
    real = accent_module.accent
    monkeypatch.setattr(accent_module, "accent", lambda cells: calls.append(cells) or real(cells))
    node = AccentNode(AccentNode.Config(id="accent"))
    assert await _pull(node, None) is None  # nothing before a picture
    first = await _pull(node, RgbColorPayload(_cells((GREY, 10), (MAGENTA, 1))), 6.0, 1)
    assert first is not None and first.timestamp == 6.0
    for n in range(4):
        again = await _pull(node, None, 0.0, n + 2)
        assert again is not None and again.timestamp == 6.0
        assert np.array_equal(np.asarray(again.payload), np.asarray(first.payload))
    assert len(calls) == 1
    empty = await _pull(node, MatrixPayload(np.zeros((0, 3), np.float32)), 7.0, 9)  # an empty picture: nothing new
    assert empty is not None and empty.timestamp == 6.0
