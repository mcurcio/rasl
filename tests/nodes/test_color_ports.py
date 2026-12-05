"""Color ports take a plain k x 3 matrix as sRGB, and frames merged from colors keep their model.

Owner, 2026-12-05 (guidance): "Parent types may be implicitly coerced into a more specific
type that inherits from it": a plain matrix feeds every "any color" port, 3 columns wide
(errata E6). A frame a port builds from several sources keeps the sources' model, and
colors of different models cannot share a port (errata E7). Each test builds a config
with ``parse_config`` and ticks it as rasl runs it (``tests.runtime.ticking``).
"""

from __future__ import annotations

import numpy as np
import pytest

from rasl.color import HslColorPayload, RgbColorPayload
from rasl.config.build import parse_config
from rasl.config.document import ConfigError
from rasl.graph.errors import CoercionError
from rasl.runtime import Runtime
from tests.runtime.ticking import ticking

MATRIX = "node literal m matrix [[1, 0, 0], [0, 0, 1]];"
SELECT = "node literal sel matrix [[0]];"
SINK = "node ConsoleSink out {{ fps 10; connect {source}; }}"


def _graph(*nodes: str) -> str:
    return "graph {\n" + "\n".join(f"    {n}" for n in nodes) + "\n}\n"


def _hsl(node_id: str, h: float, s: float, lightness: float) -> str:
    return (
        f"node Compose {node_id} {{ ports {{ h; s; l; }} output_type color:hsl; output_channels 1; "
        f"fill h {h}; fill s {s}; fill l {lightness}; }}"
    )


async def _ticked(config: str) -> Runtime:
    """The runtime of ``config`` after two ticks."""
    runtime = Runtime(parse_config(config))
    async with ticking(runtime) as ticker:
        await ticker.tick(0.0)
        await ticker.tick(0.1)
    return runtime


@pytest.mark.asyncio
async def test_a_plain_k_x_3_matrix_feeds_crossfade_and_lift_as_srgb() -> None:
    runtime = await _ticked(
        _graph(
            MATRIX,
            SELECT,
            "node Crossfade fade { seconds 0; connect m input0; connect m input1; connect sel selector; }",
            "node Lift full { connect m; }",
            SINK.format(source="fade"),
            SINK.format(source="full").replace("out", "out2", 1),
        )
    )
    fade, full = runtime.plan.nodes["fade"], runtime.plan.nodes["full"]
    for port in (fade.inputs.input0, fade.inputs.input1, full.inputs.input):
        frame = port.read()
        assert frame is not None and type(frame.payload) is RgbColorPayload
        np.testing.assert_array_equal(np.asarray(frame.payload), [[1, 0, 0], [0, 0, 1]])
    out = runtime.executor.latest[("fade", "out")]
    np.testing.assert_allclose(np.asarray(out.payload.to_model(RgbColorPayload)), [[1, 0, 0], [0, 0, 1]], atol=1e-5)
    np.testing.assert_allclose(np.asarray(runtime.executor.latest[("full", "out")].payload), [[1, 0, 0], [0, 0, 1]], atol=1e-5)


def test_a_one_column_waveform_into_lift_is_refused_at_build() -> None:
    with pytest.raises(ConfigError, match="Component mismatch"):
        parse_config(_graph("node Waveform wave { output_channels 3; fps 10; }", "node Lift full { connect wave; }"))


@pytest.mark.parametrize("reader", ["node Lift r { connect hist; }", "node Accent r { connect hist; }"])
def test_a_hue_table_into_lift_or_accent_is_refused_at_build(reader: str) -> None:
    config = _graph(
        "node literal pic color:srgb [[1, 0, 0]];",
        "node HueHistogram hist { connect pic; }",
        reader,
    )
    with pytest.raises(ConfigError, match="does not accept"):
        parse_config(config)


@pytest.mark.asyncio
async def test_two_hsl_sources_merged_into_one_color_port_stay_hsl() -> None:
    runtime = await _ticked(
        _graph(
            _hsl("a", 0.1, 1, 0.5),
            _hsl("b", 0.6, 0.5, 0.25),
            "node literal other color:hsl [[0, 0, 0], [0, 0, 0]];",
            SELECT,
            "node Crossfade fade { seconds 0; connect a input0[0~1]; connect b input0[1~2]; "
            "connect other input1; connect sel selector; }",
            SINK.format(source="fade"),
        )
    )
    frame = runtime.plan.nodes["fade"].inputs.input0.read()
    assert frame is not None and type(frame.payload) is HslColorPayload
    np.testing.assert_allclose(np.asarray(frame.payload), [[0.1, 1, 0.5], [0.6, 0.5, 0.25]])
    out = runtime.executor.latest[("fade", "out")]
    np.testing.assert_allclose(np.asarray(out.payload), [[0.1, 1, 0.5], [0.6, 0.5, 0.25]], atol=1e-6)


@pytest.mark.asyncio
async def test_colors_of_two_models_merged_into_one_color_port_are_refused_naming_it() -> None:
    runtime = await _ticked(
        _graph(
            _hsl("a", 0.1, 1, 0.5),
            "node literal b color:srgb [[0, 0, 1]];",
            "node literal other color:hsl [[0, 0, 0], [0, 0, 0]];",
            SELECT,
            "node Crossfade fade { seconds 0; connect a input0[0~1]; connect b input0[1~2]; "
            "connect other input1; connect sel selector; }",
            SINK.format(source="fade"),
        )
    )
    assert ("fade", "out") not in runtime.executor.latest  # the node failed on the frame
    program = runtime.plan.input_programs[("fade", "input0")]
    with pytest.raises(CoercionError, match=r"different models.*cannot share fade\.input0") as caught:
        program.populate(tick=9, resolve=runtime.executor._resolve)
    assert (caught.value.target.node, caught.value.target.port) == ("fade", "input0")


@pytest.mark.asyncio
async def test_a_color_merged_with_a_plain_matrix_into_a_color_port_is_refused() -> None:
    runtime = await _ticked(
        _graph(
            _hsl("a", 0.1, 1, 0.5),
            "node literal b matrix [[0, 0, 1]];",
            "node literal other color:hsl [[0, 0, 0], [0, 0, 0]];",
            SELECT,
            "node Crossfade fade { seconds 0; connect a input0[0~1]; connect b input0[1~2]; "
            "connect other input1; connect sel selector; }",
            SINK.format(source="fade"),
        )
    )
    program = runtime.plan.input_programs[("fade", "input0")]
    with pytest.raises(CoercionError, match=r"cannot share fade\.input0"):
        program.populate(tick=9, resolve=runtime.executor._resolve)
