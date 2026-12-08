"""ColorCorrectionNode, pulled as the runtime pulls it."""

from __future__ import annotations

import numpy as np
import pytest

from rasl.color import HsbkColorPayload, LinearRgbColorPayload, RgbColorPayload
from rasl.graph.node import TickContext
from rasl.nodes.color.correction_node import ColorCorrectionNode
from rasl.signal import Frame, MatrixPayload

TICK = TickContext(tick=0, t=0.0, dt=0.0, wall_time=0.0)


def _frame(payload) -> Frame:
    return Frame(topic="test", timestamp=0.0, payload=payload)


async def _correct(payload, **config):
    node = ColorCorrectionNode(ColorCorrectionNode.Config(id="c", **config))
    node.inputs.input._write(_frame(payload))
    await node.pull(TICK)
    out = node.outputs.out._publish()
    node.inputs.input._clear()
    return out.payload


class TestColorCorrectionPull:
    @pytest.mark.parametrize("pixels", [1, 2, 3, 7])
    async def test_any_number_of_pixels(self, pixels: int) -> None:
        data = np.full((pixels, 3), 0.5, dtype=np.float32)
        out = await _correct(LinearRgbColorPayload(data), gamma=2.0)
        assert isinstance(out, RgbColorPayload)
        np.testing.assert_allclose(out.data, np.full((pixels, 3), 0.5**0.5), atol=1e-5)

    async def test_channel_scale_and_brightness_apply_in_linear_light(self) -> None:
        data = np.array([[0.8, 0.8, 0.8], [0.2, 0.4, 0.6]], dtype=np.float32)
        out = await _correct(
            LinearRgbColorPayload(data), gamma=1.0, r_scale=0.5, g_scale=1.0, b_scale=0.25, brightness=0.5
        )
        np.testing.assert_allclose(out.data, data * [0.5, 1.0, 0.25] * 0.5, atol=1e-6)

    async def test_saturation_zero_gives_grey_at_the_pixel_luminance(self) -> None:
        data = np.array([[1.0, 0.0, 0.0]], dtype=np.float32)
        out = await _correct(LinearRgbColorPayload(data), gamma=1.0, saturation=0.0)
        np.testing.assert_allclose(out.data, [[0.2126, 0.2126, 0.2126]], atol=1e-6)

    async def test_srgb_input_is_linearised_first(self) -> None:
        srgb = RgbColorPayload(np.array([[0.5, 0.5, 0.5]], dtype=np.float32))
        linear = srgb.to_model(LinearRgbColorPayload).data
        out = await _correct(srgb, gamma=1.0)
        np.testing.assert_allclose(out.data, linear, atol=1e-6)

    async def test_a_plain_matrix_of_triplets_is_read_as_srgb(self) -> None:
        data = np.array([[0.5, 0.5, 0.5], [1.0, 0.0, 0.0]], dtype=np.float32)
        from_matrix = await _correct(MatrixPayload(data), gamma=2.2)
        from_srgb = await _correct(RgbColorPayload(data), gamma=2.2)
        np.testing.assert_allclose(from_matrix.data, from_srgb.data, atol=1e-6)

    async def test_a_matrix_that_is_not_triplets_passes_through(self) -> None:
        payload = MatrixPayload(np.array([[0.1, 0.2]], dtype=np.float32))
        out = await _correct(payload)
        # Passed on detached: same values, its own array (rasl-pd0.12)
        assert type(out) is MatrixPayload and out.data.tolist() == payload.data.tolist()
        assert not np.shares_memory(out.data, payload.data)

    async def test_a_four_component_model_is_converted(self) -> None:
        hsbk = HsbkColorPayload(np.array([[0.0, 1.0, 1.0, 0.5]], dtype=np.float32))
        out = await _correct(hsbk, gamma=1.0)
        assert out.data.shape == (1, 3)
        assert out.data[0, 0] == pytest.approx(1.0, abs=1e-3)
