"""HueSlice, the graph type in ``rasl:palette``: a hue table counted over slots, as colours, shares and the uncounted part.

Tested through its public ports only (``table``, ``slots`` in; ``colors``, ``shares``, ``uncounted`` out), as a
config uses it: a picture's ``HueHistogram`` on ``table``, and on ``slots`` a literal meter, slots a test source
writes (a literal holds no NaN), or a ``HueSlots`` graph type (``Decided``), as Palette wires them. The formulas of the
nodes inside are tested in their own files (``test_slot_sum_node.py``, ``test_hue_color_node.py``,
``test_shares_node.py``, ``test_pad_rows_node.py``).
"""

from __future__ import annotations

import math
from dataclasses import dataclass
from pathlib import Path

import numpy as np
import pytest

from rasl.color import OklabColorPayload, convert
from rasl.config.build import parse_config
from rasl.config.document import ConfigError, parse_document
from rasl.config.expand import expand
from rasl.config.reload import ConfigSession
from rasl.config.structure import read_graph_lines
from rasl.graph.node import ensure_nodes_loaded
from rasl.graph.plan import ExecutionPlan
from rasl.runtime import Runtime
from rasl.signal import Frame, MatrixPayload
from tests.color.test_hue_table import _cells, _lch, _measure
from tests.nodes.test_palette_graph import _PictureSource  # registers TestPictureSource
from tests.runtime.ticking import ticking

NAN = math.nan

RED = (1.0, 0.0, 0.0)  # OKLCH hue 29
GREEN = (0.0, 1.0, 0.0)  # hue 142
BLUE = (0.0, 0.0, 1.0)  # hue 264
GREY = (0.5, 0.5, 0.5)
BLACK = (0.0, 0.0, 0.0)

METER = "[[1, 0.0819, 0.111], [1, 0.3958, 0.111], [1, 0.7347, 0.111]]"
"""A fixed red, green and blue meter: bin centres, 40 bins wide (docs/nodes.md)."""


def _literal(rows: np.ndarray | list[list[float]]) -> str:
    """A matrix literal of ``rows`` (finite values: a literal holds no NaN)."""
    return "[" + ", ".join("[" + ", ".join(repr(float(v)) for v in row) + "]" for row in rows) + "]"


@dataclass(frozen=True)
class Decided:
    """Slots a ``HueSlots`` graph type decides from the same table, with these settings (as Palette wires them)."""

    settings: str


Slots = str | np.ndarray | Decided
"""A slots literal's text, k x 3 slots a test source writes (NaN included, which a literal cannot hold), or
``Decided`` slots."""


def _meter(slots: Slots) -> str:
    """The config's ``meter`` node: a literal, a ``TestPictureSource`` of the slots' rows (written by ``_run``), or
    a HueSlots graph type."""
    if isinstance(slots, str):
        return f"node literal meter matrix {slots};"
    if isinstance(slots, Decided):
        return f"node HueSlots meter {{ {slots.settings} connect hist; }}"
    return f"node TestPictureSource meter {{ cells {len(slots)}; }}"


def _config(picture: np.ndarray, slots: Slots, settings: str = "", lights: int = 40, hist: str = "") -> str:
    """A HueHistogram of ``picture`` and slots into a HueSlice, its colours lifted and allocated."""
    return f"""@include "rasl:palette";
graph {{
    node literal pic color:srgb {_literal(picture)};
    node HueHistogram hist {{ {hist}connect pic; }}
    {_meter(slots)}
    node HueSlice slice {{ {settings}connect hist table; connect meter slots; }}
    node Lift lift {{ connect slice.colors; }}
    node Allocate place {{ count {lights}; seed 7; connect slice.colors colors; connect slice.shares shares; }}
    node ConsoleSink out {{ fps 1; connect place; }}
    node ConsoleSink level {{ fps 1; connect lift; }}
    node ConsoleSink rest {{ fps 1; connect slice.uncounted; }}
}}
"""


def _ports(config: str, plan: ExecutionPlan, name: str = "slice") -> dict[str, tuple[str, str]]:
    """The public outputs of graph-type node ``name`` (HueSlice ``slice`` by default): the plan node and port each
    reads (``Expansion.of_type``)."""
    record = expand(read_graph_lines(parse_document(config))).of_type[name]
    out = {}
    for name, target in record.outputs.items():
        out[name] = (
            target.path_id,
            target.port if target.port is not None else plan.nodes[target.path_id].outputs.names[0],
        )
    return out


