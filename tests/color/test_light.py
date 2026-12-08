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
        np.testing.assert_allclose(srgb_encode(srgb_decode(values)), values, rtol=0, atol=1e-12)  # float64 kept
    assert srgb_decode(np.array([1.5]))[0] > 1.0 and srgb_decode(np.array([-0.2]))[0] < 0.0
    np.testing.assert_allclose(srgb_decode(np.array([0.5])), convert(np.full((1, 3), 0.5, np.float32), "srgb", "linear")[0, :1], atol=1e-6)


@pytest.mark.parametrize("payload_type", [RgbColorPayload, LinearRgbColorPayload, OklabColorPayload, OklchColorPayload, HslColorPayload])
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
    assert peak_light(MatrixPayload(np.array([[0.5, 0.25, 0.0]], np.float32)))[0] == pytest.approx(float(srgb_decode(0.5)), rel=1e-6)
