"""Lift: colours raised to full brightness, hue and saturation kept."""

from __future__ import annotations

import numpy as np
import pytest

from rasl.color import HslColorPayload, OklabColorPayload, RgbColorPayload, convert
from rasl.graph.node import TickContext
from rasl.nodes.color.lift import LiftNode
from rasl.signal import Frame, MatrixPayload, PayloadCoercionError

RED, BLUE = (1.0, 0.0, 0.0), (0.0, 0.0, 1.0)


def _lch(srgb: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    """OKLCH hue in degrees and chroma over lightness of each sRGB row."""
    lab = convert(np.asarray(srgb, dtype=np.float32).reshape(-1, 3), "srgb", "oklab").astype(np.float64)
    return np.degrees(np.arctan2(lab[:, 2], lab[:, 1])) % 360.0, np.hypot(lab[:, 1], lab[:, 2]) / lab[:, 0]


async def _lift(payload: object | None, stamp: float = 0.0) -> Frame | None:
    node = LiftNode(LiftNode.Config(id="lift"))
    if payload is not None:
        node.inputs.input._write(Frame(topic="t", timestamp=stamp, payload=payload))  # type: ignore[arg-type]
    await node.pull(TickContext(tick=0, t=0.0, dt=0.025, wall_time=7.0))
    return node.outputs.out._publish()


async def test_colours_come_out_at_full_brightness_with_their_hue() -> None:
    dark_red, dark_blue, pastel = (0.35, 0.0, 0.0), (0.0, 0.0, 0.4), (0.6, 0.45, 0.4)
    frame = await _lift(RgbColorPayload(np.array([dark_red, dark_blue, pastel], np.float32)), 4.5)
    assert frame is not None and isinstance(frame.payload, RgbColorPayload) and frame.timestamp == 4.5
    out = np.asarray(frame.payload)
    np.testing.assert_allclose(out[:2], [RED, BLUE], atol=1e-3)
    assert out.max(axis=1) == pytest.approx([1.0, 1.0, 1.0], abs=1e-4)
    hue, sat = _lch(out[2:])
    want_hue, want_sat = _lch(np.asarray([pastel]))
    assert hue[0] == pytest.approx(want_hue[0], abs=0.5)
    assert sat[0] == pytest.approx(want_sat[0], abs=1e-3)


async def test_in_gamut_colours_keep_hue_and_chroma_over_lightness() -> None:
    rng = np.random.default_rng(8)
    srgb = rng.uniform(0.15, 0.85, (200, 3)).astype(np.float32)
    frame = await _lift(MatrixPayload(srgb))  # a plain matrix is taken as sRGB
    assert frame is not None
    out = np.asarray(frame.payload)
    assert out.max(axis=1) == pytest.approx(np.ones(200), abs=1e-4)
    hue, sat = _lch(out)
    want_hue, want_sat = _lch(srgb)
    vivid = want_sat > 0.02  # a hue to keep
    assert np.abs((hue - want_hue + 180.0) % 360.0 - 180.0)[vivid].max() < 0.5
    assert np.abs(sat - want_sat).max() < 1e-3


async def test_nothing_above_1_is_clipped_before_scaling_and_negatives_go_to_0() -> None:
    # A bright OKLab colour (sRGB channel over 1) keeps its hue; an out-of-gamut one loses its negatives
    lab = np.array([[0.9, 0.2, 0.1], [0.6, -0.3, 0.05]], np.float32)
    frame = await _lift(OklabColorPayload(lab))
    assert frame is not None
    out = np.asarray(frame.payload)
    assert out.max(axis=1) == pytest.approx([1.0, 1.0], abs=1e-4) and out.min() >= 0.0
    hue, _ = _lch(out[:1])
    assert hue[0] == pytest.approx(np.degrees(np.arctan2(0.1, 0.2)), abs=0.5)


async def test_black_and_nan_rows_come_out_black_and_any_model_works() -> None:
    frame = await _lift(MatrixPayload(np.array([[0, 0, 0], [np.nan, 0.5, 0.5], [0.2, 0.1, 0.05]], np.float32)))
    assert frame is not None
    out = np.asarray(frame.payload)
    assert np.array_equal(out[:2], np.zeros((2, 3))) and out[2].max() == pytest.approx(1.0, abs=1e-4)
    frame = await _lift(OklabColorPayload(np.array([[0.0, 0.1, 0.1], [0.5, 0.0, 0.0]], np.float32)))
    assert frame is not None
    np.testing.assert_allclose(np.asarray(frame.payload), [[0, 0, 0], [1, 1, 1]], atol=1e-4)  # L = 0 is black
    frame = await _lift(HslColorPayload(np.array([[0.0, 1.0, 0.2]], np.float32)))  # a dark red, as HSL
    assert frame is not None
    np.testing.assert_allclose(np.asarray(frame.payload), [RED], atol=1e-3)


async def test_nothing_is_written_without_a_frame_and_another_shape_is_refused() -> None:
    assert await _lift(None) is None
    # The one coercion of a plain matrix into a color: 3 columns, taken as sRGB
    with pytest.raises(PayloadCoercionError, match="MatrixPayload of 4 columns cannot be made a ColorPayload"):
        await _lift(MatrixPayload(np.zeros((2, 4), np.float32)))


async def test_a_nan_row_converted_from_another_model_comes_out_black_without_a_warning() -> None:
    import warnings

    with warnings.catch_warnings():
        warnings.simplefilter("error")
        frame = await _lift(HslColorPayload(np.array([[np.nan, 1.0, 0.2], [0.0, 1.0, 0.2]], np.float32)))
    assert frame is not None
    np.testing.assert_allclose(np.asarray(frame.payload), [(0, 0, 0), RED], atol=1e-3)