async def _run(picture: np.ndarray, slots: Slots, settings: str = "", hist: str = "") -> dict[str, object]:
    """``picture`` counted over ``slots`` by a HueSlice graph: each public output's payload after a few pulls,
    with ``lifted`` (``colors`` through Lift, at full brightness, as sRGB) and ``slots`` (what fed the slots input)."""
    config = _config(picture, slots, settings, hist=hist)
    runtime = Runtime(parse_config(config))
    if not isinstance(slots, (str, Decided)):
        meter = runtime.plan.nodes["meter"]
        assert isinstance(meter, _PictureSource)
        meter.frame = Frame(
            topic="slots", timestamp=0.0, payload=MatrixPayload(np.asarray(slots, np.float32))
        )
    async with ticking(runtime) as ticker:
        for n in range(3):
            await ticker.tick(n / 40)
    latest = runtime.executor.latest
    out = {name: latest[key].payload for name, key in _ports(config, runtime.plan).items()}
    lifted = latest[("lift", "out")].payload
    assert isinstance(lifted, OklabColorPayload)  # Lift keeps HueSlice's model
    out["lifted"] = convert(np.asarray(lifted), "oklab", "srgb")
    meter = _ports(config, runtime.plan, "meter")["slots"] if isinstance(slots, Decided) else ("meter", "out")
    out["slots"] = latest[meter].payload
    return out


def _values(out: dict[str, object]) -> dict[str, np.ndarray]:
    return {name: np.asarray(payload, dtype=np.float64) for name, payload in out.items()}


def _hue_deg(lab: np.ndarray) -> float:
    return math.degrees(math.atan2(lab[2], lab[1])) % 360.0


def _saturation(lab: np.ndarray) -> float:
    """OKLCH chroma over lightness of one OKLab colour."""
    return float(np.hypot(lab[1], lab[2]) / lab[0])


def _srgb_saturation(srgb: tuple[float, float, float]) -> float:
    return _saturation(convert(np.asarray([srgb], np.float32), "srgb", "oklab")[0].astype(np.float64))


def _srgb_hue(srgb: tuple[float, float, float]) -> float:
    return _hue_deg(convert(np.asarray([srgb], np.float32), "srgb", "oklab")[0].astype(np.float64))


def _near(colors: np.ndarray, target: tuple[float, float, float], atol: float = 0.03) -> bool:
    return bool(np.allclose(colors, target, atol=atol))


# --- The tracer: a connect slice inside a graph type, and counts known at build ---------------------


def test_a_connect_slice_inside_a_graph_type_builds_and_counts_reach_lift_and_allocate() -> None:
    config = _config(_cells((RED, 4), (GREEN, 4), (BLUE, 4)), METER)
    plan = parse_config(config)
    assert plan.input_counts[("lift", "input")] == 4  # three slots, then the off row
    assert plan.input_counts[("place", "colors")] == 4
    assert plan.input_counts[("place", "shares")] == 4
    assert plan.input_counts[("rest", "dmx")] == 1
    assert (
        plan.input_counts[("slice/shares", "off")] == 1
    )  # n[361~362]: the dark row's n, inside the graph type


# --- Through the public ports ----------------------------------------------------------------------


async def test_the_meter_literal_counts_red_green_and_blue() -> None:
    out = await _run(_cells((RED, 4), (GREEN, 4), (BLUE, 4)), METER)
    values = _values(out)
    assert values["shares"][:, 0] == pytest.approx([1 / 3, 1 / 3, 1 / 3, 0.0], abs=1e-6)
    assert values["colors"].shape == (4, 3) and np.array_equal(values["colors"][3], np.zeros(3))
    for row, hue in enumerate((29.2, 142.5, 264.1)):
        assert _hue_deg(values["colors"][row]) == pytest.approx(hue, abs=0.5)
    assert float(values["uncounted"][0, 0]) == pytest.approx(0.0, abs=1e-6)


