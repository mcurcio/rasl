"""A colour's largest channel in linear light, and the sRGB transfer function."""

from __future__ import annotations

import warnings

import numpy as np
import pytest

from rasl.color import (
    HslColorPayload,
    LinearRgbColorPayload,
    OklabColorPayload,
    OklchColorPayload,
    RgbColorPayload,
    convert,
    peak_light,
    srgb_decode,
    srgb_encode,
)
from rasl.signal import MatrixPayload

RNG = np.random.default_rng(17)
SRGB = RNG.uniform(0.0, 1.0, (64, 3)).astype(np.float32)


def test_srgb_encode_and_decode_are_inverse_and_unclipped_without_a_warning() -> None:
    values = np.array([-0.2, 0.0, 0.002, 0.04, 0.5, 1.0, 1.5])
    with warnings.catch_warnings():
        warnings.simplefilter("error")
        np.testing.assert_allclose(
            srgb_encode(srgb_decode(values)), values, rtol=0, atol=1e-12
        )  # float64 kept
    assert srgb_decode(np.array([1.5]))[0] > 1.0 and srgb_decode(np.array([-0.2]))[0] < 0.0
    np.testing.assert_allclose(
        srgb_decode(np.array([0.5])),
        convert(np.full((1, 3), 0.5, np.float32), "srgb", "linear")[0, :1],
        atol=1e-6,
    )


@pytest.mark.parametrize(
    "payload_type",
    [RgbColorPayload, LinearRgbColorPayload, OklabColorPayload, OklchColorPayload, HslColorPayload],
)
def test_peak_light_is_the_largest_linear_channel_from_any_model(payload_type: type) -> None:
    rows = convert(SRGB, "srgb", payload_type.model_name)
    want = convert(SRGB, "srgb", "linear").max(axis=1)
    np.testing.assert_allclose(peak_light(payload_type(rows)), want, atol=1e-4)  # float32 round trips


def test_peak_light_is_unclipped_for_a_colour_brighter_than_the_gamut() -> None:
    bright = OklabColorPayload(np.array([[1.2, 0.0, 0.0], [0.9, 0.2, 0.1]], np.float32))
    peaks = peak_light(bright)
    assert peaks[0] == pytest.approx(1.2**3, rel=1e-4)  # white: every linear channel is L cubed
    assert peaks[1] > 1.0


def test_peak_light_gives_nan_for_a_nan_row_without_a_warning_and_reads_a_plain_matrix_as_srgb() -> None:
    with warnings.catch_warnings():
        warnings.simplefilter("error")
        peaks = peak_light(OklabColorPayload(np.array([[np.nan, 0.1, 0.1], [0.5, 0.0, 0.0]], np.float32)))
    assert np.isnan(peaks[0]) and peaks[1] == pytest.approx(0.125, rel=1e-4)
    assert peak_light(MatrixPayload(np.array([[0.5, 0.25, 0.0]], np.float32)))[0] == pytest.approx(
        float(srgb_decode(0.5)), rel=1e-6
    )


SCALED = [RgbColorPayload, LinearRgbColorPayload, OklabColorPayload, OklchColorPayload]


@pytest.mark.parametrize("payload_type", SCALED)
def test_scale_light_scales_linear_light_in_the_colour_s_own_model(payload_type: type) -> None:
    from rasl.color import scale_light

    factor = RNG.uniform(0.0, 1.0, SRGB.shape[0])
    rows = convert(SRGB, "srgb", payload_type.model_name)
    out = scale_light(payload_type(rows), factor)
    # Every linear channel times its row's factor (read by the model's own exact reading of light)
    from rasl.color.light import _LIGHT

    linear = _LIGHT[payload_type.model_name].linear
    want = linear(rows.astype(np.float64)) * factor[:, None]
    np.testing.assert_allclose(linear(out.astype(np.float64)), want, atol=2e-6)
    np.testing.assert_allclose(
        peak_light(payload_type(out)), peak_light(payload_type(rows)) * factor, atol=2e-6
    )


def test_scale_light_keeps_an_oklch_hue_and_chroma_over_lightness_exactly() -> None:
    from rasl.color import scale_light

    rows = convert(SRGB, "srgb", "oklch")
    out = scale_light(OklchColorPayload(rows), 0.3)
    np.testing.assert_array_equal(out[:, 2], rows[:, 2])
    np.testing.assert_allclose(out[:, 1] / out[:, 0], rows[:, 1] / rows[:, 0], rtol=1e-6)


def test_scale_light_keeps_an_out_of_gamut_colour_s_negative_channel_and_its_hue() -> None:
    from rasl.color import scale_light

    lab = np.array([[0.6, -0.3, 0.05]], np.float32)
    out = scale_light(OklabColorPayload(lab), 0.2)
    np.testing.assert_allclose(
        out[0, 1:] / out[0, 0], lab[0, 1:] / lab[0, 0], rtol=1e-6
    )  # same hue and chroma ratio
    assert peak_light(OklabColorPayload(out))[0] == pytest.approx(
        0.2 * peak_light(OklabColorPayload(lab))[0], rel=1e-5
    )
    from rasl.color.convert.oklab import _oklab_to_linear_rgb

    assert _oklab_to_linear_rgb(out.astype(np.float64)).min() < 0.0  # not clipped


def test_scale_light_in_rec709_is_exact_within_video_range_and_0_gives_its_black() -> None:
    from rasl.color import Rec709RgbPrimeColorPayload, scale_light

    rows = convert(SRGB, "srgb", "rec709_rgb_prime")
    out = scale_light(Rec709RgbPrimeColorPayload(rows), 0.5)
    np.testing.assert_allclose(
        convert(out, "rec709_rgb_prime", "linear"),
        convert(rows, "rec709_rgb_prime", "linear") * 0.5,
        atol=1e-5,
    )
    np.testing.assert_allclose(
        scale_light(Rec709RgbPrimeColorPayload(rows[:1]), 0.0), [[16 / 255] * 3], atol=1e-6
    )


def test_scale_light_reads_a_plain_matrix_as_srgb_and_keeps_nan() -> None:
    from rasl.color import scale_light

    out = scale_light(MatrixPayload(np.array([[0.5, 0.25, np.nan]], np.float32)), 0.5)
    assert out[0, 0] == pytest.approx(float(srgb_encode(srgb_decode(0.5) * 0.5)), rel=1e-6) and np.isnan(
        out[0, 2]
    )


def test_scale_light_refuses_a_model_it_cannot_scale_a_negative_factor_and_a_wrong_shape() -> None:
    from rasl.color import LIGHT_MODELS, scale_light

    assert LIGHT_MODELS == {"srgb", "linear", "rec709_rgb_prime", "oklab", "oklch"}
    with pytest.raises(TypeError, match="cannot be scaled in hsl"):
        scale_light(HslColorPayload(np.full((1, 3), 0.5, np.float32)), 0.5)
    with pytest.raises(ValueError, match="0 or more"):
        scale_light(RgbColorPayload(SRGB[:2]), [0.5, -0.1])
    with pytest.raises(ValueError, match="one per row"):
        scale_light(RgbColorPayload(SRGB[:2]), [0.5, 0.5, 0.5])


def test_peak_light_reads_rec709_exactly() -> None:
    from rasl.color import Rec709RgbPrimeColorPayload

    rows = convert(SRGB, "srgb", "rec709_rgb_prime")
    np.testing.assert_allclose(
        peak_light(Rec709RgbPrimeColorPayload(rows)),
        convert(rows, "rec709_rgb_prime", "linear").max(axis=1),
        atol=1e-6,
    )
