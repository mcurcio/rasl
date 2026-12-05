"""The shipped graph types Palette, HueSmooth and PaletteString (``@include "rasl:palette";``), run as rasl runs them.

Each test builds a config text with ``parse_config`` and ticks it at synthetic times
(``tests.runtime.ticking``). Pictures arrive at 40 per second, each stamped with its
time k / 40; pulls run at 40, 60 and 100 Hz. An input of a graph type that nothing
feeds leaves the inner lines that read it unconnected, so a picture is written straight
into the input ports of the two inner nodes that read the cells (``hist`` and
``accent``), which nothing else feeds. One test feeds the graph type's ``cells`` input from
a node instead, to prove the path from it to ``hist`` and ``accent``. Outputs are read from
what the runtime published (``runtime.executor.latest``) and from the Allocate node's lights.
"""

from __future__ import annotations

import math
import warnings
from contextlib import asynccontextmanager
from pathlib import Path
from typing import AsyncIterator, Callable

import numpy as np
import pytest

from rasl.color import RgbColorPayload, convert
from rasl.config.build import build_plan, parse_config
from rasl.config.document import SHIPPED_DIR, is_shipped, load_document, load_written, parse_document
from rasl.config.locks import statement_lock
from rasl.config.reload import ConfigSession
from rasl.graph.builder import CycleWarning
from rasl.graph.node import ensure_nodes_loaded
from rasl.graph.plan import ExecutionPlan
from rasl.nodes.color.hue_slices import HueSlicesNode
from rasl.nodes.effects.allocate import AllocateNode
from rasl.runtime import Runtime
from rasl.signal import Frame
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


def _cells(*parts: tuple[tuple[float, float, float], int]) -> np.ndarray:
    """An N x 3 sRGB picture: each colour repeated its number of cells."""
    return np.concatenate([np.tile(np.asarray(colour, dtype=np.float32), (n, 1)) for colour, n in parts])


def _hue_deg(srgb: np.ndarray) -> np.ndarray:
    """OKLCH hue of each sRGB row, in degrees 0..360."""
    lab = convert(np.asarray(srgb, dtype=np.float32).reshape(-1, 3), "srgb", "oklab")
    return np.degrees(np.arctan2(lab[:, 2], lab[:, 1])) % 360.0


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


class Reading:
    """What one pull showed: ``shares`` and ``colors`` (Palette's, count + 1 rows), ``drift``, and the lights."""

    def __init__(self, screen: "Screen") -> None:
        latest = screen.runtime.executor.latest
        name = screen.palette
        self.shares = np.asarray(latest[(f"{name}/slices", "shares")].payload)[:, 0].copy()
        self.colors = np.asarray(latest[(f"{name}/lift", "out")].payload).copy()
        drift = latest.get((f"{name}/smooth/drift", "output"))
        self.drift = float(np.asarray(drift.payload).ravel()[0]) if drift is not None else 0.0
        self.rows = screen.place._row.copy()
        lights = latest.get((screen.place_id, "out"))
        self.lights = np.asarray(lights.payload).copy() if lights is not None else None


class Screen:
    """A built config ticked at ``hz``, pictures written at FPS into the Palette's ``hist`` and ``accent``."""

    def __init__(self, runtime: Runtime, ticker: Ticker, hz: float, palette: str, place: str) -> None:
        self.runtime = runtime
        self.ticker = ticker
        self.hz = hz
        self.palette = palette
        node = runtime.plan.nodes[place]
        assert isinstance(node, AllocateNode)
        self.place = node
        self.place_id = place
        nodes = runtime.plan.nodes
        self._ports = [nodes[f"{palette}/{reader}"].inputs.get("input") for reader in ("hist", "accent")]
        self.pulls = 0
        self.t = 0.0
        self.picture = -1

    async def pull(self, picture: Picture) -> Reading:
        """One pull at the next tick time, with picture k = floor(t x FPS) written when it is new."""
        self.t = self.pulls / self.hz
        k = math.floor(self.t * FPS + 1e-9)
        if k != self.picture:
            self.picture = k
            frame = Frame(topic="picture", timestamp=k / FPS, payload=RgbColorPayload(picture(k)))
            for port in self._ports:
                port._write(frame)
        await self.ticker.tick(self.t)
        self.pulls += 1
        return Reading(self)

    async def hold(self, picture: Picture, seconds: float) -> list[Reading]:
        """Pulls for ``seconds``."""
        return [await self.pull(picture) for _ in range(round(seconds * self.hz))]


