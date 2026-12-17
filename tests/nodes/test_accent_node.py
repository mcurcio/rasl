"""Accent: a picture's most colourful coloured cell (``hue_table.is_coloured``), black when none is coloured."""

from __future__ import annotations

import numpy as np
import pytest

from rasl.color import OklabColorPayload, OklchColorPayload, RgbColorPayload, convert
from rasl.color import hue_table as ht
from rasl.graph.node import TickContext
from rasl.nodes.color import accent as accent_module
from rasl.nodes.color.accent import AccentNode
from rasl.signal import Frame, MatrixPayload
from tests.color.test_hue_table import _cells, _is_coloured, _measure

GREY, MAGENTA = (0.5, 0.5, 0.5), (1.0, 0.0, 1.0)


def _chroma(srgb: np.ndarray) -> np.ndarray:
    lab = convert(np.asarray(srgb, dtype=np.float32).reshape(-1, 3), "srgb", "oklab")
    return np.hypot(lab[:, 1], lab[:, 2])


def _lab(srgb: tuple[float, float, float]) -> np.ndarray:
    return convert(np.asarray([srgb], dtype=np.float32), "srgb", "oklab")[0]


async def _pull(node: AccentNode, payload: object | None, stamp: float = 0.0, tick: int = 0) -> Frame | None:
    if payload is not None:
        node.inputs.input._write(Frame(topic="t", timestamp=stamp, payload=payload))  # type: ignore[arg-type]
    await node.pull(TickContext(tick=tick, t=float(tick), dt=0.025, wall_time=40.0 + tick))
    return node.outputs.out._publish()


async def _accent(cells: np.ndarray, **settings: object) -> np.ndarray:
    frame = await _pull(AccentNode(AccentNode.Config(id="accent", **settings)), RgbColorPayload(cells))
    assert frame is not None and isinstance(frame.payload, OklabColorPayload)
    out = np.asarray(frame.payload)
    assert out.shape == (1, 3)
    return out[0]


async def test_accent_is_the_most_saturated_cell_that_is_not_dark() -> None:
    dark_blue = (0.0, 0.0, 0.09)  # very saturated, largest channel under 0.11
    soft_red = (0.8, 0.3, 0.3)
    picture = _cells((GREY, 100), (dark_blue, 30), (soft_red, 13), (MAGENTA, 1))
    assert np.allclose(await _accent(picture), _lab(MAGENTA))
    assert np.allclose(await _accent(picture[:-1]), _lab(soft_red))
    assert np.array_equal(
        await _accent(_cells(((0.02, 0.02, 0.02), 10), (dark_blue, 1))), np.zeros(3)
    )  # all dark


async def test_a_picture_with_no_coloured_cell_writes_black_never_a_made_up_grey() -> None:
    assert np.array_equal(await _accent(_cells((GREY, 100), ((0.6, 0.6, 0.6), 44))), np.zeros(3))
    snow = (0.85, 0.9, 1.0)  # a faint tint: neutral at the default min_saturation
    assert np.array_equal(await _accent(_cells((snow, 10), ((0.0, 0.0, 0.09), 3))), np.zeros(3))
    assert np.array_equal(
        accent_module.accent(ht.read_cells(MatrixPayload(_cells((GREY, 3)))), 0.07), [[0.0, 0.0, 0.0]]
    )


async def test_min_saturation_sets_which_faint_tint_may_be_the_accent() -> None:
    tint = (0.65, 0.5, 0.5)  # chroma over lightness 0.075: coloured at 0.07, not at 0.3
    sat = _is_coloured(np.asarray([tint]), 0.07)[0], _is_coloured(np.asarray([tint]), 0.3)[0]
    assert sat == (True, False)
    picture = _cells((GREY, 100), (tint, 20))
    assert np.allclose(await _accent(picture), _lab(tint))
    assert np.array_equal(await _accent(picture, min_saturation=0.3), np.zeros(3))
    node = AccentNode(AccentNode.Config(id="accent"))
    first = await _pull(node, RgbColorPayload(picture), 1.0)
    node.update_config(AccentNode.Config(id="accent", min_saturation=0.3))
    held = await _pull(node, None, 0.0, 1)  # the same picture: the held accent
    later = await _pull(node, RgbColorPayload(picture), 2.0, 2)  # from the next picture on
    assert first is not None and held is not None and later is not None
    assert np.allclose(np.asarray(held.payload), [_lab(tint)]) and np.array_equal(
        np.asarray(later.payload), [[0.0, 0.0, 0.0]]
    )
    for bad in (0.019, 0.51):
        with pytest.raises(ValueError):
            AccentNode.Config(id="accent", min_saturation=bad)


