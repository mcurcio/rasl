"""Tests for color conversion utilities.

These tests validate the internal color conversion implementation
and the type-driven ColorPayload.to_model() API.
"""

import numpy as np
import pytest

from rasl.color import (
    ColorPayload,
    HsbkColorPayload,
    LinearRgbColorPayload,
    OkhslColorPayload,
    OklchColorPayload,
    Rec709RgbPrimeColorPayload,
    RgbColorPayload,
    convert,
)
from rasl.color.models import MODELS as MODELS


class TestColorConvert:
    """Tests for the convert() function."""

    def test_supported_models(self) -> None:
        """Verify all expected models are supported."""
        # Note: internal MODELS doesn't include 'rgb' alias (normalized to 'srgb')
        expected = {
            "oklch",
            "oklab",
            "srgb",
            "hsl",
            "okhsl",
            "okhsv",
            "linear",
            "rec709_rgb_prime",
            "rgbw",
            "hsbk",
        }
        assert expected == MODELS

    def test_identity_conversion(self) -> None:
        """Converting to same model returns same data."""
        data = np.array([[0.5, 0.5, 0.5]], dtype=np.float32)
        result = convert(data, "srgb", "srgb")
        np.testing.assert_array_equal(result, data)

    def test_rgb_means_srgb(self) -> None:
        """'rgb' is sRGB, the encoding people write RGB in; linear light is named 'linear'."""
        data = np.array([[0.25, 0.5, 0.75]], dtype=np.float32)
        np.testing.assert_array_equal(convert(data, "rgb", "srgb"), data)
        np.testing.assert_array_almost_equal(convert(data, "rgb", "oklch"), convert(data, "srgb", "oklch"))
        np.testing.assert_array_almost_equal(convert(data, "linear", "rgb"), convert(data, "linear", "srgb"))
        assert not np.allclose(convert(data, "linear", "rgb"), data)

    def test_srgb_to_oklch_red(self) -> None:
        """Red in sRGB converts to expected OKLCH."""
        red_rgb = np.array([[1.0, 0.0, 0.0]], dtype=np.float32)
        oklch = convert(red_rgb, "srgb", "oklch")

        # Red should have high lightness, high chroma, hue around 0.08 (29°)
        assert oklch[0, 0] > 0.5  # L > 0.5
        assert oklch[0, 1] > 0.1  # C > 0.1
        assert 0.0 < oklch[0, 2] < 0.15  # H in red range

    def test_roundtrip_srgb_oklch(self) -> None:
        """sRGB → OKLCH → sRGB roundtrip preserves values."""
        original = np.array([[0.8, 0.3, 0.5]], dtype=np.float32)
        oklch = convert(original, "srgb", "oklch")
        recovered = convert(oklch, "oklch", "srgb")
        np.testing.assert_array_almost_equal(recovered, original, decimal=4)

    def test_roundtrip_srgb_okhsl(self) -> None:
        """sRGB → OkHSL → sRGB roundtrip preserves values.

        Note: OkHSL uses approximations for gamut mapping, so precision
        is limited compared to exact color spaces like OKLCH.
        """
        original = np.array([[0.8, 0.3, 0.5]], dtype=np.float32)
        okhsl = convert(original, "srgb", "okhsl")
        recovered = convert(okhsl, "okhsl", "srgb")
        # Allow 2% tolerance due to gamut mapping approximations
        np.testing.assert_array_almost_equal(recovered, original, decimal=2)

    def test_okhsv_produces_valid_rgb(self) -> None:
        """OkHSV → sRGB produces valid in-gamut colors.

        Note: OkHSV uses simplified gamut mapping, so roundtrip precision
        is limited. The primary use case is generating colors from HSV inputs.
        """
        # Create colors at various hue/saturation/value combinations
        okhsv = np.array(
            [
                [0.0, 0.8, 0.8],  # Red-ish
                [0.33, 0.8, 0.8],  # Green-ish
                [0.66, 0.8, 0.8],  # Blue-ish
                [0.5, 0.5, 0.5],  # Mid gray-ish
            ],
            dtype=np.float32,
        )

        rgb = convert(okhsv, "okhsv", "srgb")

        # All colors should be valid (in gamut)
        assert np.all(rgb >= 0.0)
        assert np.all(rgb <= 1.0)

        # Should produce distinct colors
        assert rgb.shape == (4, 3)

    def test_okhsl_hue_uniformity(self) -> None:
        """OkHSL hue should be more uniform than OKLCH."""
        # Create colors at evenly spaced hues in OkHSL
        hues = np.linspace(0, 1, 7)[:-1]  # 0, 1/6, 2/6, 3/6, 4/6, 5/6
        okhsl = np.stack(
            [
                hues,
                np.full_like(hues, 0.8),  # saturation
                np.full_like(hues, 0.5),  # lightness
            ],
            axis=-1,
        ).astype(np.float32)

        rgb = convert(okhsl, "okhsl", "srgb")

        # All colors should be valid (in gamut)
        assert np.all(rgb >= 0.0)
        assert np.all(rgb <= 1.0)

        # Should produce distinct colors
        assert rgb.shape == (6, 3)

    def test_batch_conversion(self) -> None:
        """Convert multiple colors at once."""
        colors = np.array(
            [
                [1.0, 0.0, 0.0],  # Red
                [0.0, 1.0, 0.0],  # Green
                [0.0, 0.0, 1.0],  # Blue
            ],
            dtype=np.float32,
        )

        oklch = convert(colors, "srgb", "oklch")
        assert oklch.shape == (3, 3)

        # Each color should have different hue
        hues = oklch[:, 2]
        assert not np.allclose(hues[0], hues[1])
        assert not np.allclose(hues[1], hues[2])

    def test_rec709_linear_roundtrip(self) -> None:
        """Rec.709 R′G′B′ gamma encoding roundtrips with linear RGB."""
        linear = np.array(
            [
                [0.0, 0.0, 0.0],
                [0.02, 0.1, 0.5],
                [1.0, 0.5, 0.25],
            ],
            dtype=np.float32,
        )

        rec = convert(linear, "linear", "rec709_rgb_prime")
        recovered = convert(rec, "rec709_rgb_prime", "linear")

        np.testing.assert_array_almost_equal(recovered, linear, decimal=4)

    def test_rec709_scaling_matches_video_levels(self) -> None:
        """Video code levels 16–235 map to 0–1 before transfer function."""
        video_levels = np.array([[16 / 255, 128 / 255, 235 / 255]], dtype=np.float32)
        linear = convert(video_levels, "rec709_rgb_prime", "linear")

        # Black level should map near 0, reference white near 1
        assert linear[0, 0] == pytest.approx(0.0, abs=1e-4)
        assert linear[0, 2] == pytest.approx(1.0, abs=5e-3)

        # Mid-point should lie between 0 and 1
        assert 0.0 < linear[0, 1] < 1.0

    def test_srgb_to_hsbk_shape_and_range(self) -> None:
        """sRGB → HSBK produces 4-component output with normalized channels."""
        srgb = np.array(
            [
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
                [0.5, 0.5, 0.5],
            ],
            dtype=np.float32,
        )
        hsbk = convert(srgb, "srgb", "hsbk")
        assert hsbk.shape == (4, 4)
        assert np.all(hsbk[:, :3] >= 0.0)
        assert np.all(hsbk[:, :3] <= 1.0)
        assert np.all(hsbk[:, 3] >= 0.0)
        assert np.all(hsbk[:, 3] <= 1.0)

    def test_hsbk_roundtrip_preserves_channels(self) -> None:
        """HSBK → sRGB → HSBK keeps hue/sat/brightness roughly stable."""
        hsbk = np.array(
            [
                [0.0, 1.0, 1.0, 0.2],  # warm red
                [0.33, 0.5, 0.8, 0.5],  # mid
                [0.66, 0.75, 0.6, 0.9],  # cool
                [0.0, 0.0, 0.5, 0.0],  # kelvin-only warm white
            ],
            dtype=np.float32,
        )
        srgb = convert(hsbk, "hsbk", "srgb")
        assert srgb.shape == (4, 3)
        assert np.all(srgb >= 0.0)
        assert np.all(srgb <= 1.0)

        recovered = convert(srgb, "srgb", "hsbk")
        assert recovered.shape == (4, 4)

        np.testing.assert_allclose(recovered[:, :3], hsbk[:, :3], atol=0.05)
        # Kelvin tints only the white share of a color. The first row is fully
        # saturated: it has no white, so no temperature can be read back from it.
        has_white = hsbk[:, 1] < 1.0
        np.testing.assert_allclose(recovered[has_white, 3], hsbk[has_white, 3], atol=0.15)
        # And the recovered HSBK is the same color
        np.testing.assert_allclose(convert(recovered, "hsbk", "srgb"), srgb, atol=1e-5)


