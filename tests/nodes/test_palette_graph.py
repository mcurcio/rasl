"""The shipped graph types Palette, HueSmooth and PaletteString (``@include "rasl:palette";``), run as rasl runs them.

Each test builds a config text with ``parse_config`` and ticks it at synthetic times
(``tests.runtime.ticking``). Pictures arrive at 40 per second, each stamped with its
time k / 40; pulls run at 40, 60 and 100 Hz. A picture reaches a graph type through its
public ``cells`` input only: the config's own source node ``pic`` (``TestPictureSource``,
defined here) feeds ``cells``, and the test hands it each new picture, a plain N x 3 matrix,
which it writes on its next pull. Outputs are read on the graph type's public output ports (resolved through the
expansion record, ``Expansion.of_type``), and from nodes of the test's config outside the
graph type (the Allocate ``place`` beside a Palette). The only tests that name an inner
node are those whose subject is the expansion: a setting reaching its inner node, and a
reload handing a setting to it in place. Each inner node's behaviour is tested in its
own file (``test_slot_picker_node.py``, ``test_hue_slots_graph.py``, ``test_hue_slice_graph.py``, ...).
"""

from __future__ import annotations

import math
import warnings
from contextlib import asynccontextmanager
from pathlib import Path
from typing import Any, AsyncIterator, Callable

import numpy as np
import pytest
from pydantic import Field

from rasl.color import OklabColorPayload, convert
from rasl.config.build import build_plan, parse_config
from rasl.config.document import SHIPPED_DIR, is_shipped, load_document, load_written, parse_document
from rasl.config.expand import expand
from rasl.config.locks import statement_lock
from rasl.config.node_directive import node_config
from rasl.config.reload import ConfigSession
from rasl.config.structure import read_graph_lines
from rasl.graph.builder import CycleWarning
from rasl.graph.node import BaseNode, SourceNodeConfig, TickContext, ensure_nodes_loaded, node
from rasl.graph.plan import ExecutionPlan
from rasl.graph.ports import OutputPortSpec, PortGroup
from rasl.nodes.effects.allocate import AllocateNode
from rasl.nodes.effects.slot_picker import SlotPickerNode
from rasl.runtime import Runtime
from rasl.signal import Frame, MatrixPayload
from tests.runtime.ticking import Ticker, ticking

FPS = 40
"""Pictures per second; picture k is stamped k / FPS."""

RATES = (40, 60, 100)
"""Pull rates, Hz."""

RED = (1.0, 0.0, 0.0)  # OKLCH hue 29
GREEN = (0.0, 1.0, 0.0)  # hue 142
BLUE = (0.0, 0.0, 1.0)  # hue 264
BLACK = (0.0, 0.0, 0.0)

LIGHTS = 500
"""Lights on the string in the PaletteString tests."""

CELLS = 144
"""Cells of a picture (a 16 x 9 grid)."""

SOURCE = f"    node TestPictureSource pic {{ cells {CELLS}; }}\n"
"""The config's picture source, which the test hands each picture."""


class _PictureConfig(SourceNodeConfig):
    """The cells of the pictures the source writes."""

    cells: int = Field(..., ge=1)


@node("TestPictureSource")
class _PictureSource(BaseNode):
    """A source of pictures the test gives: ``out`` is ``cells`` x 3, plain (taken as sRGB by a color port).

    ``frame`` is the last picture handed to it; each pull writes it, so a picture keeps its
    timestamp until the next one comes, as a capture node's does. Nothing before the first.
    """

    Config = _PictureConfig

    def __init__(self, config: _PictureConfig) -> None:
        super().__init__(config)
        self.outputs = PortGroup.outputs(out=OutputPortSpec(MatrixPayload, count=config.cells, components=3))
        self.frame: Frame | None = None

    async def pull(self, tick: TickContext) -> None:
        """Write the last picture handed in, if any."""
        if self.frame is not None:
            self.outputs.out.write(self.frame)


def _cells(*parts: tuple[tuple[float, float, float], int]) -> np.ndarray:
    """An N x 3 sRGB picture: each colour repeated its number of cells."""
    return np.concatenate([np.tile(np.asarray(colour, dtype=np.float32), (n, 1)) for colour, n in parts])


def _hue_deg(srgb: np.ndarray) -> np.ndarray:
    """OKLCH hue of each sRGB row, in degrees 0..360."""
    return _lab_hue(convert(np.asarray(srgb, dtype=np.float32).reshape(-1, 3), "srgb", "oklab"))


def _lab_hue(lab: np.ndarray) -> np.ndarray:
    """OKLCH hue of each OKLab row (Palette's colours, PaletteString's lights), in degrees 0..360."""
    lab = np.asarray(lab, dtype=np.float64).reshape(-1, 3)
    return np.degrees(np.arctan2(lab[:, 2], lab[:, 1])) % 360.0


def _peak(lab: np.ndarray) -> np.ndarray:
    """The largest sRGB channel of each OKLab row: its brightness."""
    return convert(np.asarray(lab, dtype=np.float32).reshape(-1, 3), "oklab", "srgb").max(axis=1)


def _hue_gap(a: np.ndarray | float, b: np.ndarray | float) -> np.ndarray:
    """Distance between hues in degrees, 0..180."""
    return np.abs((np.asarray(a) - np.asarray(b) + 180.0) % 360.0 - 180.0)


def sunset(shift: float = 0.0, n: int = 144) -> np.ndarray:
    """A sunset gradient of ``n`` cells: OKLCH hue 20 to 90 degrees (plus ``shift``), lightness 0.55 to 0.85."""
    k = np.linspace(0.0, 1.0, n)
    h = np.radians(20.0 + 70.0 * k + shift)
    chroma = 0.17 - 0.03 * k
    lab = np.column_stack([0.55 + 0.3 * k, chroma * np.cos(h), chroma * np.sin(h)])
    return np.clip(convert(lab.astype(np.float32), "oklab", "srgb"), 0.0, 1.0)


