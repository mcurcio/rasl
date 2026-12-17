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
    [
        ("hsl", (0,)),
        ("okhsl", (0,)),
        ("okhsv", (0,)),
        ("hsbk", (0,)),
        ("oklch", (2,)),
        ("oklab", ()),
        ("srgb", ()),
    ],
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


def test_difference_takes_each_hue_column_the_short_way_and_the_rest_plainly() -> None:
    from rasl.color import difference

    # OKLCH: L and C subtract plainly; the hue 0.95 -> 0.05 is +0.1 turn through 0, not -0.9
    np.testing.assert_allclose(
        difference([[0.6, 0.1, 0.05]], [[0.5, 0.2, 0.95]], "oklch"), [[0.1, -0.1, 0.1]], atol=1e-6
    )
    # HSL: the hue is column 0; 0.1 -> 0.8 is -0.3 turn
    np.testing.assert_allclose(
        difference([[0.8, 0.5, 0.5]], [[0.1, 0.5, 0.25]], "hsl"), [[-0.3, 0.0, 0.25]], atol=1e-6
    )
    # No hue column, or no model: plain subtraction, broadcast one row against many
    np.testing.assert_allclose(
        difference([[0.95, -0.4, 0.3]], [[0.05, 0.5, 0.3], [0.0, 0.0, 0.0]], "oklab"),
        [[0.9, -0.9, 0.0], [0.95, -0.4, 0.3]],
        atol=1e-6,
    )
    np.testing.assert_allclose(difference([[0.95]], [[0.05]], None), [[0.9]], atol=1e-6)


def test_difference_of_exactly_half_a_turn_is_minus_half_and_keeps_nan() -> None:
    from rasl.color import difference

    out = difference([[0.75, 0.5, np.nan]], [[0.25, 0.5, 0.5]], "hsl")
    assert out[0, 0] == pytest.approx(-0.5) and np.isnan(out[0, 2])


def test_difference_and_wrap_hues_refuse_a_width_the_model_does_not_have() -> None:
    from rasl.color import difference, wrap_hues

    with pytest.raises(ValueError, match="k x 3"):
        difference(np.zeros((1, 4)), np.zeros((1, 4)), "oklch")
    with pytest.raises(ValueError, match="k x 4"):
        wrap_hues(np.zeros((1, 3)), "hsbk")


def test_wrap_hues_puts_hues_back_on_the_wheel_and_clips_nothing_else() -> None:
    from rasl.color import wrap_hues

    data = np.array([[1.25, -0.5, 1.5], [-0.25, 2.0, -1.0]], np.float32)
    out = wrap_hues(data, "hsl")
    np.testing.assert_allclose(out, [[0.25, -0.5, 1.5], [0.75, 2.0, -1.0]], atol=1e-6)
    assert not np.shares_memory(out, data)
    np.testing.assert_allclose(wrap_hues(data, None), data)
    np.testing.assert_allclose(wrap_hues(data, "srgb"), data)


def test_a_tiny_negative_hue_wraps_to_0_never_1() -> None:
    from rasl.color import clamp_to_model, wrap_hues

    data = np.array([[-1e-9, 0.5, 0.5], [np.nan, 0.5, 0.5]], np.float32)
    for out in (wrap_hues(data, "hsl"), clamp_to_model(data, "hsl")):
        assert out[0, 0] == 0.0 and np.isnan(out[1, 0])