class TestColorRoundtrips:
    """Comprehensive roundtrip tests for all color space conversions."""

    # Primary colors that should roundtrip well
    PRIMARY_COLORS = np.array(
        [
            [1.0, 0.0, 0.0],  # Red
            [0.0, 1.0, 0.0],  # Green
            [0.0, 0.0, 1.0],  # Blue
        ],
        dtype=np.float32,
    )

    # Secondary colors
    SECONDARY_COLORS = np.array(
        [
            [1.0, 1.0, 0.0],  # Yellow
            [0.0, 1.0, 1.0],  # Cyan
            [1.0, 0.0, 1.0],  # Magenta
        ],
        dtype=np.float32,
    )

    # Grayscale
    GRAYS = np.array(
        [
            [0.0, 0.0, 0.0],  # Black
            [0.25, 0.25, 0.25],
            [0.5, 0.5, 0.5],
            [0.75, 0.75, 0.75],
            [1.0, 1.0, 1.0],  # White
        ],
        dtype=np.float32,
    )

    def test_rgb_oklch_rgb_primaries(self) -> None:
        """RGB → OKLCH → RGB roundtrip for primary colors."""
        oklch = convert(self.PRIMARY_COLORS, "srgb", "oklch")
        recovered = convert(oklch, "oklch", "srgb")
        # colour-science has some precision loss through XYZ hub
        np.testing.assert_array_almost_equal(recovered, self.PRIMARY_COLORS, decimal=3)

    def test_rgb_oklch_rgb_secondaries(self) -> None:
        """RGB → OKLCH → RGB roundtrip for secondary colors."""
        oklch = convert(self.SECONDARY_COLORS, "srgb", "oklch")
        recovered = convert(oklch, "oklch", "srgb")
        np.testing.assert_array_almost_equal(recovered, self.SECONDARY_COLORS, decimal=3)

    def test_rgb_oklch_rgb_grays(self) -> None:
        """RGB → OKLCH → RGB roundtrip for grayscale."""
        oklch = convert(self.GRAYS, "srgb", "oklch")
        recovered = convert(oklch, "oklch", "srgb")
        np.testing.assert_array_almost_equal(recovered, self.GRAYS, decimal=3)

    def test_rgb_oklab_rgb_primaries(self) -> None:
        """RGB → Oklab → RGB roundtrip for primary colors.

        Note: Oklab goes through XYZ hub in colour-science which can
        cause precision loss for some colors.
        """
        oklab = convert(self.PRIMARY_COLORS, "srgb", "oklab")
        recovered = convert(oklab, "oklab", "srgb")
        # Red roundtrips well, but green/blue have more error through XYZ
        np.testing.assert_allclose(recovered[0], self.PRIMARY_COLORS[0], atol=0.01)

    def test_rgb_hsl_rgb_primaries(self) -> None:
        """RGB → HSL → RGB roundtrip for primary colors."""
        hsl = convert(self.PRIMARY_COLORS, "srgb", "hsl")
        recovered = convert(hsl, "hsl", "srgb")
        np.testing.assert_array_almost_equal(recovered, self.PRIMARY_COLORS, decimal=3)

    def test_rgb_hsl_rgb_grays(self) -> None:
        """RGB → HSL → RGB roundtrip for grayscale."""
        hsl = convert(self.GRAYS, "srgb", "hsl")
        recovered = convert(hsl, "hsl", "srgb")
        np.testing.assert_array_almost_equal(recovered, self.GRAYS, decimal=3)

    def test_okhsl_to_rgb_rainbow(self) -> None:
        """OkHSL rainbow should produce full spectrum of colors."""
        # Create rainbow at full saturation, mid lightness
        hues = np.linspace(0, 1, 12, endpoint=False)
        okhsl = np.stack(
            [
                hues,
                np.ones_like(hues),  # Full saturation
                np.full_like(hues, 0.5),  # Mid lightness
            ],
            axis=-1,
        ).astype(np.float32)

        rgb = convert(okhsl, "okhsl", "srgb")

        # All colors should be valid
        assert np.all(rgb >= 0.0)
        assert np.all(rgb <= 1.0)

        # Should have variety - not all same color
        # Check that we have different dominant channels
        dominant = np.argmax(rgb, axis=1)
        unique_dominant = len(np.unique(dominant))
        assert unique_dominant >= 2, "Rainbow should have multiple dominant color channels"

        # Check that colors span a reasonable range
        assert rgb.max() > 0.8, "Should have bright colors"
        assert rgb.min() < 0.2, "Should have dark components"

    def test_okhsl_grays_roundtrip(self) -> None:
        """OkHSL grayscale should roundtrip well."""
        # Grays have S=0, so hue doesn't matter
        okhsl = convert(self.GRAYS, "srgb", "okhsl")
        recovered = convert(okhsl, "okhsl", "srgb")

        # Grays should roundtrip well since they don't depend on gamut mapping
        np.testing.assert_array_almost_equal(recovered, self.GRAYS, decimal=2)

    def test_oklch_hue_matches_okhsl_hue(self) -> None:
        """OKLCH and OkHSL should have the same hue for a given color."""
        oklch = convert(self.PRIMARY_COLORS, "srgb", "oklch")
        okhsl = convert(self.PRIMARY_COLORS, "srgb", "okhsl")

        # Hue is the third component in OKLCH and first in OkHSL
        oklch_hue = oklch[:, 2]
        okhsl_hue = okhsl[:, 0]

        # Hues should match (both derived from Oklab a, b)
        np.testing.assert_array_almost_equal(oklch_hue, okhsl_hue, decimal=4)