Picture = Callable[[int], np.ndarray]
"""Picture k (sRGB cells, N x 3), shown from k / FPS to (k + 1) / FPS."""


def _public_outputs(config: str, plan: ExecutionPlan, node: str) -> dict[str, tuple[str, str]]:
    """The output ports of ``node`` (a node of a graph type in ``config``), by name: the plan node and port each
    reads, as the expansion record names them (a default port resolved to the plan node's first output)."""
    record = expand(read_graph_lines(parse_document(config))).of_type[node]
    ports = {}
    for name, target in record.outputs.items():
        port = target.port if target.port is not None else plan.nodes[target.path_id].outputs.names[0]
        ports[name] = (target.path_id, port)
    return ports


class Reading:
    """What one pull showed on the public outputs that were read (None for one not yet written), and the lights
    of a ``place`` Allocate beside a Palette with each light's row."""

    def __init__(self, screen: "Screen") -> None:
        latest = screen.runtime.executor.latest
        self.out: dict[str, np.ndarray | None] = {}
        for name, key in screen.outputs.items():
            frame = latest.get(key)
            self.out[name] = np.asarray(frame.payload).copy() if frame is not None else None
        place = screen.place
        frame = latest.get(("place", "out")) if place is not None else None
        self.lights = np.asarray(frame.payload).copy() if frame is not None else self.out.get("out")
        self.rows = place._row.copy() if place is not None else None

    @property
    def shares(self) -> np.ndarray:
        """Palette's ``shares`` as a vector."""
        shares = self.out["shares"]
        assert shares is not None
        return shares[:, 0]

    @property
    def colors(self) -> np.ndarray:
        """Palette's ``colors``."""
        colors = self.out["colors"]
        assert colors is not None
        return colors

    @property
    def drift(self) -> float:
        """HueSmooth's ``drift``; 0 before it is written."""
        drift = self.out["drift"]
        return float(drift.ravel()[0]) if drift is not None else 0.0


class Screen:
    """A built config ticked at ``hz``, each new picture written at FPS into ``pic``, reading ``node``'s outputs."""

    def __init__(self, config: str, runtime: Runtime, ticker: Ticker, hz: float, node: str) -> None:
        self.runtime = runtime
        self.ticker = ticker
        self.hz = hz
        nodes = runtime.plan.nodes
        self.outputs = _public_outputs(config, runtime.plan, node)
        place = nodes.get("place")
        self.place = place if isinstance(place, AllocateNode) else None
        source = nodes["pic"]
        assert isinstance(source, _PictureSource)
        self._source = source
        self.pulls = 0
        self.t = 0.0
        self.picture = -1

    async def pull(self, picture: Picture) -> Reading:
        """One pull at the next tick time, with picture k = floor(t x FPS) written when it is new."""
        self.t = self.pulls / self.hz
        k = math.floor(self.t * FPS + 1e-9)
        if k != self.picture:
            self.picture = k
            self._source.frame = Frame(topic="picture", timestamp=k / FPS, payload=MatrixPayload(picture(k)))
        await self.ticker.tick(self.t)
        self.pulls += 1
        return Reading(self)

    async def hold(self, picture: Picture, seconds: float) -> list[Reading]:
        """Pulls for ``seconds``."""
        return [await self.pull(picture) for _ in range(round(seconds * self.hz))]


def _string_config(count: int, extra: str = "", lights: int = LIGHTS, nodes: str = "") -> str:
    return f"""@include "rasl:palette";
graph {{
{SOURCE}{nodes}    node PaletteString tv {{ count {count}; lights {lights}; seed 7; {extra}connect pic cells; }}
    node ConsoleSink out {{ fps 30; connect tv; }}
}}
"""


def _palette_config(settings: str, lights: int = LIGHTS, nodes: str = "") -> str:
    return f"""@include "rasl:palette";
graph {{
{SOURCE}{nodes}    node Palette pal {{ {settings} connect pic cells; }}
    node Allocate place {{ count {lights}; seed 7; connect pal.colors colors; connect pal.shares shares; }}
    node ConsoleSink out {{ fps 30; connect place; }}
}}
"""


def _smooth_config(settings: str = "") -> str:
    """A HueSmooth alone on a picture's hue table, its drift read by a sink."""
    return f"""@include "rasl:palette";
graph {{
{SOURCE}    node HueHistogram table {{ connect pic; }}
    node HueSmooth held {{ {settings} connect table tables; }}
    node ConsoleSink out {{ fps 30; connect held.drift; }}
}}
"""


@asynccontextmanager
async def _screen(config: str, hz: float, node: str | None = None) -> AsyncIterator[Screen]:
    """``config`` built and ticked; ``node`` (default: ``tv``, ``pal`` or ``held``, whichever it has) is read."""
    plan = parse_config(config)
    if node is None:
        node = next(
            n
            for n, kind in (("tv", "PaletteString"), ("pal", "Palette"), ("held", "HueSmooth"))
            if f"node {kind} {n} " in config
        )
    runtime = Runtime(plan)
    async with ticking(runtime) as ticker:
        yield Screen(config, runtime, ticker, hz, node)


def _still(data: np.ndarray) -> Picture:
    return lambda k: data


# --- The API: ports and settings -----------------------------------------------------------------


def _types() -> dict[str, Any]:
    return dict(read_graph_lines(parse_document('@include "rasl:palette";\ngraph { }\n')).types)