async def test_output_types_colors_oklab_shares_and_uncounted_plain() -> None:
    out = await _run(_cells((RED, 4), (GREEN, 4), (BLUE, 4)), METER)
    assert isinstance(out["colors"], OklabColorPayload)
    assert type(out["shares"]) is MatrixPayload and type(out["uncounted"]) is MatrixPayload
    assert np.asarray(out["shares"]).shape == (4, 1) and np.asarray(out["uncounted"]).shape == (1, 1)


async def test_an_old_degree_literal_names_nothing_a_black_colour_and_share_0() -> None:
    values = _values(
        await _run(_cells((RED, 6), (GREEN, 6)), "[[1, 29, 40], [1, 0.3958, 0.111]]", 'uncounted "off"; ')
    )
    assert np.array_equal(values["colors"][0], np.zeros(3))
    assert values["shares"][:, 0] == pytest.approx([0.0, 0.5, 0.5], abs=1e-6)
    assert float(values["uncounted"][0, 0]) == pytest.approx(0.5, abs=1e-6)


async def test_the_extra_slot_2_0_nan_is_the_neutral_cells_mean_colour() -> None:
    picture = _cells((GREY, 6), ((0.45, 0.5, 0.55), 6), (RED, 4))
    values = _values(await _run(picture, np.array([[2, 0, math.nan], [1, 0.0819, 0.111]])))
    table = _measure(picture, 0.07).data.astype(np.float64)
    np.testing.assert_allclose(values["colors"][0], table[360, 2:5] / table[360, 0], atol=1e-6)
    assert values["shares"][:, 0] == pytest.approx([12 / 16, 4 / 16, 0.0], abs=1e-6)


@pytest.mark.parametrize(
    ("rest", "shares"), [("spread", [120 / 144, 24 / 144]), ("off", [80 / 144, 64 / 144])]
)
async def test_uncounted_is_spread_over_the_slots_or_counted_off(rest: str, shares: list[float]) -> None:
    picture = _cells((RED, 80), (GREY, 40), (BLACK, 24))
    values = _values(await _run(picture, "[[1, 0.0819, 0.111]]", f'uncounted "{rest}"; '))
    assert values["shares"][:, 0] == pytest.approx(shares, abs=1e-6)
    assert float(values["uncounted"][0, 0]) == pytest.approx(40 / 144, abs=1e-6)  # the greys: in no slot
    assert float(values["shares"].sum()) == pytest.approx(1.0, abs=1e-6)


async def test_overlapping_slots_count_a_cell_in_each() -> None:
    one_per_bin = _cells((_lch(0.75, 0.12, np.arange(0.5, 360.0, 1.0)), 1))
    slots = _literal([[1, 100.5 / 360, 40 / 360], [1, 110.5 / 360, 40 / 360]])
    values = _values(await _run(one_per_bin, slots, 'uncounted "off"; '))
    assert values["shares"][:2, 0] == pytest.approx(
        [40 / 360, 40 / 360], abs=1e-6
    )  # 30 shared bins count in both
    assert float(values["uncounted"][0, 0]) == pytest.approx(1 - 80 / 360, abs=1e-6)
    values = _values(await _run(one_per_bin, slots))
    assert values["shares"][:2, 0] == pytest.approx([0.5, 0.5], abs=1e-6)  # spread: shared in proportion


async def test_outputs_have_k_plus_one_rows_for_any_k() -> None:
    for k in (1, 2, 5):
        slots = np.array([[0, math.nan, math.nan]] * k)
        values = _values(await _run(_cells((RED, 10), (BLACK, 10)), slots))
        assert values["colors"].shape == (k + 1, 3) and values["shares"].shape == (k + 1, 1)
        assert values["shares"][:, 0] == pytest.approx([0.0] * k + [1.0])  # no slot counts: all off


# --- With HueSlots on slots, as Palette wires them: what a picture lights, and what stays off --------


async def test_a_mostly_black_picture_lights_only_its_coloured_part() -> None:
    values = _values(await _run(_cells((BLACK, 90), (RED, 10)), Decided("count 4;")))
    assert values["colors"].shape == (5, 3) and values["shares"].shape == (
        5,
        1,
    )  # count slots, then the off row
    assert values["shares"][:, 0] == pytest.approx([0.1, 0.0, 0.0, 0.0, 0.9])
    assert _near(values["lifted"][0], RED) and np.array_equal(values["lifted"][1:], np.zeros((4, 3)))