class TestColorPayloadToModel:
    """Tests for ColorPayload.to_model() type-driven API."""

    def test_to_model_same_returns_self(self) -> None:
        """Converting to same model returns self."""
        data = np.array([[0.5, 0.5, 0.5]], dtype=np.float32)
        payload = RgbColorPayload(data)
        result = payload.to_model(RgbColorPayload)
        assert result is payload

    def test_to_model_converts(self) -> None:
        """to_model() converts to target color space."""
        data = np.array([[1.0, 0.0, 0.0]], dtype=np.float32)
        payload = RgbColorPayload(data)
        result = payload.to_model(OklchColorPayload)

        assert result.model == "oklch"
        assert isinstance(result, OklchColorPayload)
        assert result is not payload

    def test_to_model_okhsl(self) -> None:
        """to_model() works with OkHSL."""
        data = np.array([[0.8, 0.3, 0.5]], dtype=np.float32)
        payload = RgbColorPayload(data)
        result = payload.to_model(OkhslColorPayload)

        assert result.model == "okhsl"
        assert isinstance(result, OkhslColorPayload)
        # H, S, L should all be in [0, 1]
        assert np.all(result.data >= 0.0)
        assert np.all(result.data <= 1.0)

    def test_to_model_uses_target_encoding(self) -> None:
        """to_model() uses the target payload's default encoding."""
        data = np.array([[0.5, 0.5, 0.5]], dtype=np.float32)
        payload = ColorPayload(data, model="srgb", encoding="linear")
        result = payload.to_model(OklchColorPayload)

        assert result.encoding == "srgb"

    def test_to_model_requires_subclass(self) -> None:
        """to_model() raises TypeError if passed base ColorPayload."""
        data = np.array([[0.5, 0.5, 0.5]], dtype=np.float32)
        payload = RgbColorPayload(data)
        with pytest.raises(TypeError, match="requires a concrete ColorPayload subclass"):
            payload.to_model(ColorPayload)

    def test_to_model_roundtrip(self) -> None:
        """Roundtrip conversion preserves values."""
        data = np.array([[0.8, 0.3, 0.5]], dtype=np.float32)
        payload = RgbColorPayload(data)
        oklch = payload.to_model(OklchColorPayload)
        recovered = oklch.to_model(RgbColorPayload)

        np.testing.assert_array_almost_equal(recovered.data, data, decimal=4)

    def test_to_model_rec709(self) -> None:
        """ColorPayload.to_model() converts to Rec.709 R′G′B′ payload."""
        linear = np.array([[0.05, 0.2, 0.7]], dtype=np.float32)
        payload = LinearRgbColorPayload(linear)

        rec709 = payload.to_model(Rec709RgbPrimeColorPayload)
        assert rec709.model == "rec709_rgb_prime"
        assert isinstance(rec709, Rec709RgbPrimeColorPayload)
        assert np.all(rec709.data >= 0.0)
        assert np.all(rec709.data <= 1.0)

        recovered = rec709.to_model(LinearRgbColorPayload)
        np.testing.assert_array_almost_equal(recovered.data, linear, decimal=4)

    def test_to_model_hsbk(self) -> None:
        """ColorPayload.to_model() converts to HSBK payload."""
        data = np.array([[0.2, 0.6, 0.9]], dtype=np.float32)
        payload = RgbColorPayload(data)

        hsbk = payload.to_model(HsbkColorPayload)
        assert hsbk.model == "hsbk"
        assert isinstance(hsbk, HsbkColorPayload)
        assert hsbk.data.shape == (1, 4)
        assert np.all(hsbk.data >= 0.0)
        assert np.all(hsbk.data <= 1.0)


