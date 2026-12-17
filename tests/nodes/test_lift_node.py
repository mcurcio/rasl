"""Lift: each colour scaled in linear light, in its own model, so its largest sRGB channel is the level.

The node is pulled directly for its maths; the port claims (the models it takes, a level that is not fed) are
proved by building and ticking a config (``parse_config``, ``tests.runtime.ticking``).
"""

from __future__ import annotations

import math
import warnings

import numpy as np
import pytest

from rasl.color import LIGHT_TYPES, ColorPayload, OklabColorPayload, RgbColorPayload, convert
from rasl.config.build import parse_config
from rasl.config.document import ConfigError
from rasl.graph.node import BaseNode, SourceNodeConfig, TickContext, node
from rasl.graph.ports import OutputPortSpec, PortGroup
from rasl.nodes.color.lift import LiftNode
from rasl.runtime import Runtime
from rasl.signal import Frame, MatrixPayload
from tests.runtime.ticking import ticking

LEVELS = (1.0, 0.37, 0.05)

VIVID = np.array(
    [[0.8, 0.2, 0.1], [0.1, 0.6, 0.3], [0.2, 0.3, 0.9], [0.6, 0.45, 0.4], [0.35, 0.0, 0.0], [0.9, 0.85, 0.2]],
    np.float32,
)
"""In-gamut sRGB colours, each with a clear hue."""

# OKLab to linear sRGB, as Ottosson publishes it (https://bottosson.github.io/posts/oklab/): an independent reading
_LMS_OF_LAB = np.array(
    [
        [1.0, 0.3963377774, 0.2158037573],
        [1.0, -0.1055613458, -0.0638541728],
        [1.0, -0.0894841775, -1.2914855480],
    ]
)
_RGB_OF_LMS = np.array(
    [
        [4.0767416621, -3.3077115913, 0.2309699292],
        [-1.2684380046, 2.6097574011, -0.3413193965],
        [-0.0041960863, -0.7034186147, 1.7076147010],
    ]
)


def _linear_of_lab(lab: np.ndarray) -> np.ndarray:
    """Linear-light sRGB of OKLab rows, unclipped."""
    return (np.asarray(lab, np.float64) @ _LMS_OF_LAB.T) ** 3 @ _RGB_OF_LMS.T