async def test_video_black_and_its_noise_are_off() -> None:
    limited_black = (16 / 255,) * 3  # black in limited-range video: OKLab L 0.173
    for rest in ("spread", "off"):
        values = _values(
            await _run(_cells((limited_black, 130), (RED, 14)), Decided("count 4;"), f'uncounted "{rest}"; ')
        )
        assert values["shares"][:, 0] == pytest.approx(np.array([14, 0, 0, 0, 130]) / 144, abs=1e-6)
    rng = np.random.default_rng(0)
    noisy_black = np.clip(
        10 / 255 + rng.normal(0.0, 3 / 255, (130, 3)), 0.0, 1.0
    )  # noise of 3/255 round 10/255
    values = _values(await _run(np.vstack([noisy_black, _cells((RED, 14))]), Decided("count 4;")))
    assert values["shares"][:, 0] == pytest.approx(
        np.array([14, 0, 0, 0, 130]) / 144, abs=1e-6
    )  # no grey or green
    assert np.array_equal(values["colors"][1:], np.zeros((4, 3)))


async def test_a_deep_blue_is_as_lit_as_a_grey_of_the_same_level() -> None:
    # The dark limit is the largest sRGB channel, the same for every hue
    for colour in ((0.0, 0.0, 0.35), (0.35, 0.35, 0.35), (0.35, 0.0, 0.0)):
        values = _values(await _run(_cells((colour, 144)), Decided("count 2;")))
        assert values["shares"][:, 0] == pytest.approx([1.0, 0.0, 0.0]), colour
    values = _values(await _run(_cells(((0.0, 0.0, 0.1), 144)), Decided("count 2;")))  # under 0.11: dark
    assert values["shares"][:, 0] == pytest.approx([0.0, 0.0, 1.0])


async def test_a_snowy_picture_is_a_pale_slot_not_off() -> None:
    snow = (0.85, 0.9, 1.0)  # lit, near-white, slightly blue: chroma over lightness about 0.04
    assert _srgb_saturation(snow) < 0.07
    values = _values(await _run(_cells((snow, 120), ((0.95, 0.95, 0.95), 24)), Decided("count 4;")))
    assert values["shares"][:, 0] == pytest.approx([1.0, 0.0, 0.0, 0.0, 0.0])
    lifted = values["lifted"][0]
    assert lifted.max() == pytest.approx(1.0, abs=1e-4) and lifted.min() > 0.8  # white or pale
    assert lifted[2] > lifted[0]  # with the snow's blue tint


async def test_greys_share_one_neutral_slot_and_black_is_off() -> None:
    bluish_grey, very_dark_blue = (0.45, 0.5, 0.55), (0.0, 0.0, 0.09)
    picture = _cells((BLACK, 40), (GREY, 30), (bluish_grey, 10), (very_dark_blue, 10), (BLUE, 30), (RED, 24))
    values = _values(await _run(picture, Decided("count 4; vividness 0;")))
    # rows by rank (the greys 40, blue 30, red 24), an unused row, the off row
    assert values["shares"][:, 0] == pytest.approx(np.array([40, 30, 24, 0, 50]) / 144)
    assert values["lifted"][0].min() > 0.9  # the greys' mean colour at full brightness: near white
    assert _near(values["lifted"][1], BLUE) and _near(values["lifted"][2], RED)


async def test_the_neutral_slot_is_white_or_a_pale_tint_and_never_doubles_a_hue() -> None:
    shadows, snow = _lch(0.3, 0.035, 250.0), _lch(0.95, 0.02, 250.0)
    values = _values(await _run(_cells((shadows, 60), (snow, 84)), Decided("count 4;")))
    assert values["shares"][:2, 0] == pytest.approx([84 / 144, 60 / 144], abs=1e-6)
    assert _saturation(values["colors"][0]) < 0.07  # the neutral slot (snow): pale
    assert _saturation(values["colors"][1]) == pytest.approx(0.035 / 0.3, rel=0.02)  # the shadows' blue
    tints = _lch(0.5, 0.034, np.arange(0.0, 90.0, 10.0))  # chroma over lightness 0.068, hues 0 to 80
    values = _values(await _run(_cells((tints, 9)), Decided("count 1;")))
    assert values["shares"][0, 0] == pytest.approx(1.0) and _saturation(values["colors"][0]) < 0.07