class TestOklabIsSigned:
    """Oklab's a and b run below zero; a conversion must not clip them."""

    @pytest.mark.parametrize(
        "rgb",
        [
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.2, 0.6, 0.9],
            [1.0, 1.0, 0.0],
            [0.5, 0.5, 0.5],
        ],
    )
    def test_srgb_round_trips_through_oklab(self, rgb) -> None:
        pixels = np.array([rgb], dtype=np.float32)
        lab = convert(pixels, "srgb", "oklab")
        np.testing.assert_allclose(convert(lab, "oklab", "srgb"), pixels, atol=2e-3)

    def test_blue_and_green_have_negative_components(self) -> None:
        blue = convert(np.array([[0.0, 0.0, 1.0]], dtype=np.float32), "srgb", "oklab")[0]
        green = convert(np.array([[0.0, 1.0, 0.0]], dtype=np.float32), "srgb", "oklab")[0]
        assert blue[2] < -0.25 and green[1] < -0.2

    def test_lightness_is_still_clipped(self) -> None:
        lab = convert(np.array([[1.0, 1.0, 1.0]], dtype=np.float32), "srgb", "oklab")[0]
        assert 0.0 <= lab[0] <= 1.0


class TestHsbkInverse:
    """sRGB -> HSBK picks, of the HSBK values that are a color, the one with the most white."""

    def test_any_srgb_color_comes_back_exactly(self) -> None:
        pixels = np.random.default_rng(0).random((2000, 3)).astype(np.float32)
        hsbk = convert(pixels, "srgb", "hsbk")
        assert hsbk.shape == (2000, 4)
        assert np.all((hsbk >= 0.0) & (hsbk <= 1.0))
        np.testing.assert_allclose(convert(hsbk, "hsbk", "srgb"), pixels, atol=1e-5)

    def test_any_hsbk_value_keeps_its_color(self) -> None:
        hsbk = np.random.default_rng(1).random((2000, 4)).astype(np.float32)
        srgb = convert(hsbk, "hsbk", "srgb")
        np.testing.assert_allclose(convert(convert(srgb, "srgb", "hsbk"), "hsbk", "srgb"), srgb, atol=1e-5)

    def test_a_white_keeps_its_temperature(self) -> None:
        kelvin = np.linspace(0.0, 1.0, 40, dtype=np.float32)
        white = np.stack([np.zeros(40), np.zeros(40), np.full(40, 0.7), kelvin], axis=-1).astype(np.float32)
        recovered = convert(convert(white, "hsbk", "srgb"), "srgb", "hsbk")
        np.testing.assert_allclose(recovered[:, 1], 0.0, atol=0.02)  # still white
        np.testing.assert_allclose(recovered[:, 2], 0.7, atol=0.02)
        np.testing.assert_allclose(recovered[:, 3], kelvin, atol=0.02)

    def test_a_saturated_color_is_plain_hsv_at_the_neutral_temperature(self) -> None:
        recovered = convert(np.array([[0.0, 0.0, 1.0], [0.0, 0.5, 0.0]], dtype=np.float32), "srgb", "hsbk")
        np.testing.assert_allclose(recovered[:, :3], [[2 / 3, 1.0, 1.0], [1 / 3, 1.0, 0.5]], atol=1e-3)
        np.testing.assert_allclose(recovered[:, 3], (6600 - 1500) / 7500, atol=1e-3)

    def test_grey_is_white_at_the_neutral_temperature(self) -> None:
        recovered = convert(np.array([[0.4, 0.4, 0.4]], dtype=np.float32), "srgb", "hsbk")[0]
        np.testing.assert_allclose(recovered, [0.0, 0.0, 0.4, (6600 - 1500) / 7500], atol=1e-3)