def _string_config(count: int, extra: str = "", lights: int = LIGHTS) -> str:
    return f"""@include "rasl:palette";
graph {{
    node PaletteString tv {{ count {count}; lights {lights}; seed 7; {extra}}}
    node ConsoleSink out {{ fps 30; connect tv; }}
}}
"""


def _palette_config(settings: str) -> str:
    return f"""@include "rasl:palette";
graph {{
    node Palette pal {{ {settings} }}
    node Allocate place {{ count {LIGHTS}; seed 7; connect pal.colors colors; connect pal.shares shares; }}
    node ConsoleSink out {{ fps 30; connect place; }}
}}
"""


@asynccontextmanager
async def _screen(config: str, hz: float) -> AsyncIterator[Screen]:
    plan = parse_config(config)
    string = "tv/palette" in {node.rsplit("/", 1)[0] for node in plan.nodes}
    runtime = Runtime(plan)
    async with ticking(runtime) as ticker:
        yield Screen(runtime, ticker, hz, "tv/palette" if string else "pal", "tv/place" if string else "place")


def _still(data: np.ndarray) -> Picture:
    return lambda k: data


# --- 1. One-picture flash ------------------------------------------------------------------------


@pytest.mark.asyncio
@pytest.mark.parametrize("hz", RATES)
async def test_a_one_picture_flash_does_not_show(hz: int) -> None:
    blue, red = _cells((BLUE, 144)), _cells((RED, 144))
    async with _screen(_string_config(2), hz) as screen:
        await screen.hold(_still(blue), 1.0)
        flash = screen.picture + 1
        after = await screen.hold(lambda k: red if k == flash else blue, 1.0)
    for reading in after:
        blue_row = _hue_gap(_hue_deg(reading.colors[:2]), _hue_deg(np.asarray([BLUE]))[0]) < 10
        assert blue_row[0], "blue keeps its row"
        lit_other = reading.shares[:2][~blue_row].sum()
        assert lit_other < 0.1, f"red share {lit_other:.3f}"
    assert after[-1].shares[0] == pytest.approx(1.0, abs=0.01)


# --- 2. Scene cut --------------------------------------------------------------------------------


async def _cut(config: str, hz: int, *, settle: float = 2.0) -> tuple[float, float, list[Reading]]:
    """2 s of green, then half red and half blue for ``settle`` s: when half and 90% of the lights show the
    new hues (seconds after the cut's picture), and the readings from the 90% point on."""
    green, new = _cells((GREEN, 144)), _cells((RED, 72), (BLUE, 72))
    async with _screen(config, hz) as screen:
        await screen.hold(_still(green), 2.0)
        start = screen.picture + 1
        t50 = t90 = math.inf
        readings: list[Reading] = []
        for _ in range(round(settle * hz)):
            reading = await screen.pull(lambda k: new if k >= start else green)
            assert reading.lights is not None
            lit = reading.lights.max(axis=1) > 0
            shown = np.zeros(LIGHTS, dtype=bool)
            shown[lit] = _hue_gap(_hue_deg(reading.lights[lit]), 142.0) > 40.0
            elapsed = screen.t - start / FPS
            if t50 == math.inf and shown.mean() >= 0.5:
                t50 = elapsed
            if t90 == math.inf and shown.mean() >= 0.9:
                t90 = elapsed
            if t90 != math.inf:
                readings.append(reading)
    return t50, t90, readings