async def test_min_saturation_of_hue_histogram_sets_which_cells_are_neutral() -> None:
    picture = _cells(((0.45, 0.5, 0.55), 72), ((0.55, 0.5, 0.48), 72))  # chroma over lightness 0.042 and 0.03
    values = _values(await _run(picture, Decided("count 2;"), hist="min_saturation 0.07; "))
    assert values["shares"][:, 0] == pytest.approx([1.0, 0.0, 0.0])  # both neutral: one slot
    values = _values(await _run(picture, Decided("count 2;"), hist="min_saturation 0.02; "))
    assert values["shares"][:, 0] == pytest.approx([0.5, 0.5, 0.0])  # both coloured: two hues
    rng = np.random.default_rng(5)
    for grey in (64 / 255, 0.5, 0.95):  # noise of one 8-bit step on a grey: neutral even at the minimum
        noisy = np.clip(grey + rng.normal(0.0, 1 / 255, (144, 3)), 0.0, 1.0).astype(np.float32)
        values = _values(await _run(noisy, Decided("count 2;"), hist="min_saturation 0.02; "))
        assert values["shares"][:, 0] == pytest.approx([1.0, 0.0, 0.0])
        assert _saturation(values["colors"][0]) < 0.02


async def test_neutral_cells_with_no_neutral_slot_are_uncounted_like_any_other() -> None:
    picture = _cells((RED, 80), (GREY, 40), (BLACK, 24))  # count 1: red outscores the greys
    values = _values(await _run(picture, Decided("count 1;")))
    assert _near(values["lifted"][0], RED)
    assert values["shares"][:, 0] == pytest.approx(
        [120 / 144, 24 / 144]
    )  # spread: red lights the greys' part too
    values = _values(await _run(picture, Decided("count 1;"), 'uncounted "off"; '))
    assert values["shares"][:, 0] == pytest.approx(
        [80 / 144, 64 / 144]
    )  # off: the greys' part is off, like black
    values = _values(await _run(_cells((RED, 60), (BLUE, 30), (GREY, 30), (BLACK, 24)), Decided("count 2;")))
    assert values["shares"][:, 0] == pytest.approx([80 / 144, 40 / 144, 24 / 144])


async def test_uncounted_is_the_lit_part_in_no_slot() -> None:
    other = _lch(0.7, 0.1, 29.0 + 30.0)  # 30 degrees from red: outside red's slice
    for rest in ("spread", "off"):
        values = _values(
            await _run(
                _cells((RED, 100), (other, 4), (GREY, 16), (BLACK, 24)),
                Decided("count 3;"),
                f'uncounted "{rest}"; ',
            )
        )
        assert values["slots"][:, 0].tolist() == [1, 2, 0]  # red, the neutral slot, empty
        assert values["slots"][0, 1] * 360 == pytest.approx(_srgb_hue(RED), abs=1.0)
        assert float(values["uncounted"][0, 0]) == pytest.approx(
            4 / 144, abs=1e-6
        )  # the other hue: in no slice
        off = 24 / 144 + (4 / 144 if rest == "off" else 0.0)
        assert float(values["shares"][-1, 0]) == pytest.approx(off, abs=1e-6), rest
        assert (
            float(values["shares"].sum()) == pytest.approx(1.0, abs=1e-6)
            and float(values["shares"].min()) >= 0.0
        )
    values = _values(await _run(_cells((BLACK, 144)), Decided("count 2;")))  # all dark: only the off row
    assert values["slots"][:, 0].tolist() == [0, 0] and values["shares"][:, 0] == pytest.approx([0, 0, 1])
    assert float(values["uncounted"][0, 0]) == 0.0


# --- Literal slots: a fixed hue meter ----------------------------------------------------------------


@pytest.mark.parametrize("literal", ["[[1], [0.08], [0.11]]", "[[1, 0.08, 0.11, 5]]"])
def test_slots_of_another_width_do_not_load_and_the_error_is_on_the_connect_line(literal: str) -> None:
    """A flat 3 x 1 matrix is not regrouped into one slot (that is Reshape's job). The inner ``SlotSum``'s width
    check reaches through the graph type's input to the config's own ``connect meter slots`` line (errata E14)."""
    config = _config(_cells((RED, 1)), literal)
    with pytest.raises(ConfigError, match="Component mismatch: meter.out emits") as caught:
        parse_config(config)
    assert caught.value.line == 6  # node HueSlice slice { ...; connect meter slots; }
    assert caught.value.connection is not None and caught.value.connection.target.node == "slice/slots"


