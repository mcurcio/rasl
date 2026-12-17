"""Color ports take a plain k x 3 matrix as sRGB, and frames merged from colors keep their model.

Owner, 2026-12-05 (guidance): "Parent types may be implicitly coerced into a more specific
type that inherits from it": a plain matrix feeds every "any color" port, 3 columns wide
(errata E6). A frame a port builds from several sources keeps the sources' model, at any
port, and colors of different models cannot share a color port (errata E7). A port may take
a few models (owner, 2026-12-08: "an input type can enumerate multiple types. It's ok for an
input to say something like rgb|oklab"): a color of one of them feeds it, any other is refused
when the graph is built. Each test builds a config with ``parse_config`` and ticks it as rasl
runs it (``tests.runtime.ticking``).
"""

from __future__ import annotations

import numpy as np
import pytest

from rasl.color import ColorPayload, HslColorPayload, OklabColorPayload, RgbColorPayload
from rasl.config.build import parse_config
from rasl.config.document import ConfigError
from rasl.graph.errors import CoercionError
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.runtime import Runtime
from rasl.signal import MatrixPayload
from tests.runtime.ticking import ticking


@node("TestRgbOrOklab")
class _RgbOrOklab(BaseNode):
    """A node whose input takes sRGB or OKLab colours (rgb|oklab) and passes them on as they came."""

    class Config(TransformNodeConfig):
        """No settings."""

    inputs = PortGroup.inputs(input=InputPortSpec((RgbColorPayload, OklabColorPayload)))
    outputs = PortGroup.outputs(out=OutputPortSpec(ColorPayload, same_as="input"))

    async def pull(self, tick: TickContext) -> None:
        """Write the input frame as it came."""
        frame = self.inputs.input.read()
        if frame is not None:
            self.outputs.out.write(frame.detach())


@node("TestAnyColor")
class _AnyColor(BaseNode):
    """A node whose output is the generic colour type: it passes on a colour of any model, as it came."""

    class Config(TransformNodeConfig):
        """No settings."""

    inputs = PortGroup.inputs(input=InputPortSpec(ColorPayload))
    outputs = PortGroup.outputs(out=OutputPortSpec(ColorPayload, count=1))

    async def pull(self, tick: TickContext) -> None:
        """Write the input frame as it came."""
        frame = self.inputs.input.read()
        if frame is not None:
            self.outputs.out.write(frame.detach())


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
async def test_a_plain_k_x_3_matrix_feeds_crossfade_as_srgb() -> None:
    runtime = await _ticked(
        _graph(
            MATRIX,
            SELECT,
            "node Crossfade fade { seconds 0; connect m input0; connect m input1; connect sel selector; }",
            SINK.format(source="fade"),
        )
    )
    fade = runtime.plan.nodes["fade"]
    for port in (fade.inputs.input0, fade.inputs.input1):
        frame = port.read()
        assert frame is not None and type(frame.payload) is RgbColorPayload
        np.testing.assert_array_equal(np.asarray(frame.payload), [[1, 0, 0], [0, 0, 1]])
    out = runtime.executor.latest[("fade", "out")]
    np.testing.assert_allclose(
        np.asarray(ColorPayload.coerce(out.payload).to_model(RgbColorPayload)),
        [[1, 0, 0], [0, 0, 1]],
        atol=1e-5,
    )


@pytest.mark.parametrize(
    "source",
    [
        "node literal src matrix [[1, 0, 0], [0, 0, 1]];",
        "node Waveform src { output_channels 3; fps 10; }",
    ],
)
def test_a_plain_matrix_into_lift_is_refused_at_build(source: str) -> None:
    # Lift takes the models whose light it scales in their own space: a plain matrix names none of them
    with pytest.raises(ConfigError, match="does not accept"):
        parse_config(_graph(source, "node Lift full { connect src; }"))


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


def test_colors_of_two_models_merged_into_one_color_port_are_refused_when_the_config_loads() -> None:
    # Accent passes nothing on and takes no plain matrix: its input program could not build the frame
    with pytest.raises(
        ConfigError, match=r"b\.out brings RgbColorPayload to pick\.input.*one model only"
    ) as caught:
        parse_config(
            _graph(
                _hsl("a", 0.1, 1, 0.5),
                "node literal b color:srgb [[0, 0, 1]];",
                "node Accent pick { connect a input[0~1]; connect b input[1~2]; }",
                SINK.format(source="pick"),
            )
        )
    assert (caught.value.line, caught.value.column) == (4, 45)  # the second connect


def test_a_color_merged_with_a_plain_matrix_into_a_color_port_is_refused_when_the_config_loads() -> None:
    with pytest.raises(ConfigError, match=r"b\.out brings MatrixPayload to pick\.input.*one model only"):
        parse_config(
            _graph(
                _hsl("a", 0.1, 1, 0.5),
                "node literal b matrix [[0, 0, 1]];",
                "node Accent pick { connect a input[0~1]; connect b input[1~2]; }",
                SINK.format(source="pick"),
            )
        )


def test_colors_of_two_models_merged_into_a_port_of_some_models_are_refused_when_the_config_loads() -> None:
    # Each is a model Lift takes (srgb, oklab); together they share none
    with pytest.raises(ConfigError, match=r"b\.out brings OklabColorPayload to soft\.input.*one model only"):
        parse_config(
            _graph(
                "node literal a color:srgb [[1, 0, 0]];",
                "node literal b color:oklab [[0.5, 0.1, 0.0]];",
                "node literal lvl matrix [[0.5]];",
                "node Lift soft { connect a input[0~1]; connect b input[1~2]; connect lvl level; }",
                SINK.format(source="soft"),
            )
        )