@pytest.mark.asyncio
@pytest.mark.parametrize("hz", RATES)
async def test_a_scene_cut_shows_on_the_lights_within_a_quarter_second(hz: int) -> None:
    t50, t90, readings = await _cut(_string_config(2), hz)
    assert t50 <= 0.20 + 1e-9, f"half the lights at {t50:.3f} s"
    assert t90 <= 0.25 + 1e-9, f"90% of the lights at {t90:.3f} s"
    rows = [tuple(_hue_gap(_hue_deg(r.colors[:2]), _hue_deg(np.asarray([RED]))[0]) < 30) for r in readings]
    assert rows and len(set(rows)) == 1, "the new hues keep their rows"
    assert readings[-1].shares == pytest.approx([0.5, 0.5, 0.0], abs=0.01)


# --- 3, 5, 6. A still gradient, noisy or clean, and a slow pan -----------------------------------


GRADIENT_LIGHTS = 530
"""Lights on the string in the gradient tests: the count PR #29's figures were measured at."""


async def _gradient(hz: int, *, noise: float = 0.0, pan: float = 0.0) -> tuple[int, int, list[float]]:
    """6 s of the sunset gradient (``pan`` degrees a second) on ``GRADIENT_LIGHTS`` lights; after a 1 s
    warm-up: jittery pulls, lights moved and the drift of every pull."""
    rng = np.random.default_rng(2)
    pictures: dict[int, np.ndarray] = {}

    def picture(k: int) -> np.ndarray:
        if k not in pictures:
            x = sunset(pan * k / FPS)
            pictures[k] = np.clip(x + rng.normal(0.0, noise, x.shape), 0.0, 1.0).astype(np.float32) if noise else x
        return pictures[k]

    jittery = moved = 0
    drifts: list[float] = []
    async with _screen(_string_config(4, lights=GRADIENT_LIGHTS), hz) as screen:
        last = await screen.pull(picture)
        for i in range(1, 6 * hz):
            reading = await screen.pull(picture)
            if i > hz:
                assert reading.rows is not None and last.rows is not None
                moved += int((reading.rows != last.rows).sum())
                drifts.append(reading.drift)
                lit, was_lit = reading.shares[:-1] > 0, last.shares[:-1] > 0
                still = np.array_equal(lit, was_lit) and float(np.abs(reading.shares - last.shares).max()) < 0.005
                if still and lit.any():
                    step = _hue_gap(_hue_deg(reading.colors[:-1][lit]), _hue_deg(last.colors[:-1][lit]))
                    still = float(step.max()) < 1.0
                jittery += not still
            last = reading
    return jittery, moved, drifts


@pytest.mark.asyncio
async def test_a_noisy_still_gradient_holds_still_at_every_pull_rate() -> None:
    pr29_moved = {40: 53, 60: 57, 100: 51}  # lights PR #29's Palette moved on this picture (300 ms smoothing)
    medians = {}
    for hz in RATES:
        jittery, moved, drifts = await _gradient(hz, noise=2 / 255)
        assert jittery == 0, f"{hz} Hz: {jittery} jittery pulls"
        assert moved <= pr29_moved[hz], f"{hz} Hz: {moved} lights moved"
        # The shipped tuning moves 7 to 10 here; a response ten times too fast moves 23 or more
        assert moved <= 15, f"{hz} Hz: {moved} lights moved"
        medians[hz] = float(np.median(drifts))
        assert medians[hz] == pytest.approx(0.003, abs=0.001), f"{hz} Hz: drift {medians[hz]:.4f}"
    assert max(medians.values()) <= 1.2 * min(medians.values()), f"drift grows with the pull rate: {medians}"


@pytest.mark.asyncio
@pytest.mark.parametrize("hz", RATES)
async def test_a_still_clean_picture_moves_no_light(hz: int) -> None:
    jittery, moved, _ = await _gradient(hz)
    assert (jittery, moved) == (0, 0)