def test_the_graph_types_have_exactly_their_published_ports() -> None:
    types = _types()
    ports = {name: ([p.name for p in t.inputs], [o.name for o in t.outputs]) for name, t in types.items()}
    assert ports == {
        "HueSlice": (["table", "slots"], ["colors", "shares", "uncounted"]),
        "HueSlots": (["table"], ["slots"]),
        "HueSmooth": (["tables", "response"], ["out", "drift"]),
        "Palette": (["cells", "response"], ["colors", "shares", "brightness", "accent", "table", "slots"]),
        "PaletteString": (["cells", "response"], ["out"]),
    }


def test_palette_string_takes_every_setting_of_palette() -> None:
    types = _types()
    palette = {p.name for p in types["Palette"].params}
    string = {p.name for p in types["PaletteString"].params}
    assert palette == {
        "count",
        "slice_width",
        "min_coverage",
        "vividness",
        "stickiness",
        "uncounted",
        "min_saturation",
        "smoothing",
        "response",
        "drift_period",
    }
    assert string == palette | {"lights", "seed", "easing"}


# Each PaletteString setting, a value other than its default, and every inner setting it must reach
FORWARDED = {
    "count": ("5", [("tv/palette/slots/pick", "count", 5)]),
    "slice_width": ("0.08", [("tv/palette/slots/pick", "width", 0.08)]),
    "min_coverage": ("0.05", [("tv/palette/slots/pick", "min_coverage", 0.05)]),
    "vividness": ("2", [("tv/palette/slots/boost", "constant_b", 2.0)]),
    "stickiness": ("1.5", [("tv/palette/slots/pick", "stickiness", 1.5)]),
    "uncounted": ('"off"', [("tv/palette/slice/shares", "rest", "off")]),
    "min_saturation": (
        "0.1",
        [("tv/palette/hist", "min_saturation", 0.1), ("tv/palette/accent", "min_saturation", 0.1)],
    ),
    "smoothing": ("2s", [("tv/palette/smooth/table", "smooth_period", 2.0)]),
    "response": ("80", [("tv/palette/smooth/gain", "constant_b", 80.0)]),
    "drift_period": ("300ms", [("tv/palette/smooth/drift", "smooth_period", 0.3)]),
    "lights": ("77", [("tv/place", "count", 77)]),
    "seed": ("11", [("tv/place", "seed", 11)]),
    "easing": ("1s", [("tv/ease", "smooth_period", 1.0)]),
}


@pytest.mark.parametrize("setting", sorted(FORWARDED))
def test_a_palette_string_setting_reaches_its_inner_node(setting: str) -> None:
    # The subject is the expansion: which inner node's validated config a setting lands in
    value, targets = FORWARDED[setting]
    written = {
        "count": "count 4;",
        "lights": f"lights {LIGHTS};",
        "seed": "seed 7;",
    }  # what _string_config writes
    if setting in written:
        config = _string_config(4).replace(written[setting], f"{setting} {value};")
    else:
        config = _string_config(4, f"{setting} {value}; ")
    tree = parse_document(config)
    planned = {node.path_id: node for node in expand(read_graph_lines(tree)).nodes}
    for path, key, expected in targets:
        node = planned[path]
        settings = node_config(node.type, path, node.directive, tree, node.params, node.supplied)[1]
        got = getattr(settings, key)
        got = got.seconds if hasattr(got, "seconds") else got
        assert got == pytest.approx(expected) if isinstance(expected, float) else got == expected, (
            path,
            key,
            got,
        )


# --- 1. One-picture flash ------------------------------------------------------------------------


def _lit_far_from(lights: np.ndarray, hue: float, gap: float) -> np.ndarray:
    """Which lights (OKLab rows) are lit and show a hue more than ``gap`` degrees from ``hue``."""
    lit = lights[:, 0] > 0
    far = np.zeros(len(lights), dtype=bool)
    far[lit] = _hue_gap(_lab_hue(lights[lit]), hue) > gap
    return far


@pytest.mark.asyncio
@pytest.mark.parametrize("hz", RATES)
async def test_a_one_picture_flash_does_not_show(hz: int) -> None:
    blue, red = _cells((BLUE, 144)), _cells((RED, 144))
    blue_hue = float(_hue_deg(np.asarray([BLUE]))[0])
    async with _screen(_string_config(2), hz) as screen:
        await screen.hold(_still(blue), 1.0)
        flash = screen.picture + 1
        after = await screen.hold(lambda k: red if k == flash else blue, 1.0)
    for reading in after:
        assert reading.lights is not None
        other = _lit_far_from(reading.lights, blue_hue, 10.0).mean()
        assert other < 0.1, f"{other:.3f} of the lights left blue"
    assert after[-1].lights is not None
    assert (after[-1].lights[:, 0] > 0).all() and not _lit_far_from(after[-1].lights, blue_hue, 10.0).any()


async def _flash_share(hz: int, pictures: int, extra: str = "") -> float:
    """The largest share of the lights off blue (more than 10 degrees) after a red flash of ``pictures`` pictures
    on a still blue picture."""
    blue, red = _cells((BLUE, 144)), _cells((RED, 144))
    blue_hue = float(_hue_deg(np.asarray([BLUE]))[0])
    async with _screen(_string_config(2, extra), hz) as screen:
        await screen.hold(_still(blue), 1.0)
        first = screen.picture + 1
        after = await screen.hold(lambda k: red if first <= k < first + pictures else blue, 1.0)
    return max(float(_lit_far_from(r.lights, blue_hue, 10.0).mean()) for r in after if r.lights is not None)


