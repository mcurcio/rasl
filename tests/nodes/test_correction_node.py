"""ColorCorrectionNode, pulled as the runtime pulls it: colours of any model in, k x 3 device levels out."""

from __future__ import annotations

import numpy as np
import pytest

from rasl.color import HsbkColorPayload, LinearRgbColorPayload, OklabColorPayload, RgbColorPayload, color_rows
from rasl.config.build import parse_config
from rasl.config.document import ConfigError
from rasl.graph.node import TickContext, get_outputs
from rasl.nodes.color.correction_node import ColorCorrectionNode
from rasl.signal import Frame, LevelsPayload, MatrixPayload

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
        assert type(out) is LevelsPayload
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

    async def test_a_four_component_model_is_converted(self) -> None:
        hsbk = HsbkColorPayload(np.array([[0.0, 1.0, 1.0, 0.5]], dtype=np.float32))
        out = await _correct(hsbk, gamma=1.0)
        assert out.data.shape == (1, 3)
        assert out.data[0, 0] == pytest.approx(1.0, abs=1e-3)

    @pytest.mark.parametrize("gamma", [1.0, 1.2, 2.2])
    async def test_the_output_is_plain_device_levels_at_every_gamma(self, gamma: float) -> None:
        srgb = RgbColorPayload(np.array([[0.5, 0.25, 1.0], [0.1, 0.9, 0.0]], dtype=np.float32))
        linear = color_rows(srgb, LinearRgbColorPayload)
        out = await _correct(srgb, gamma=gamma)
        assert type(out) is LevelsPayload  # no colour model: not an sRGB label at gamma 1
        np.testing.assert_allclose(out.data, np.clip(linear, 0, 1) ** (1 / gamma), atol=1e-6)

    @pytest.mark.parametrize(
        "payload",
        [
            HsbkColorPayload(np.array([[0.3, 0.7, 0.8, 0.5]], dtype=np.float32)),
            OklabColorPayload(np.array([[0.6, 0.05, -0.08]], dtype=np.float32)),
        ],
        ids=["hsbk", "oklab"],
    )
    async def test_other_models_are_converted_to_linear_light_on_input(self, payload) -> None:
        out = await _correct(payload, gamma=1.0)
        np.testing.assert_allclose(
            out.data, np.clip(color_rows(payload, LinearRgbColorPayload), 0, 1), atol=1e-5
        )


def test_in_a_graph_it_declares_k_x_3_device_levels() -> None:
    plan = parse_config(
        """
graph {
    node literal pic color:oklab [[0.6, 0.05, -0.08], [0.3, 0.0, 0.0]];
    node ColorCorrection cc { gamma 1.0; connect pic; }
    node ConsoleSink out { fps 10; connect cc; }
}
"""
    )
    spec = get_outputs(plan.nodes["cc"]).get("out").spec
    assert spec.resolve_payload_types() == (LevelsPayload,) and spec.components == 3
    assert plan.output_counts[("cc", "out")] == 2


def test_a_one_column_waveform_is_refused_at_load() -> None:
    with pytest.raises(ConfigError, match=r"Component mismatch: wave\.out emits 1 columns, but cc\.input"):
        parse_config(
            """
graph {
    node Waveform wave { output_channels 3; fps 10; }
    node ColorCorrection cc { connect wave; }
    node ConsoleSink out { fps 10; connect cc; }
}
"""
        )


@pytest.mark.parametrize(
    "reader",
    [
        "node Color c oklab { connect cc; }",
        "node Color c hsl { connect cc; }",
        "node Lift c { connect cc; }",
        'node LifxSink c { target "192.0.2.9"; connect cc; }',
    ],
    ids=["Color oklab", "Color hsl", "Lift", "LifxSink"],
)
def test_its_device_levels_are_refused_at_load_by_every_node_that_would_read_them_as_a_colour(
    reader: str,
) -> None:
    """A Color node labels a plain matrix with its model, and a colour port reads one as sRGB: device levels are
    neither, so the chain is refused when the config loads, never sent with wrong colours."""
    with pytest.raises(ConfigError, match=r"cc\.out emits LevelsPayload, but c\.\w+ does not accept it"):
        parse_config(
            "graph {\n    node literal pic color:srgb [[0.8, 0.2, 0.1], [0.1, 0.5, 0.9]];\n"
            f"    node ColorCorrection cc {{ gamma 1; connect pic; }}\n    {reader}\n"
            "    node ConsoleSink out { fps 10; connect c; }\n}\n"
        )


def test_its_device_levels_feed_a_node_that_takes_any_matrix_and_a_plain_matrix_still_feeds_color() -> None:
    plan = parse_config(
        "graph {\n    node literal pic color:srgb [[0.8, 0.2, 0.1]];\n    node literal m matrix [[0.8, 0.2, 0.1]];\n"
        "    node ColorCorrection cc { gamma 1; connect pic; }\n"
        "    node Math x { operation multiply; constant_b 1; connect cc a; }\n"
        "    node Color c oklab { connect m; }\n"
        "    node ConsoleSink out { fps 10; connect x; }\n    node ConsoleSink out2 { fps 10; connect c; }\n}\n"
    )
    assert plan.output_types[("c", "color")].__name__ == "OklabColorPayload"