@pytest.mark.asyncio
async def test_a_slow_pan_drifts_well_above_the_noise_of_a_still_picture() -> None:
    _, _, still = await _gradient(40, noise=2 / 255)
    _, _, pan = await _gradient(40, noise=2 / 255, pan=10.0)
    assert float(np.median(pan)) > 5 * float(np.median(still))
    # 10 degrees a second, drift averaged over 160 ms: about 0.034 (a far slower average reads far less)
    assert float(np.median(pan)) == pytest.approx(0.034, rel=0.15)


# --- 4. A mostly black picture -------------------------------------------------------------------


@pytest.mark.asyncio
async def test_a_picture_from_a_node_reaches_hist_and_accent_through_the_cells_input() -> None:
    # 3 red, 1 blue and 1 black cell, from a literal node wired into PaletteString's cells input
    config = _string_config(2).replace(
        "    node PaletteString tv {",
        "    node literal pic color:srgb [[1, 0, 0], [1, 0, 0], [1, 0, 0], [0, 0, 1], [0, 0, 0]];\n"
        "    node PaletteString tv { connect pic cells;",
    )
    plan = parse_config(config)
    edges = {(src, e.source_port, e.target, e.target_port) for src, out in plan.adjacency.items() for e in out}
    readers = {(target, port) for src, _, target, port in edges if src == "tv/palette/cells"}
    assert {("tv/palette/hist", "input"), ("tv/palette/accent", "input")} <= readers
    runtime = Runtime(plan)
    async with ticking(runtime) as ticker:
        for n in range(60):
            await ticker.tick(n / FPS)
    latest = runtime.executor.latest
    shares = np.asarray(latest[("tv/palette/slices", "shares")].payload)[:, 0]
    assert sorted(shares[:2].tolist()) == pytest.approx([0.2, 0.6], abs=0.01) and shares[2] == pytest.approx(0.2, abs=0.01)
    lights = np.asarray(latest[("tv/place", "out")].payload)
    lit = lights.max(axis=1) > 0
    assert lit.mean() == pytest.approx(0.8, abs=0.01)
    red = _hue_gap(_hue_deg(lights[lit]), _hue_deg(np.asarray([RED]))[0]) < 10
    assert red.sum() == pytest.approx(0.6 * LIGHTS, abs=0.01 * LIGHTS)


@pytest.mark.asyncio
@pytest.mark.parametrize("uncounted", ["spread", "off"])
async def test_a_90_percent_black_picture_lights_only_its_coloured_tenth(uncounted: str) -> None:
    picture = _cells((BLACK, 90), (RED, 10))
    async with _screen(_palette_config(f"count 4; uncounted \"{uncounted}\";"), 40) as screen:
        readings = await screen.hold(_still(picture), 1.0)
    assert readings[-1].shares == pytest.approx([0.1, 0.0, 0.0, 0.0, 0.9], abs=1e-3)
    assert _hue_gap(_hue_deg(readings[-1].colors[:1]), _hue_deg(np.asarray([RED])))[0] < 2.0


# --- 7. Build ------------------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_the_loop_closes_on_the_rate_feedback_port_and_gain_runs_every_tick() -> None:
    with warnings.catch_warnings():
        warnings.simplefilter("error", CycleWarning)
        plan = parse_config(_string_config(2))
    assert ("tv/palette/smooth/gain", "out", "tv/palette/smooth/table", "rate") in plan.back_edges
    gain = "tv/palette/smooth/gain"
    async with _screen(_string_config(2), 60) as screen:
        for _ in range(30):
            await screen.pull(_still(sunset()))
            assert gain in screen.runtime.executor._pulled_this_tick