@pytest.mark.asyncio
@pytest.mark.parametrize("hz", RATES)
async def test_a_two_picture_flash_takes_about_an_eighth_of_the_lights_at_the_default_drift_period(
    hz: int,
) -> None:
    """``drift_period`` (160 ms) sets how many lights a short flash captures: 12 to 14% for two pictures (a
    one-picture flash takes none at any period). Measured at 40 / 60 / 100 Hz: 80 ms takes 16 to 21%, 320 ms 9%;
    the band catches either, so a material change of the period fails here."""
    share = await _flash_share(hz, 2)
    assert 0.105 <= share <= 0.15, f"a 2-picture flash took {share:.3f} of the lights"


# --- 2. Scene cut --------------------------------------------------------------------------------


async def _cut(config: str, hz: int, *, settle: float = 2.0) -> tuple[float, float, float, list[Reading]]:
    """2 s of green, then half red and half blue for ``settle`` s: when half and 90% of the lights show the
    new hues, when 90% have arrived (seconds after the cut's picture), and the readings from the 90% point on.

    A light "shows" the new hues once it is visibly on its way: lit, with a hue more than 40 degrees from the
    old green. With the default fade that is about half way, not when it arrives; "arrived" is within 0.05
    (OKLab distance) of the colour it settles on, the last reading's. The cut tests time the real output, the
    palette and the default fade together; the easing tests (section 12) time the fade alone."""
    green, new = _cells((GREEN, 144)), _cells((RED, 72), (BLUE, 72))
    async with _screen(config, hz) as screen:
        await screen.hold(_still(green), 2.0)
        start = screen.picture + 1
        t50 = t90 = math.inf
        readings: list[Reading] = []
        history: list[tuple[float, np.ndarray]] = []
        for _ in range(round(settle * hz)):
            reading = await screen.pull(lambda k: new if k >= start else green)
            assert reading.lights is not None
            shown = _lit_far_from(reading.lights, 142.0, 40.0)
            elapsed = screen.t - start / FPS
            history.append((elapsed, reading.lights))
            if t50 == math.inf and shown.mean() >= 0.5:
                t50 = elapsed
            if t90 == math.inf and shown.mean() >= 0.9:
                t90 = elapsed
            if t90 != math.inf:
                readings.append(reading)
    final = history[-1][1]
    arrived = next(
        (t for t, lights in history if (np.linalg.norm(lights - final, axis=1) < 0.05).mean() >= 0.9),
        math.inf,
    )
    return t50, t90, arrived, readings


@pytest.mark.asyncio
@pytest.mark.parametrize("hz", RATES)
async def test_a_scene_cut_shows_on_the_lights_within_a_quarter_second_and_arrives_within_half_a_second(
    hz: int,
) -> None:
    """Shows: 90% of the lights visibly on their way to the new hues (over 40 degrees from the old), about half way
    through the 100 ms fade (measured 0.20 / 0.23 / 0.20 s at 40 / 60 / 100 Hz). Arrives: 90% within 0.05 OKLab
    of their colour (measured 0.38 / 0.42 / 0.39 s; 0.15 / 0.18 / 0.15 s with ``easing 0ms``)."""
    t50, t90, arrived, readings = await _cut(_string_config(2), hz)
    assert t50 <= 0.20 + 1e-9, f"half the lights at {t50:.3f} s"
    assert t90 <= 0.25 + 1e-9, f"90% of the lights on their way at {t90:.3f} s"
    assert t90 < arrived <= 0.45 + 1e-9, f"90% of the lights arrived at {arrived:.3f} s"
    red_hue = float(_hue_deg(np.asarray([RED]))[0])
    rows = []
    for reading in readings:
        assert reading.lights is not None
        rows.append(_hue_gap(_lab_hue(reading.lights), red_hue) < 60.0)
    reds = np.asarray(rows)
    # No light is reassigned to another colour once the new hues show. The fade finishes after the 90% point, so a
    # light easing towards red may cross into red a few pulls later: each light changes at most once, not-red to red,
    # and once the fade has settled (3 easing periods) the red lights stay the same.
    assert len(reds) > 0 and (np.diff(reds.astype(np.int8), axis=0) >= 0).all(), "a light left red after t90"
    settled = reds[math.ceil(3 * EASED * hz) :]
    assert len(settled) > 0 and (settled == settled[0]).all(), "the red lights changed after the fade settled"
    assert int(reds[-1].sum()) == pytest.approx(LIGHTS / 2, abs=0.01 * LIGHTS)
    assert readings[-1].lights is not None and (readings[-1].lights[:, 0] > 0).all()


@pytest.mark.asyncio
async def test_a_signal_into_response_sets_how_fast_a_cut_shows() -> None:
    # response 0 leaves only the 1 s rest: the cut is slow. A 1 x 1 signal of 40 into PaletteString's response
    # input (handed on to Palette's, then HueSmooth's) wins over the setting: the cut is as fast as the default.
    slow = _string_config(2, "response 0; ")
    _, t90_slow, _, _ = await _cut(slow, 40)
    assert t90_slow > 0.5, f"response 0 still showed the cut at {t90_slow:.3f} s"
    driven = _string_config(
        2, "response 0; connect fast response; ", nodes="    node literal fast matrix [[40]];\n"
    )
    _, t90, _, _ = await _cut(driven, 40)
    assert t90 <= 0.25 + 1e-9, f"the connected response showed the cut at {t90:.3f} s"


# --- 12. Easing: each light fades to its colour in OKLab -------------------------------------------


EASED = 0.1
"""PaletteString's default ``easing``, seconds."""

UNEASED = (
    "    node Palette pal { count 2; connect pic cells; }\n"
    "    node Lift dim { connect pal.colors input; connect pal.brightness level; }\n"
    f"    node Allocate old {{ count {LIGHTS}; seed 7; connect dim colors; connect pal.shares shares; }}\n"
    "    node ConsoleSink old_out { fps 30; connect old; }\n"
)
"""PaletteString without its easing, built by hand beside the string: the colour (OKLab) each light eases to."""