async def test_the_accent_is_coloured_exactly_when_the_pictures_table_has_a_coloured_part() -> None:
    rng = np.random.default_rng(21)
    for n in range(200):
        size = int(rng.integers(1, 60))
        picture = (rng.random((size, 3)) * rng.random() ** 2).astype(
            np.float32
        )  # many dark and dull pictures
        if n % 3 == 0:  # some all-grey pictures, lit and dark
            picture = np.repeat(picture[:, :1], 3, axis=1)
        elif n % 3 == 1:  # some greys with faint tints, round the neutral limit
            grey = rng.uniform(0.2, 0.9, (size, 1))
            picture = np.clip(grey + rng.normal(0.0, rng.uniform(0.005, 0.03), (size, 3)), 0.0, 1.0).astype(
                np.float32
            )
        out = await _accent(picture)
        coloured = ht.coloured(_measure(picture, 0.07))
        assert (coloured > 0.0) == bool(out.any()), n
        if out.any():
            assert ht.is_coloured(ht.read_cells(OklabColorPayload(out[None, :])), 0.07)[0], n
            assert any(np.array_equal(out, cell) for cell in convert(picture, "srgb", "oklab")), (
                n
            )  # a cell as read


async def test_a_dark_cell_loses_the_accent_to_a_duller_bright_one() -> None:
    dark_blue = (0.0, 0.0, 0.1)
    pinkish_grey = (0.65, 0.5, 0.5)  # chroma over lightness 0.075: just coloured
    assert _chroma(np.asarray([dark_blue]))[0] > 1.4 * _chroma(np.asarray([pinkish_grey]))[0]
    assert np.allclose(
        await _accent(_cells((GREY, 100), (pinkish_grey, 40), (dark_blue, 4))), _lab(pinkish_grey)
    )


async def test_the_accent_is_as_read_clipped_with_nan_as_0_and_any_model_works() -> None:
    cells = np.array([[1.7, -0.2, 0.4], [np.nan, 0.5, 0.5], [0.5, 0.5, 0.5]], np.float32)
    frame = await _pull(AccentNode(AccentNode.Config(id="accent")), MatrixPayload(cells))
    assert frame is not None
    np.testing.assert_allclose(np.asarray(frame.payload), [_lab((1.0, 0.0, 0.4))], atol=1e-6)
    picture = _cells((GREY, 10), (MAGENTA, 1))
    frame = await _pull(
        AccentNode(AccentNode.Config(id="accent")), OklchColorPayload(convert(picture, "srgb", "oklch"))
    )
    assert frame is not None
    np.testing.assert_allclose(np.asarray(frame.payload), [_lab(MAGENTA)], atol=1e-4)
    with pytest.raises(ValueError):
        await _pull(AccentNode(AccentNode.Config(id="accent")), MatrixPayload(np.zeros((4, 2), np.float32)))


async def test_an_oklab_picture_gives_one_of_its_own_rows_even_out_of_gamut() -> None:
    inside = convert(np.asarray([(0.7, 0.4, 0.4), (0.4, 0.6, 0.4)], np.float32), "srgb", "oklab")
    outside = np.array([[0.6, -0.3, 0.05]], np.float32)  # more green than sRGB holds
    grey = convert(np.asarray([GREY] * 10, np.float32), "srgb", "oklab")
    frame = await _pull(
        AccentNode(AccentNode.Config(id="accent")), OklabColorPayload(np.vstack([grey, inside, outside]))
    )
    assert frame is not None and isinstance(frame.payload, OklabColorPayload)
    assert np.array_equal(np.asarray(frame.payload), outside)  # the most chroma, unclipped
    black = await _pull(AccentNode(AccentNode.Config(id="accent")), OklabColorPayload(grey))
    assert black is not None and np.array_equal(np.asarray(black.payload), [[0.0, 0.0, 0.0]])


async def test_stamped_with_the_picture_written_every_pull_and_a_re_read_recomputes_nothing(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls = []
    real = accent_module.accent
    monkeypatch.setattr(accent_module, "accent", lambda cells, m: calls.append(cells) or real(cells, m))
    node = AccentNode(AccentNode.Config(id="accent"))
    assert await _pull(node, None) is None  # nothing before a picture
    first = await _pull(node, RgbColorPayload(_cells((GREY, 10), (MAGENTA, 1))), 6.0, 1)
    assert first is not None and first.timestamp == 6.0
    for n in range(4):
        again = await _pull(node, None, 0.0, n + 2)
        assert again is not None and again.timestamp == 6.0
        assert np.array_equal(np.asarray(again.payload), np.asarray(first.payload))
    assert len(calls) == 1
    empty = await _pull(
        node, MatrixPayload(np.zeros((0, 3), np.float32)), 7.0, 9
    )  # an empty picture: nothing new
    assert empty is not None and empty.timestamp == 6.0
