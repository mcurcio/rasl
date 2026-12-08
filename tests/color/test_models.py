"""The color models' facts: components, ranges, hue columns, and keeping values inside a model."""

from __future__ import annotations

import math

import numpy as np
import pytest

from rasl.color import MODEL_COLUMNS, clamp_to_model, convert, hue_columns
from rasl.color.models import MODEL_COMPONENTS, MODELS
from rasl.signal import get_payload_type


@pytest.mark.parametrize("model", sorted(MODELS))
def test_each_model_s_own_payload_type_has_its_number_of_components(model: str) -> None:
    payload_type = get_payload_type(f"color:{model}")
    assert payload_type is not None
    assert payload_type.components == len(MODEL_COLUMNS[model]) == MODEL_COMPONENTS[model]


@pytest.mark.parametrize(
    ("model", "hues"),
    [("hsl", (0,)), ("okhsl", (0,)), ("okhsv", (0,)), ("hsbk", (0,)), ("oklch", (2,)), ("oklab", ()), ("srgb", ())],
)
def test_hue_columns_are_the_angle_columns(model: str, hues: tuple[int, ...]) -> None:
    assert hue_columns(model) == hues


def test_hue_columns_takes_an_alias_and_refuses_an_unknown_model() -> None:
    assert hue_columns("rgb") == ()
    with pytest.raises(ValueError, match="Unknown color model"):
        hue_columns("cmyk")


def test_clamp_wraps_hue_columns_and_clips_the_rest_to_their_range() -> None:
    out = clamp_to_model([[1.2, -0.5, 1.25], [0.5, 0.1, -0.25]], "oklch")
    np.testing.assert_allclose(out, [[1.0, 0.0, 0.25], [0.5, 0.1, 0.75]], atol=1e-6)
    out = clamp_to_model([[-0.25, 1.5, 0.5]], "hsl")
    np.testing.assert_allclose(out, [[0.75, 1.0, 0.5]], atol=1e-6)


def test_clamp_keeps_oklab_s_signed_a_and_b_and_oklch_s_chroma_above_1() -> None:
    np.testing.assert_allclose(clamp_to_model([[1.2, -0.5, 1.25]], "oklab"), [[1.0, -0.5, 1.25]])
    assert MODEL_COLUMNS["oklch"][1].high == math.inf
    np.testing.assert_allclose(clamp_to_model([[0.5, 1.5, 0.1]], "oklch"), [[0.5, 1.5, 0.1]])


def test_clamp_keeps_nan_returns_a_new_array_and_refuses_a_wrong_width() -> None:
    data = np.array([[np.nan, 2.0, 0.5]], np.float32)
    out = clamp_to_model(data, "srgb")
    assert np.isnan(out[0, 0]) and out[0, 1] == 1.0 and not np.shares_memory(out, data)
    with pytest.raises(ValueError, match="k x 3"):
        clamp_to_model(np.zeros((2, 4), np.float32), "srgb")


def test_a_conversion_keeps_its_result_inside_the_target_model() -> None:
    # Far outside sRGB: OKLab keeps signed a and b; sRGB is clipped to 0..1
    lab = np.array([[0.6, -0.35, 0.3]], np.float32)
    assert convert(convert(lab, "oklab", "oklch"), "oklch", "oklab")[0, 1] < 0.0
    srgb = convert(lab, "oklab", "srgb")
    assert srgb.min() >= 0.0 and srgb.max() <= 1.0