async def _eased_cut(hz: int, extra: str = "") -> tuple[list[Any], list[np.ndarray]]:
    """1 s of green, then half red and half blue for 2 s, into a PaletteString (``count 2`` plus ``extra``) and
    the uneased chain beside it: the string's ``out`` frame and the uneased lights at every pull from the cut."""
    green, new = _cells((GREEN, 144)), _cells((RED, 72), (BLUE, 72))
    config = _string_config(2, extra, nodes=UNEASED)
    async with _screen(config, hz) as screen:
        await screen.hold(_still(green), 1.0)
        start = screen.picture + 1
        out = screen.outputs["out"]
        frames, targets = [], []
        for _ in range(2 * hz):
            await screen.pull(lambda k: new if k >= start else green)
            latest = screen.runtime.executor.latest
            frames.append(latest[out])
            targets.append(np.asarray(latest[("old", "out")].payload).copy())
    return frames, targets


@pytest.mark.asyncio
@pytest.mark.parametrize("hz", [40, 100])
async def test_a_light_given_a_new_colour_eases_there_in_oklab_by_the_pull_time(hz: int) -> None:
    frames, targets = await _eased_cut(hz)
    lights = [np.asarray(frame.payload) for frame in frames]
    first = next(i for i in range(1, hz) if not np.allclose(targets[i], targets[i - 1], atol=1e-6))
    changed = (
        np.abs(targets[first] - targets[first - 1]).max(axis=1) > 0.1
    )  # lights the cut first gave a new colour
    assert changed.sum() >= 10
    # Before the cut reaches the lights, the string shows what the uneased chain shows
    assert lights[first - 1] == pytest.approx(targets[first - 1], abs=1e-4)
    # The pull the new colour arrives on moves a light only part of the way: one pull's share of the jump
    jump = np.linalg.norm(np.asarray(targets[first]) - np.asarray(lights[first - 1]), axis=1)[changed]
    left = np.linalg.norm(np.asarray(targets[first]) - np.asarray(lights[first]), axis=1)[changed]
    assert left / jump == pytest.approx(np.full(len(jump), math.exp(-1 / (hz * EASED))), abs=0.01)
    # On every pull whose target held still, what is left shrinks by exp(-dt / easing): the fade is in OKLab
    # (Smooth moves each OKLab coordinate by one share) and depends on time, not on the pull rate
    ratios = []
    for i in range(first + 1, len(lights)):
        held = np.abs(targets[i] - targets[i - 1]).max(axis=1) < 1e-6
        before = np.linalg.norm(np.asarray(targets[i]) - np.asarray(lights[i - 1]), axis=1)
        after = np.linalg.norm(np.asarray(targets[i]) - np.asarray(lights[i]), axis=1)
        keep = held & (before > 0.02)
        ratios.extend((after[keep] / before[keep]).tolist())
    assert len(ratios) > LIGHTS
    assert np.asarray(ratios) == pytest.approx(np.full(len(ratios), math.exp(-1 / (hz * EASED))), abs=0.01)
    # Two seconds after the cut every light is close to the uneased chain's colour: the palette's own 1 s smoothing
    # still moves it a little, and the eased light trails a moving colour by about its speed times the easing
    gaps = np.linalg.norm(np.asarray(targets[-1]) - np.asarray(lights[-1]), axis=1)
    assert float(gaps.max()) < 0.01, float(gaps.max())


@pytest.mark.asyncio
@pytest.mark.parametrize("hz", [40, 100])
async def test_easing_0ms_shows_each_new_colour_on_the_pull_it_arrives(hz: int) -> None:
    frames, targets = await _eased_cut(hz, "easing 0ms; ")
    for frame, target in zip(frames, targets, strict=True):
        assert np.asarray(frame.payload) == pytest.approx(target, abs=1e-4)


@pytest.mark.asyncio
async def test_the_eased_lights_stay_finite_oklab_rows() -> None:
    frames, _ = await _eased_cut(40)
    for frame in frames:
        assert isinstance(frame.payload, OklabColorPayload)
        lights = np.asarray(frame.payload)
        assert lights.shape == (LIGHTS, 3) and np.isfinite(lights).all()


@pytest.mark.asyncio
async def test_the_lights_are_oklab_at_the_pictures_brightness_with_their_slot_colours_hue() -> None:
    # A dim picture: Palette's brightness is about 0.45, and each lit light, once eased, shows its slot colour
    # (Palette's colors, at full brightness) scaled in linear light to that brightness: OKLab in, OKLab out
    picture = _cells(((0.5, 0.1, 0.05), 72), ((0.05, 0.1, 0.4), 72))
    config = _string_config(2, nodes=UNEASED)
    async with _screen(config, 40) as screen:
        await screen.hold(_still(picture), 3.0)
        latest = screen.runtime.executor.latest
        pal = _public_outputs(config, screen.runtime.plan, "pal")
        frame = latest[screen.outputs["out"]]
        brightness = float(np.asarray(latest[pal["brightness"]].payload)[0, 0])
        slots = np.asarray(latest[pal["colors"]].payload)[:-1]
    assert isinstance(frame.payload, OklabColorPayload)
    assert brightness == pytest.approx(0.45, abs=0.01)
    lights = np.asarray(frame.payload)
    lit = lights[:, 0] > 0
    assert lit.all()
    assert _peak(lights) == pytest.approx(np.full(LIGHTS, brightness), abs=1e-3)
    gaps = _hue_gap(_lab_hue(lights)[:, None], _lab_hue(slots)[None, :]).min(axis=1)
    assert float(gaps.max()) < 0.1, "each light shows one slot colour's hue"
    assert len(slots) == 2 and float(_hue_gap(*_lab_hue(slots))) > 90.0