# --- 8. Reload -----------------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_a_palette_param_reloads_into_hue_slices_in_place_keeping_its_rows(tmp_path: Path) -> None:
    ensure_nodes_loaded()
    path = tmp_path / "rasl.conf"
    path.write_text(_palette_config("count 4; vividness 1.5;"))
    session = ConfigSession(path)
    runtime = Runtime(session.plan)
    slices, place = session.plan.nodes["pal/slices"], session.plan.nodes["place"]
    assert isinstance(slices, HueSlicesNode) and isinstance(place, AllocateNode)
    picture = _cells((RED, 60), (BLUE, 40), (GREEN, 44))
    async with ticking(runtime) as ticker:
        screen = Screen(runtime, ticker, 40, "pal", "place")
        before = (await screen.hold(_still(picture), 1.0))[-1]
        rows = list(slices._rows)
        path.write_text(path.read_text().replace("vividness 1.5;", "vividness 2;"))
        update = session.reload()
        assert update is not None and update.restarted == () and list(update.updated) == ["pal/slices"]
        runtime.request_update(update)
        await runtime._apply_pending_update()
        session.commit(update)
        assert runtime.plan.nodes["pal/slices"] is slices and runtime.plan.nodes["place"] is place
        assert slices._vividness == 2.0 and slices._rows == rows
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
        assert isinstance(plan, ExecutionPlan) and "tv/palette/smooth/table" in plan.nodes
    graph = load_written(path)
    shipped = [p for p in graph.documents if is_shipped(p)]
    assert shipped == [str(SHIPPED_DIR / "palette.conf")]
    statements = [s for s in graph.documents[shipped[0]].block.walk() if s.name == "node"]
    assert statements and all(statement_lock(s) == "is in rasl:palette, a graph file shipped with rasl" for s in statements)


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
    assert isinstance(plan.nodes["tv/place"], AllocateNode) and plan.nodes["tv/place"]._count == 300
    assert ("tv/lit", "color", "string") in [(src, e.source_port, e.target) for src, out in plan.adjacency.items() for e in out]


def _docs_example() -> str:
    docs = (Path(__file__).parents[2] / "docs" / "nodes.md").read_text()
    section = docs.split("### Example: a screen-reactive string", 1)[1]
    return section.split("```nginx", 1)[1].split("```", 1)[0]


def test_the_docs_example_builds_with_allocated_lights_dimmed_by_brightness() -> None:
    consumer = "    node TwinkleEffect tw { connect sparkle input; }\n}"
    plan = parse_config(_docs_example().rstrip().removesuffix("}") + consumer)
    assert ("color", "tw") in [(e.source_port, e.target) for e in plan.adjacency["sparkle"]]
    edges = {(src, e.source_port, e.target) for src, out in plan.adjacency.items() for e in out}
    # The Palette's outputs read its inner nodes: colors from Lift, shares from HueSlices, brightness from HueStats
    assert ("screen/lift", "out", "lights") in edges and ("screen/slices", "shares", "lights") in edges
    assert ("lights", "out", "lit_level") in edges and ("screen/stats", "brightness", "lit_level") in edges
    assert isinstance(plan.nodes["lights"], AllocateNode)


def test_a_config_reload_keeps_the_running_allocate_node(tmp_path: Path) -> None:
    ensure_nodes_loaded()
    path = tmp_path / "main.conf"
    path.write_text(_docs_example() + "\n")
    session = ConfigSession(path)
    lights = session.plan.nodes["lights"]
    assert isinstance(lights, AllocateNode)
    text = path.read_text()
    path.write_text(text.replace("node Palette screen { count 4; vividness 1.5;", "node Palette screen { count 4; vividness 2;"))
    update = session.reload()
    assert update is not None and update.restarted == ()
    assert list(update.updated) == ["screen/slices"]  # the Palette's setting goes to its inner HueSlices
    assert update.plan.nodes["lights"] is lights  # another node's change: same object, same draw
    session.commit(update)
    path.write_text(path.read_text().replace("count 300; seed 7;", "count 300; seed 8;"))
    update = session.reload()
    assert update is not None and update.restarted == () and list(update.updated) == ["lights"]
    assert update.plan.nodes["lights"] is lights  # updated in place, where the new seed is refused