def _lch(lab: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    """OKLCH hue (turns) and chroma over lightness of OKLab rows."""
    lab = np.asarray(lab, np.float64)
    return np.arctan2(lab[:, 2], lab[:, 1]) / (2 * math.pi) % 1.0, np.hypot(lab[:, 1], lab[:, 2]) / lab[:, 0]


def _payload(cls: type[ColorPayload], srgb: np.ndarray) -> ColorPayload:
    """``srgb`` rows converted to ``cls``'s model."""
    assert cls.model_name is not None
    return cls(convert(np.asarray(srgb, np.float32), "srgb", cls.model_name))  # type: ignore[call-arg]


async def _lift(payload: object | None, level: float | None = None, stamp: float = 0.0) -> Frame | None:
    """One pull of a new Lift with ``payload`` on ``input`` and, unless None, ``level`` (1 x 1) on ``level``."""
    lift = LiftNode(LiftNode.Config(id="lift"))
    if payload is not None:
        lift.inputs.input._write(Frame(topic="t", timestamp=stamp, payload=payload))  # type: ignore[arg-type]
    if level is not None:
        lift.inputs.level._write(
            Frame(topic="l", timestamp=stamp, payload=MatrixPayload(np.array([[level]], np.float32)))
        )
    await lift.pull(TickContext(tick=0, t=0.0, dt=0.025, wall_time=7.0))
    return lift.outputs.out._publish()


def test_lift_takes_exactly_the_models_whose_light_scales_in_their_own_space() -> None:
    assert [cls.model_name for cls in LIGHT_TYPES] == ["linear", "oklab", "oklch", "rec709_rgb_prime", "srgb"]


# --- 1. Each model passes through at the level, its hue and chroma over lightness kept -----------


@pytest.mark.asyncio
@pytest.mark.parametrize("cls", LIGHT_TYPES, ids=lambda cls: cls.model_name)
@pytest.mark.parametrize("level", LEVELS)
async def test_each_model_comes_out_in_its_own_model_at_the_level_with_its_hue(
    cls: type[ColorPayload], level: float
) -> None:
    payload = _payload(cls, VIVID)
    frame = await _lift(payload, level, stamp=4.5)
    assert frame is not None and type(frame.payload) is cls and frame.timestamp == 4.5
    model = cls.model_name
    assert model is not None
    out = np.asarray(frame.payload)
    assert convert(out, model, "srgb").max(axis=1) == pytest.approx(np.full(len(VIVID), level), abs=1e-5)
    hue, sat = _lch(convert(out, model, "oklab"))
    want_hue, want_sat = _lch(convert(np.asarray(payload), model, "oklab"))
    assert np.abs((hue - want_hue + 0.5) % 1.0 - 0.5).max() < 1e-5
    assert np.abs(sat - want_sat).max() < 1e-5


# --- 2. Brightness is scaled in linear light: at its own brightness a colour comes back ----------


@pytest.mark.asyncio
@pytest.mark.parametrize("screen", [(0.2, 0.1, 0.05), (0.5, 0.3, 0.1), (0.1, 0.05, 0.08)])
@pytest.mark.parametrize("cls", [RgbColorPayload, OklabColorPayload], ids=["srgb", "oklab"])
async def test_a_screen_colour_lifted_to_full_and_back_to_its_brightness_is_itself(
    screen: tuple[float, float, float], cls: type[ColorPayload]
) -> None:
    # The screen colour at full brightness, scaled in linear light by the sRGB transfer function (an independent
    # reading): (0.2, 0.1, 0.05) is (1.00, 0.59, 0.38), where scaling the encoded values would give (1, 0.5, 0.25)
    colour = np.array([screen], np.float64)
    linear = np.where(colour <= 0.04045, colour / 12.92, ((colour + 0.055) / 1.055) ** 2.4)
    linear /= linear.max()
    full_srgb = np.where(linear <= 0.0031308, 12.92 * linear, 1.055 * linear ** (1 / 2.4) - 0.055)
    assert cls.model_name is not None
    full = await _lift(_payload(cls, colour.astype(np.float32)), 1.0)
    assert full is not None
    np.testing.assert_allclose(
        convert(np.asarray(full.payload), cls.model_name, "srgb"), full_srgb, atol=1e-4
    )
    # Palette's slot colour is that full-brightness colour; lifted to the picture's brightness, max(c), it is c
    back = await _lift(_payload(cls, full_srgb.astype(np.float32)), max(screen))
    assert back is not None and type(back.payload) is cls
    np.testing.assert_allclose(convert(np.asarray(back.payload), cls.model_name, "srgb"), colour, atol=1e-4)


# --- 3. The level when nothing feeds it, level 0, and black or NaN rows ---------------------------


@pytest.mark.asyncio
async def test_with_no_level_frame_the_level_is_1() -> None:
    frame = await _lift(RgbColorPayload(np.array([[0.35, 0.0, 0.0], [0.0, 0.0, 0.4]], np.float32)))
    assert frame is not None
    np.testing.assert_allclose(np.asarray(frame.payload), [[1, 0, 0], [0, 0, 1]], atol=1e-5)


@pytest.mark.asyncio
@pytest.mark.parametrize("cls", LIGHT_TYPES, ids=lambda cls: cls.model_name)
async def test_level_0_and_black_and_nan_rows_come_out_as_the_models_black(cls: type[ColorPayload]) -> None:
    model = cls.model_name
    assert model is not None
    black = np.full(3, 16 / 255 if model == "rec709_rgb_prime" else 0.0)
    frame = await _lift(_payload(cls, VIVID), 0.0)
    assert frame is not None
    out = np.asarray(frame.payload)
    if model == "oklch":
        np.testing.assert_allclose(out[:, :2], 0.0, atol=1e-6)  # L and C 0; the hue is kept
    else:
        np.testing.assert_allclose(out, np.tile(black, (len(VIVID), 1)), atol=1e-6)
    zero = convert(
        np.zeros((1, 3), np.float32), "srgb", model
    )  # the model's own black (L = 0 in OKLab and OKLCH)
    rows = np.concatenate([zero, [[np.nan, 0.5, 0.5]], convert(VIVID[:1], "srgb", model)]).astype(np.float32)
    with warnings.catch_warnings():
        warnings.simplefilter("error")
        frame = await _lift(cls(rows), 0.8)  # type: ignore[call-arg]
    assert frame is not None
    out = np.asarray(frame.payload)
    if model == "oklch":
        np.testing.assert_allclose(out[:2, :2], 0.0, atol=1e-6)
    else:
        np.testing.assert_allclose(out[:2], np.tile(black, (2, 1)), atol=1e-6)
    assert convert(out[2:], model, "srgb").max() == pytest.approx(0.8, abs=1e-5)


_NO_LIGHT_ROWS = {
    "linear": [-0.01, -0.02, -0.005],
    "oklab": [-0.3, 0.0, 0.0],
    "oklch": [-0.3, 0.0, 0.2],
    "rec709_rgb_prime": [0.03, 0.02, 0.05],
    "srgb": [-0.1, -0.2, -0.05],
}
"""Per model, a row whose linear channels are all at or under 0 (under black; Rec. 709 below code 16)."""


@pytest.mark.asyncio
@pytest.mark.parametrize("cls", LIGHT_TYPES, ids=lambda cls: cls.model_name)
async def test_a_row_with_every_linear_channel_at_or_under_0_comes_out_as_the_models_black(
    cls: type[ColorPayload],
) -> None:
    model = cls.model_name
    assert model is not None
    frame = await _lift(cls(np.array([_NO_LIGHT_ROWS[model]], np.float32)), 0.8)  # type: ignore[call-arg]
    assert frame is not None
    out = np.asarray(frame.payload)
    if model == "oklch":
        np.testing.assert_allclose(out[:, :2], 0.0, atol=1e-6)
    else:
        black = 16 / 255 if model == "rec709_rgb_prime" else 0.0
        np.testing.assert_allclose(out, np.full((1, 3), black), atol=1e-6)


@pytest.mark.asyncio
async def test_a_newer_level_alone_stamps_the_output_with_the_levels_timestamp() -> None:
    lift = LiftNode(LiftNode.Config(id="lift"))
    lift.inputs.input._write(Frame(topic="t", timestamp=2.0, payload=RgbColorPayload(VIVID)))
    lift.inputs.level._write(
        Frame(topic="l", timestamp=3.5, payload=MatrixPayload(np.array([[0.5]], np.float32)))
    )
    await lift.pull(TickContext(tick=0, t=0.0, dt=0.025, wall_time=7.0))
    frame = lift.outputs.out._publish()
    assert frame is not None and frame.timestamp == 3.5


@pytest.mark.asyncio
async def test_a_level_out_of_range_is_clipped_and_nan_reads_as_0() -> None:
    lab = OklabColorPayload(convert(VIVID[:1], "srgb", "oklab"))
    for level, want in ((1.7, 1.0), (-0.2, 0.0), (math.nan, 0.0)):
        frame = await _lift(lab, level)
        assert frame is not None
        assert convert(np.asarray(frame.payload), "oklab", "srgb").max() == pytest.approx(want, abs=1e-5)


@pytest.mark.asyncio
async def test_nothing_is_written_without_an_input_frame_and_a_level_of_two_values_is_refused() -> None:
    assert await _lift(None, 0.5) is None
    lift = LiftNode(LiftNode.Config(id="lift"))
    lift.inputs.input._write(Frame(topic="t", timestamp=0.0, payload=RgbColorPayload(VIVID)))
    lift.inputs.level._write(
        Frame(topic="l", timestamp=0.0, payload=MatrixPayload(np.array([[0.5], [0.4]], np.float32)))
    )
    with pytest.raises(ValueError, match="one value"):
        await lift.pull(TickContext(tick=0, t=0.0, dt=0.025, wall_time=7.0))


class _SilentConfig(SourceNodeConfig):
    """No settings."""


@node("TestSilentLevel")
class _SilentLevel(BaseNode):
    """A 1 x 1 source that never writes: a level connected but without a frame."""

    Config = _SilentConfig
    outputs = PortGroup.outputs(out=OutputPortSpec(MatrixPayload, count=1, components=1))

    async def pull(self, tick: TickContext) -> None:
        """Write nothing."""


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("level", "connect", "want"),
    [
        ("", "", 1.0),
        ("node TestSilentLevel quiet { }", "connect quiet level;", 1.0),
        ("node literal half matrix [[0.5]];", "connect half level;", 0.5),
    ],
    ids=["unfed", "silent", "fed"],
)
async def test_in_a_graph_an_unfed_or_silent_level_is_1(level: str, connect: str, want: float) -> None:
    config = (
        "graph {\n"
        f"    node literal dim color:srgb [[0.35, 0, 0], [0, 0, 0.4]]; {level}\n"
        f"    node Lift lit {{ connect dim; {connect} }}\n"
        "    node ConsoleSink out { fps 10; connect lit; }\n"
        "}\n"
    )
    runtime = Runtime(parse_config(config))
    async with ticking(runtime) as ticker:
        await ticker.tick(0.0)
        await ticker.tick(0.1)
    out = runtime.executor.latest[("lit", "out")].payload
    assert type(out) is RgbColorPayload
    np.testing.assert_allclose(np.asarray(out).max(axis=1), [want, want], atol=1e-5)