def test_palette_string_has_no_color_or_math_node_of_its_own() -> None:
    planned = expand(read_graph_lines(parse_document(_string_config(4)))).nodes
    # The string's own nodes (the Palette's are under tv/palette/); its inputs are stubs with no type
    own = {
        node.path_id: node.type
        for node in planned
        if node.type and node.path_id.count("/") == 1 and node.path_id.startswith("tv/")
    }
    assert own == {"tv/level": "Lift", "tv/place": "Allocate", "tv/ease": "Smooth"}
    assert not [node.path_id for node in planned if node.path_id.startswith("tv/") and node.type == "Color"]


# --- 3, 5, 6. A still gradient, noisy or clean, and a slow pan -----------------------------------


GRADIENT_LIGHTS = 530
"""Lights on the string in the gradient tests: the count PR #29's figures were measured at."""


def _gradient_picture(noise: float, pan: float) -> Picture:
    """The sunset gradient, ``pan`` degrees a second, with Gaussian ``noise`` drawn once per picture."""
    rng = np.random.default_rng(2)
    pictures: dict[int, np.ndarray] = {}

    def picture(k: int) -> np.ndarray:
        if k not in pictures:
            x = sunset(pan * k / FPS)
            pictures[k] = (
                np.clip(x + rng.normal(0.0, noise, x.shape), 0.0, 1.0).astype(np.float32) if noise else x
            )
        return pictures[k]

    return picture


async def _gradient(hz: int, *, noise: float = 0.0, pan: float = 0.0) -> tuple[int, int]:
    """6 s of the sunset gradient into a Palette and an Allocate of ``GRADIENT_LIGHTS`` lights (PaletteString's
    first half); after a 1 s warm-up: the pulls whose colors or shares jittered, and the lights moved."""
    picture = _gradient_picture(noise, pan)
    jittery = moved = 0
    async with _screen(_palette_config("count 4;", lights=GRADIENT_LIGHTS), hz) as screen:
        last = await screen.pull(picture)
        for i in range(1, 6 * hz):
            reading = await screen.pull(picture)
            if i > hz:
                assert reading.rows is not None and last.rows is not None
                moved += int((reading.rows != last.rows).sum())
                lit, was_lit = reading.shares[:-1] > 0, last.shares[:-1] > 0
                still = (
                    np.array_equal(lit, was_lit) and float(np.abs(reading.shares - last.shares).max()) < 0.005
                )
                if still and lit.any():
                    step = _hue_gap(_lab_hue(reading.colors[:-1][lit]), _lab_hue(last.colors[:-1][lit]))
                    still = float(step.max()) < 1.0
                jittery += not still
            last = reading
    return jittery, moved


async def _drifts(hz: int, *, noise: float = 0.0, pan: float = 0.0) -> list[float]:
    """HueSmooth's ``drift`` at every pull of 6 s of the sunset gradient, after a 1 s warm-up."""
    picture = _gradient_picture(noise, pan)
    async with _screen(_smooth_config(), hz) as screen:
        readings = await screen.hold(picture, 6.0)
    return [reading.drift for reading in readings[hz + 1 :]]


@pytest.mark.asyncio
async def test_a_noisy_still_gradient_holds_still_at_every_pull_rate() -> None:
    pr29_moved = {40: 53, 60: 57, 100: 51}  # lights PR #29's Palette moved on this picture (300 ms smoothing)
    for hz in RATES:
        jittery, moved = await _gradient(hz, noise=2 / 255)
        assert jittery == 0, f"{hz} Hz: {jittery} jittery pulls"
        assert moved <= pr29_moved[hz], f"{hz} Hz: {moved} lights moved"
        # The shipped tuning moves 7 to 10 here; a response ten times too fast moves 23 or more
        assert moved <= 15, f"{hz} Hz: {moved} lights moved"


@pytest.mark.asyncio
async def test_hue_smooth_drift_on_a_noisy_still_picture_is_about_0_003_at_every_pull_rate() -> None:
    medians = {}
    for hz in RATES:
        medians[hz] = float(np.median(await _drifts(hz, noise=2 / 255)))
        assert medians[hz] == pytest.approx(0.003, abs=0.001), f"{hz} Hz: drift {medians[hz]:.4f}"
    assert max(medians.values()) <= 1.2 * min(medians.values()), f"drift grows with the pull rate: {medians}"


@pytest.mark.asyncio
@pytest.mark.parametrize("hz", RATES)
async def test_a_still_clean_picture_moves_no_light(hz: int) -> None:
    assert await _gradient(hz) == (0, 0)


@pytest.mark.asyncio
async def test_a_slow_pan_drifts_well_above_the_noise_of_a_still_picture() -> None:
    still = await _drifts(40, noise=2 / 255)
    pan = await _drifts(40, noise=2 / 255, pan=10.0)
    assert float(np.median(pan)) > 5 * float(np.median(still))
    # 10 degrees a second, drift averaged over 160 ms: about 0.034 (a far slower average reads far less)
    assert float(np.median(pan)) == pytest.approx(0.034, rel=0.15)


# --- 4. A mostly black picture, a picture from a literal -----------------------------------------


@pytest.mark.asyncio
async def test_a_literal_picture_into_the_cells_input_lights_the_string_by_its_shares() -> None:
    # 3 red, 1 blue and 1 black cell, from a literal color node wired into PaletteString's cells input
    config = _string_config(2).replace(
        SOURCE, "    node literal pic color:srgb [[1, 0, 0], [1, 0, 0], [1, 0, 0], [0, 0, 1], [0, 0, 0]];\n"
    )
    runtime = Runtime(parse_config(config))
    async with ticking(runtime) as ticker:
        for n in range(60):
            await ticker.tick(n / FPS)
    out = _public_outputs(config, runtime.plan, "tv")["out"]
    lights = np.asarray(runtime.executor.latest[out].payload)
    lit = lights[:, 0] > 0
    assert lit.mean() == pytest.approx(0.8, abs=0.01)
    red = _hue_gap(_lab_hue(lights[lit]), _hue_deg(np.asarray([RED]))[0]) < 10
    assert red.sum() == pytest.approx(0.6 * LIGHTS, abs=0.01 * LIGHTS)