async def test_a_row_that_is_not_a_valid_range_or_extra_slot_is_empty() -> None:
    picture = _cells((RED, 48), (GREEN, 48), (GREY, 48))
    green = [1, 142.5 / 360, 22 / 360]
    width = 22 / 360
    bad_rows = (
        [1, NAN, width],
        [1, NAN, 60 / 360],  # a NaN centre is no centre, not 0
        [7, 10.5 / 360, width],
        [7, 29.5 / 360, width],
        [1, 29.5 / 360, NAN],
        [1, 29.5 / 360, 0.4 / 360],
        [0, 29.5 / 360, width],
        [NAN, 29.5 / 360, width],
        [1, math.inf, width],
        [1, 29, 40],
        [2, NAN, NAN],
    )
    for bad in bad_rows:
        values = _values(await _run(picture, np.array([bad, green]), 'uncounted "off"; '))
        assert values["shares"][:, 0] == pytest.approx([0.0, 1 / 3, 2 / 3], abs=1e-6), bad
        assert np.array_equal(values["colors"][0], np.zeros(3)), bad
        assert float(values["uncounted"][0, 0]) == pytest.approx(2 / 3, abs=1e-6), (
            bad
        )  # red and grey: in no slot
    values = _values(
        await _run(picture, np.array([[2, 0.2, NAN], [1.2, 29.5 / 360, 22.4 / 360]]), 'uncounted "off"; ')
    )
    assert values["shares"][:, 0] == pytest.approx(
        [1 / 3, 1 / 3, 1 / 3], abs=1e-6
    )  # kinds, indices, widths round


async def test_a_range_slot_counts_exactly_its_bins_and_one_that_counts_no_cell_is_black() -> None:
    one_per_bin = _cells((_lch(0.75, 0.12, np.arange(0.5, 360.0, 1.0)), 1))
    for centre, width, bins in ((10.5, 22.0, 22), (359.5, 5.0, 5), (100.5, 1.0, 1), (100.5, 21.6, 22)):
        values = _values(
            await _run(one_per_bin, _literal([[1, centre / 360, width / 360]]), 'uncounted "off"; ')
        )
        assert float(values["shares"][0, 0]) == pytest.approx(bins / 360, abs=1e-6), centre
    values = _values(await _run(one_per_bin, _literal([[1, 200.5 / 360, 22 / 360]]), 'uncounted "off"; '))
    assert values["colors"][0, 0] > 0.5  # a slot that counts cells: its colour lit
    values = _values(await _run(_cells((RED, 10)), np.array([[1, 200.5 / 360, 22 / 360], [2, 0, NAN]])))
    assert np.array_equal(values["colors"][:2], np.zeros((2, 3)))  # a slot that counts no cell is black
    assert values["shares"][:, 0] == pytest.approx([0.0, 0.0, 1.0])


# --- Reload --------------------------------------------------------------------------------------------


def test_a_reload_of_uncounted_rebuilds_the_inner_shares_node(tmp_path: Path) -> None:
    ensure_nodes_loaded()
    path = tmp_path / "rasl.conf"
    path.write_text(_config(_cells((RED, 4), (GREY, 4)), METER))
    session = ConfigSession(path)
    path.write_text(
        path.read_text().replace("node HueSlice slice { ", 'node HueSlice slice { uncounted "off"; ')
    )
    update = session.reload()
    assert update is not None and update.restarted == ("slice/shares",) and dict(update.updated) == {}
    assert update.plan.nodes["slice/shares"]._spread is False  # type: ignore[attr-defined]


def test_the_docs_hue_slice_example_builds() -> None:
    docs = (Path(__file__).parents[2] / "docs" / "nodes.md").read_text()
    section = docs.split("## Graph types shipped with rasl", 1)[1].split("### HueSlice", 1)[1]
    example = section.split("```nginx", 1)[1].split("```", 1)[0]
    assert example.lstrip().startswith('@include "rasl:palette";')
    plan = parse_config(example)
    assert plan.input_counts[("rgb/shares", "parts")] == 3 and plan.input_counts[("show", "dmx")] == 4