# --- 4. An out-of-gamut colour keeps its hue and its negative channel ----------------------------


@pytest.mark.asyncio
@pytest.mark.parametrize("level", LEVELS)
async def test_an_out_of_gamut_oklab_colour_keeps_its_hue_and_its_negative_channel(level: float) -> None:
    lab = np.array([[0.6, -0.3, 0.05]], np.float32)
    assert _linear_of_lab(lab).min() < 0.0  # out of the sRGB gamut
    frame = await _lift(OklabColorPayload(lab), level)
    assert frame is not None
    out = np.asarray(frame.payload, np.float64)
    assert math.atan2(out[0, 2], out[0, 1]) == pytest.approx(
        math.atan2(float(lab[0, 2]), float(lab[0, 1])), abs=1e-6
    )
    linear = _linear_of_lab(out)[0]
    assert linear.min() < 0.0
    encoded = 1.055 * linear.max() ** (1 / 2.4) - 0.055  # the largest channel, sRGB-encoded
    assert encoded == pytest.approx(level, abs=1e-5)


# --- 5. The models Lift's input takes, when the graph is built -----------------------------------


def _lift_graph(source: str) -> str:
    return f"graph {{\n    {source}\n    node Lift lit {{ connect src; }}\n    node ConsoleSink out {{ fps 1; connect lit; }}\n}}\n"


@pytest.mark.parametrize(
    "source",
    [
        "node literal src color:hsl [[0.5, 1, 0.5]];",
        "node literal pic color:srgb [[1, 0, 0]]; node Color src okhsv { connect pic; }",
        "node literal src color:hsbk [[0.5, 1, 1, 0.5]];",
        "node literal src color:rgbw [[1, 0, 0, 0]];",
        "node literal src matrix [[1, 0, 0]];",
    ],
)
def test_lift_refuses_another_model_or_a_plain_matrix_at_load(source: str) -> None:
    with pytest.raises(ConfigError, match="does not accept"):
        parse_config(_lift_graph(source))


@pytest.mark.parametrize(
    "source",
    [
        "node literal src color:oklab [[0.5, 0.1, 0.0]];",
        "node literal pic color:srgb [[1, 0, 0]]; node Color src linear { connect pic; }",
        "node literal pic color:srgb [[1, 0, 0]]; node Color src rec709 { connect pic; }",
    ],
)
def test_lift_takes_oklab_linear_and_rec709_at_load(source: str) -> None:
    plan = parse_config(_lift_graph(source))
    assert isinstance(plan.nodes["lit"], LiftNode)