READERS = (
    "    node HueStats stats { connect pal.table; }\n"
    "    node ConsoleSink dark { fps 30; connect stats.dark; }\n"
    "    node ConsoleSink level { fps 30; connect pal.brightness; }\n"
    "    node ConsoleSink accent { fps 30; connect pal.accent; }\n"
)
"""Sinks on Palette's ``brightness`` and ``accent``, and a reader of its ``table`` outside it, as docs/nodes.md
shows: HueStats on the smoothed table."""


@pytest.mark.asyncio
@pytest.mark.parametrize("uncounted", ["spread", "off"])
async def test_a_90_percent_black_picture_lights_only_its_coloured_tenth(uncounted: str) -> None:
    dim_red = (0.5, 0.0, 0.0)
    picture = _cells((BLACK, 90), (dim_red, 10))
    config = _palette_config(f'count 4; uncounted "{uncounted}";', nodes=READERS).replace(
        f"cells {CELLS};", "cells 100;"
    )
    async with _screen(config, 40) as screen:
        readings = await screen.hold(_still(picture), 1.0)
        dark = float(np.asarray(screen.runtime.executor.latest[("stats", "dark")].payload)[0, 0])
    last = readings[-1]
    assert last.shares == pytest.approx([0.1, 0.0, 0.0, 0.0, 0.9], abs=1e-3)
    assert _hue_gap(_lab_hue(last.colors[:1]), _hue_deg(np.asarray([RED])))[0] < 2.0
    assert _peak(last.colors[:1])[0] == pytest.approx(1.0, abs=1e-3), "the slot colour at full brightness"
    assert last.out["brightness"] is not None and float(last.out["brightness"][0, 0]) == pytest.approx(
        0.5, abs=1e-3
    )
    accent = last.out["accent"]
    assert accent is not None and _peak(accent)[0] == pytest.approx(1.0, abs=1e-4), (
        "the accent in OKLab, at full brightness"
    )
    assert accent == pytest.approx(convert(np.asarray([RED], np.float32), "srgb", "oklab"), abs=1e-3)
    assert dark == pytest.approx(0.9, abs=1e-3), "a HueStats on Palette's table reads the dark part"


def test_the_palettes_accent_is_oklab_and_lifts_in_its_own_model() -> None:
    config = _palette_config("count 4;")
    plan = parse_config(config)  # accentlift (a Lift on a union port) loads
    node, port = _public_outputs(config, plan, "pal")["accent"]
    assert plan.output_types[(node, port)] is OklabColorPayload


@pytest.mark.asyncio
async def test_a_fade_to_black_keeps_its_slots_while_the_lit_part_is_over_part_eps() -> None:
    """a577c2b's gate (errata E19): the slots empty when the smoothed table's lit part, 1 - its dark row's n read
    in float32, is ``PART_EPS`` or less, or when no window or neutral row holds over 1e-9; never on the lit rows'
    sum. On a long smoothed fade at 40 Hz the dark row stalls 1.19e-6 short of 1 in float32 while the lit rows keep
    shrinking: the slots hold until the windows are empty (about 17 s), seconds after the lit rows' sum passed
    ``PART_EPS``. The pull each tree empties on is compared by the parity run (P7)."""
    clean = sunset()
    async with _screen(_palette_config("count 4;", lights=GRADIENT_LIGHTS), 40) as screen:
        readings = await screen.hold(lambda k: (clean * max(0.0, 1.0 - k / 80)).astype(np.float32), 20.0)
    empty, lit, rows = [], [], []
    for reading in readings:
        table, slots = reading.out["table"], reading.out["slots"]
        assert table is not None and slots is not None
        empty.append(bool(np.all(np.nan_to_num(slots[:, 0]) == 0)))
        lit.append(1.0 - float(table[361, 0]))  # hue_table.DARK_ROW, Col.N
        rows.append(float(np.asarray(table[:361, 0], np.float64).sum()))
    assert empty[-1], "the fade empties the slots"
    first = empty.index(True)
    assert not any(empty[:first]) and all(empty[first:])
    # Every window of 22 bins at or under 1e-9 bounds the lit rows' sum by about 17 windows and the neutral row
    assert lit[first] <= 1e-6 or rows[first] <= 2e-8, (first, lit[first], rows[first])
    assert next(n for n, part in enumerate(rows) if part <= 1e-6) < first - 4 * FPS, (
        "the lit rows' sum is not the gate"
    )


# --- 7. Build ------------------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_hue_smooth_builds_with_no_cycle_warning_and_writes_drift_on_every_pull() -> None:
    with warnings.catch_warnings():
        warnings.simplefilter("error", CycleWarning)
        parse_config(_string_config(2))
        parse_config(_smooth_config())
    async with _screen(_smooth_config(), 60) as screen:
        for _ in range(30):
            reading = await screen.pull(_still(sunset()))
            assert reading.out["drift"] is not None and reading.out["out"] is not None