def test_colors_of_two_models_merged_into_a_matrix_port_that_passes_nothing_on_load() -> None:
    # Energy reads its rows as plain numbers and writes a measure of them: any mix is taken
    parse_config(
        _graph(
            _hsl("a", 0.1, 1, 0.5),
            "node literal b color:srgb [[0, 0, 1]];",
            "node Energy e { connect a input[0~1]; connect b input[1~2]; }",
            SINK.format(source="e.energy"),
        )
    )


@pytest.mark.asyncio
async def test_a_source_whose_model_is_known_only_as_it_runs_is_refused_on_its_first_frame() -> None:
    # TestAnyColor's output is the generic colour type: its model is not known when the config loads
    runtime = await _ticked(
        _graph(
            _hsl("hsl", 0.1, 1, 0.5),
            "node TestAnyColor a { connect hsl; }",
            "node literal b color:srgb [[0, 0, 1]];",
            "node Accent pick { connect a input[0~1]; connect b input[1~2]; }",
            SINK.format(source="pick"),
        )
    )
    assert ("pick", "out") not in runtime.executor.latest  # the node failed on the frame
    program = runtime.plan.input_programs[("pick", "input")]
    with pytest.raises(CoercionError, match=r"different models.*cannot share pick\.input") as caught:
        program.populate(tick=9, resolve=runtime.executor._resolve)
    assert (caught.value.target.node, caught.value.target.port) == ("pick", "input")


@pytest.mark.asyncio
async def test_a_port_of_some_models_takes_a_literal_and_a_color_node_of_one_of_them() -> None:
    runtime = await _ticked(
        _graph(
            "node literal lab color:oklab [[0.5, 0.1, 0.0]];",
            "node literal pic color:hsl [[0.5, 1, 0.5]];",
            "node Color rgb rgb { connect pic; }",
            "node TestRgbOrOklab a { connect lab; }",
            "node TestRgbOrOklab b { connect rgb; }",
            SINK.format(source="a"),
            SINK.format(source="b").replace("out", "out2", 1),
        )
    )
    for name, want in (("a", OklabColorPayload), ("b", RgbColorPayload)):
        frame = runtime.plan.nodes[name].inputs.input.read()
        assert frame is not None and type(frame.payload) is want


@pytest.mark.parametrize(
    "source",
    [
        "node literal src color:hsl [[0.5, 1, 0.5]];",
        "node literal pic color:srgb [[1, 0, 0]]; node Color src hsl { connect pic; }",
        "node literal src matrix [[1, 0, 0]];",
    ],
)
def test_a_port_of_some_models_refuses_any_other_model_and_a_plain_matrix_at_build(source: str) -> None:
    with pytest.raises(ConfigError, match="does not accept"):
        parse_config(_graph(source, "node TestRgbOrOklab a { connect src; }"))


@pytest.mark.asyncio
async def test_rows_of_one_model_sliced_into_a_port_of_some_models_keep_the_model() -> None:
    runtime = await _ticked(
        _graph(
            "node literal lab color:oklab [[0.5, 0.1, 0.0], [0.7, 0.0, 0.2]];",
            "node TestRgbOrOklab a { connect lab[1~2] input[0~1]; connect lab[0~1] input[1~2]; }",
            SINK.format(source="a"),
        )
    )
    frame = runtime.plan.nodes["a"].inputs.input.read()
    assert frame is not None and type(frame.payload) is OklabColorPayload
    np.testing.assert_allclose(np.asarray(frame.payload), [[0.7, 0.0, 0.2], [0.5, 0.1, 0.0]], atol=1e-6)


@pytest.mark.asyncio
async def test_rows_of_one_model_merged_into_a_matrix_port_keep_the_model_through_a_pass_through() -> None:
    runtime = await _ticked(
        _graph(
            "node literal lab color:oklab [[0.5, 0.1, 0.0], [0.7, 0.0, 0.2]];",
            "node Smooth soft { smooth_period 0ms; connect lab[1~2] input[0~1]; connect lab[0~1] input[1~2]; }",
            SINK.format(source="soft"),
        )
    )
    frame = runtime.plan.nodes["soft"].inputs.input.read()
    assert frame is not None and type(frame.payload) is OklabColorPayload
    assert type(runtime.executor.latest[("soft", "output")].payload) is OklabColorPayload


@pytest.mark.parametrize(
    "other",
    ["node literal b color:srgb [[0, 0, 1]];", "node literal b matrix [[0, 0, 1]];"],
)
def test_colours_of_two_models_or_a_colour_and_plain_rows_into_a_port_a_pass_through_follows_are_refused_at_build(
    other: str,
) -> None:
    config = _graph(
        _hsl("a", 0.1, 1, 0.5),
        other,
        "node Smooth soft { smooth_period 0ms; connect a input[0~1]; connect b input[1~2]; }",
        SINK.format(source="soft"),
    )
    with pytest.raises(ConfigError, match=r"b\.out brings .* to soft\.input.*one model only"):
        parse_config(config)


@pytest.mark.asyncio
async def test_rows_of_two_models_merged_into_a_port_that_reads_plain_numbers_arrive_as_a_plain_matrix() -> (
    None
):
    runtime = await _ticked(
        _graph(
            _hsl("a", 0.1, 1, 0.5),
            "node literal b color:srgb [[0, 0, 1]];",
            "node ConsoleSink soft { fps 10; connect a dmx[0~1]; connect b dmx[1~2]; }",
        )
    )
    frame = runtime.plan.nodes["soft"].inputs.dmx.read()
    assert frame is not None and type(frame.payload) is MatrixPayload
    np.testing.assert_allclose(np.asarray(frame.payload), [[0.1, 1, 0.5], [0, 0, 1]], atol=1e-6)