# --- 8. Reload -----------------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_a_palette_param_reloads_into_hue_slots_in_place_keeping_its_rows(tmp_path: Path) -> None:
    ensure_nodes_loaded()
    path = tmp_path / "rasl.conf"
    path.write_text(_palette_config("count 4; vividness 1.5;"))
    session = ConfigSession(path)
    runtime = Runtime(session.plan)
    picker, place = session.plan.nodes["pal/slots/pick"], session.plan.nodes["place"]
    boost = session.plan.nodes["pal/slots/boost"]
    assert isinstance(picker, SlotPickerNode) and isinstance(place, AllocateNode)
    picture = _cells((RED, 60), (BLUE, 40), (GREEN, 44))
    async with ticking(runtime) as ticker:
        screen = Screen(path.read_text(), runtime, ticker, 40, "pal")
        before = (await screen.hold(_still(picture), 1.0))[-1]
        rows = picker.held
        path.write_text(path.read_text().replace("vividness 1.5;", "vividness 2;"))
        update = session.reload()
        assert update is not None and update.restarted == () and list(update.updated) == ["pal/slots/boost"]
        runtime.request_update(update)
        await runtime._apply_pending_update()
        session.commit(update)
        assert runtime.plan.nodes["pal/slots/pick"] is picker and runtime.plan.nodes["place"] is place
        assert runtime.plan.nodes["pal/slots/boost"] is boost
        assert boost._constant_b == 2.0 and picker.held == rows
        after = (await screen.hold(_still(picture), 0.5))[-1]
    assert np.array_equal(after.rows, before.rows)
    assert after.shares == pytest.approx(before.shares, abs=1e-3)


# --- 9, 10. The shipped file ---------------------------------------------------------------------


def test_rasl_palette_loads_through_every_loader_and_its_lines_are_locked(tmp_path: Path) -> None:
    text = _string_config(4)
    path = tmp_path / "rasl.conf"
    path.write_text(text)
    for document in (load_document(path), parse_document(text)):
        plan = build_plan(document)[0]
        assert isinstance(plan, ExecutionPlan) and [
            e.target for e in plan.adjacency[_public_outputs(text, plan, "tv")["out"][0]]
        ] == ["out"]
    graph = load_written(path)
    shipped = [p for p in graph.documents if is_shipped(p)]
    assert shipped == [str(SHIPPED_DIR / "palette.conf")]
    statements = [s for s in graph.documents[shipped[0]].block.walk() if s.name == "node"]
    assert statements and all(
        statement_lock(s) == "is in rasl:palette, a graph file shipped with rasl" for s in statements
    )


def test_the_palette_node_is_gone() -> None:
    import rasl.nodes as nodes
    import rasl.nodes.color as color

    assert not hasattr(nodes, "PaletteNode") and not hasattr(color, "PaletteNode")
    assert not (Path(color.__file__).parent / "palette.py").exists()


# --- 11. Docs ------------------------------------------------------------------------------------


def test_the_docs_palette_string_example_builds() -> None:
    docs = (Path(__file__).parents[2] / "docs" / "nodes.md").read_text()
    section = docs.split("### PaletteString", 1)[1]
    example = section.split("```nginx", 1)[1].split("```", 1)[0]
    assert example.lstrip().startswith('@include "rasl:palette";')
    plan = parse_config(example)
    out = _public_outputs(example, plan, "tv")["out"]
    assert [(e.source_port, e.target) for e in plan.adjacency[out[0]]] == [(out[1], "string")]


def _docs_example() -> str:
    docs = (Path(__file__).parents[2] / "docs" / "nodes.md").read_text()
    section = docs.split("### Example: a screen-reactive string", 1)[1]
    return section.split("```nginx", 1)[1].split("```", 1)[0]


def test_the_docs_example_builds_with_allocated_lights_lifted_to_the_brightness() -> None:
    consumer = "    node TwinkleEffect tw { connect sparkle input; }\n}"
    config = _docs_example().rstrip().removesuffix("}") + consumer
    plan = parse_config(config)
    assert ("out", "tw") in [(e.source_port, e.target) for e in plan.adjacency["sparkle"]]
    edges = {
        (src, e.source_port, e.target, e.target_port) for src, out in plan.adjacency.items() for e in out
    }
    screen = _public_outputs(config, plan, "screen")
    assert (*screen["colors"], "lights", "colors") in edges and (
        *screen["shares"],
        "lights",
        "shares",
    ) in edges
    assert ("lights", "out", "lit", "input") in edges and (*screen["brightness"], "lit", "level") in edges
    assert (*screen["accent"], "sparkle", "input") in edges and (
        "motion",
        "energy",
        "sparkle",
        "level",
    ) in edges
    assert (
        isinstance(plan.nodes["lights"], AllocateNode)
        and plan.output_types[("lit", "out")] is OklabColorPayload
    )
    # The long form of PaletteString eases each light as the short form does
    assert ("lit", "out", "ease", "input") in edges and plan.output_types[
        ("ease", "output")
    ] is OklabColorPayload


def test_a_config_reload_keeps_the_running_allocate_node(tmp_path: Path) -> None:
    ensure_nodes_loaded()
    path = tmp_path / "main.conf"
    path.write_text(_docs_example() + "\n")
    session = ConfigSession(path)
    lights = session.plan.nodes["lights"]
    assert isinstance(lights, AllocateNode)
    text = path.read_text()
    path.write_text(
        text.replace(
            "node Palette screen { count 4; vividness 1.5;", "node Palette screen { count 4; vividness 2;"
        )
    )
    update = session.reload()
    assert update is not None and update.restarted == ()
    assert list(update.updated) == [
        "screen/slots/boost"
    ]  # the Palette's setting goes to HueSlots' inner Math
    assert update.plan.nodes["lights"] is lights  # another node's change: same object, same draw
    session.commit(update)
    path.write_text(path.read_text().replace("count 300; seed 7;", "count 300; seed 8;"))
    update = session.reload()
    assert update is not None and update.restarted == ("lights",) and not update.updated
    assert update.plan.nodes["lights"] is not lights  # a new seed draws the lights again: a new node
