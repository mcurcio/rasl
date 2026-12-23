//! Port of tests/color/test_convert.py: the convert function and round trips. The class
//! `TestColorPayloadToModel` is in tests/test_payloads.rs.

mod common;

use common::assert_allclose;
use ndarray::{array, Array2, Axis};
use rasl_color::{convert, Model};

fn conv(data: &Array2<f32>, from: &str, to: &str) -> Array2<f32> {
    convert(data.view(), from.parse().unwrap(), to.parse().unwrap()).unwrap()
}

/// numpy's `assert_array_almost_equal(actual, desired, decimal)`: `|a - d| < 1.5 * 10**-decimal`.
fn almost_equal(actual: &Array2<f32>, desired: &Array2<f32>, decimal: i32) {
    assert_eq!(actual.shape(), desired.shape());
    let limit = 1.5 * 10f64.powi(-decimal);
    for (a, d) in actual.iter().zip(desired) {
        assert!(
            (f64::from(*a) - f64::from(*d)).abs() < limit,
            "{actual:?} vs {desired:?} at decimal {decimal}"
        );
    }
}

fn wide(a: &Array2<f32>) -> Vec<f64> {
    a.iter().map(|&v| f64::from(v)).collect()
}

fn flat(a: &Array2<f32>) -> Vec<f32> {
    a.iter().copied().collect()
}

fn in_unit(a: &Array2<f32>) -> bool {
    a.iter().all(|&v| (0.0..=1.0).contains(&v))
}

mod test_color_convert {
    use super::*;

    #[test]
    fn test_supported_models() {
        let names: Vec<&str> = Model::ALL.iter().map(|m| m.name()).collect();
        let mut expected = vec![
            "oklch",
            "oklab",
            "srgb",
            "hsl",
            "okhsl",
            "okhsv",
            "linear",
            "rec709_rgb_prime",
            "rgbw",
            "rgbww",
            "hsbk",
            "hsv",
            "xyy",
        ];
        expected.sort_unstable();
        assert_eq!(names, expected);
    }

    #[test]
    fn test_identity_conversion() {
        let data = array![[0.5_f32, 0.5, 0.5]];
        assert_eq!(conv(&data, "srgb", "srgb"), data);
    }

    #[test]
    fn test_rgb_means_srgb() {
        let data = array![[0.25_f32, 0.5, 0.75]];
        assert_eq!(conv(&data, "rgb", "srgb"), data);
        almost_equal(
            &conv(&data, "rgb", "oklch"),
            &conv(&data, "srgb", "oklch"),
            6,
        );
        almost_equal(
            &conv(&data, "linear", "rgb"),
            &conv(&data, "linear", "srgb"),
            6,
        );
        let linear = conv(&data, "linear", "rgb");
        assert!(linear
            .iter()
            .zip(&data)
            .any(|(a, b)| (a - b).abs() > 1e-5 + 1e-8 * b.abs()));
    }

    #[test]
    fn test_srgb_to_oklch_red() {
        let oklch = conv(&array![[1.0_f32, 0.0, 0.0]], "srgb", "oklch");
        // Red should have high lightness, high chroma, hue around 0.08 (29°)
        assert!(oklch[[0, 0]] > 0.5);
        assert!(oklch[[0, 1]] > 0.1);
        assert!(0.0 < oklch[[0, 2]] && oklch[[0, 2]] < 0.15);
    }

    #[test]
    fn test_roundtrip_srgb_oklch() {
        let original = array![[0.8_f32, 0.3, 0.5]];
        let recovered = conv(&conv(&original, "srgb", "oklch"), "oklch", "srgb");
        almost_equal(&recovered, &original, 4);
    }

    #[test]
    fn test_roundtrip_srgb_okhsl() {
        // OkHSL uses approximations for gamut mapping, so precision is limited
        let original = array![[0.8_f32, 0.3, 0.5]];
        let recovered = conv(&conv(&original, "srgb", "okhsl"), "okhsl", "srgb");
        almost_equal(&recovered, &original, 2);
    }

    #[test]
    fn test_okhsv_produces_valid_rgb() {
        let okhsv = array![
            [0.0_f32, 0.8, 0.8],
            [0.33, 0.8, 0.8],
            [0.66, 0.8, 0.8],
            [0.5, 0.5, 0.5]
        ];
        let rgb = conv(&okhsv, "okhsv", "srgb");
        assert!(in_unit(&rgb));
        assert_eq!(rgb.shape(), &[4, 3]);
    }

    #[test]
    fn test_okhsl_hue_uniformity() {
        let okhsl = Array2::from_shape_fn((6, 3), |(i, j)| [i as f32 / 6.0, 0.8, 0.5][j]);
        let rgb = conv(&okhsl, "okhsl", "srgb");
        assert!(in_unit(&rgb));
        assert_eq!(rgb.shape(), &[6, 3]);
    }

    #[test]
    fn test_batch_conversion() {
        let colors = array![[1.0_f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let oklch = conv(&colors, "srgb", "oklch");
        assert_eq!(oklch.shape(), &[3, 3]);
        let close = |a: f32, b: f32| (a - b).abs() <= 1e-8 + 1e-5 * b.abs();
        assert!(!close(oklch[[0, 2]], oklch[[1, 2]]));
        assert!(!close(oklch[[1, 2]], oklch[[2, 2]]));
    }

    #[test]
    fn test_rec709_linear_roundtrip() {
        let linear = array![[0.0_f32, 0.0, 0.0], [0.02, 0.1, 0.5], [1.0, 0.5, 0.25]];
        let recovered = conv(
            &conv(&linear, "linear", "rec709_rgb_prime"),
            "rec709_rgb_prime",
            "linear",
        );
        almost_equal(&recovered, &linear, 4);
    }

    #[test]
    fn test_rec709_scaling_matches_video_levels() {
        let video = array![[
            (16.0 / 255.0) as f32,
            (128.0 / 255.0) as f32,
            (235.0 / 255.0) as f32
        ]];
        let linear = conv(&video, "rec709_rgb_prime", "linear");
        assert!(linear[[0, 0]].abs() <= 1e-4);
        assert!((linear[[0, 2]] - 1.0).abs() <= 5e-3);
        assert!(0.0 < linear[[0, 1]] && linear[[0, 1]] < 1.0);
    }

    #[test]
    fn test_srgb_to_hsbk_shape_and_range() {
        let srgb = array![
            [1.0_f32, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.5, 0.5, 0.5]
        ];
        let hsbk = conv(&srgb, "srgb", "hsbk");
        assert_eq!(hsbk.shape(), &[4, 4]);
        assert!(in_unit(&hsbk));
    }

    #[test]
    fn test_hsbk_roundtrip_preserves_channels() {
        // At the neutral temperature HSBK is plain HSV, so every channel comes back.
        let neutral = (6600.0 - 1500.0) / 7500.0;
        let hsbk = array![
            [0.0_f32, 1.0, 1.0, neutral],
            [0.33, 0.5, 0.8, neutral],
            [0.66, 0.75, 0.6, neutral],
            [0.0, 0.0, 0.5, neutral]
        ];
        let srgb = conv(&hsbk, "hsbk", "srgb");
        assert_eq!(srgb.shape(), &[4, 3]);
        assert!(in_unit(&srgb));
        let recovered = conv(&srgb, "srgb", "hsbk");
        assert_allclose(&flat(&recovered), &wide(&hsbk), 1e-5);
    }
}

mod test_color_roundtrips {
    use super::*;

    fn primary() -> Array2<f32> {
        array![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
    }

    fn secondary() -> Array2<f32> {
        array![[1.0, 1.0, 0.0], [0.0, 1.0, 1.0], [1.0, 0.0, 1.0]]
    }

    fn grays() -> Array2<f32> {
        array![
            [0.0, 0.0, 0.0],
            [0.25, 0.25, 0.25],
            [0.5, 0.5, 0.5],
            [0.75, 0.75, 0.75],
            [1.0, 1.0, 1.0]
        ]
    }

    fn round_trip(colors: &Array2<f32>, via: &str) -> Array2<f32> {
        conv(&conv(colors, "srgb", via), via, "srgb")
    }

    #[test]
    fn test_rgb_oklch_rgb_primaries() {
        almost_equal(&round_trip(&primary(), "oklch"), &primary(), 3);
    }

    #[test]
    fn test_rgb_oklch_rgb_secondaries() {
        almost_equal(&round_trip(&secondary(), "oklch"), &secondary(), 3);
    }

    #[test]
    fn test_rgb_oklch_rgb_grays() {
        almost_equal(&round_trip(&grays(), "oklch"), &grays(), 3);
    }

    #[test]
    fn test_rgb_oklab_rgb_primaries() {
        let recovered = round_trip(&primary(), "oklab");
        assert_allclose(&recovered.row(0).to_vec(), &[1.0, 0.0, 0.0], 0.01);
    }

    #[test]
    fn test_rgb_hsl_rgb_primaries() {
        almost_equal(&round_trip(&primary(), "hsl"), &primary(), 3);
    }

    #[test]
    fn test_rgb_hsl_rgb_grays() {
        almost_equal(&round_trip(&grays(), "hsl"), &grays(), 3);
    }

    #[test]
    fn test_okhsl_to_rgb_rainbow() {
        let okhsl = Array2::from_shape_fn((12, 3), |(i, j)| [i as f32 / 12.0, 1.0, 0.5][j]);
        let rgb = conv(&okhsl, "okhsl", "srgb");
        assert!(in_unit(&rgb));
        let mut dominant: Vec<usize> = rgb
            .axis_iter(Axis(0))
            .map(|row| (0..3).fold(0, |best, j| if row[j] > row[best] { j } else { best }))
            .collect();
        dominant.sort_unstable();
        dominant.dedup();
        assert!(
            dominant.len() >= 2,
            "Rainbow should have multiple dominant color channels"
        );
        assert!(
            rgb.iter().copied().fold(f32::MIN, f32::max) > 0.8,
            "Should have bright colors"
        );
        assert!(
            rgb.iter().copied().fold(f32::MAX, f32::min) < 0.2,
            "Should have dark components"
        );
    }

    #[test]
    fn test_okhsl_grays_roundtrip() {
        almost_equal(&round_trip(&grays(), "okhsl"), &grays(), 2);
    }

    #[test]
    fn test_oklch_hue_matches_okhsl_hue() {
        let oklch = conv(&primary(), "srgb", "oklch");
        let okhsl = conv(&primary(), "srgb", "okhsl");
        for i in 0..3 {
            assert!((oklch[[i, 2]] - okhsl[[i, 0]]).abs() < 1.5e-4);
        }
    }
}

mod test_oklab_is_signed {
    use super::*;

    #[test]
    fn test_srgb_round_trips_through_oklab() {
        for rgb in [
            [1.0_f32, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.2, 0.6, 0.9],
            [1.0, 1.0, 0.0],
            [0.5, 0.5, 0.5],
        ] {
            let pixels = Array2::from_shape_vec((1, 3), rgb.to_vec()).unwrap();
            let lab = conv(&pixels, "srgb", "oklab");
            assert_allclose(&flat(&conv(&lab, "oklab", "srgb")), &wide(&pixels), 2e-3);
        }
    }

    #[test]
    fn test_blue_and_green_have_negative_components() {
        let blue = conv(&array![[0.0_f32, 0.0, 1.0]], "srgb", "oklab");
        let green = conv(&array![[0.0_f32, 1.0, 0.0]], "srgb", "oklab");
        assert!(blue[[0, 2]] < -0.25 && green[[0, 1]] < -0.2);
    }

    #[test]
    fn test_lightness_is_still_clipped() {
        let lab = conv(&array![[1.0_f32, 1.0, 1.0]], "srgb", "oklab");
        assert!((0.0..=1.0).contains(&lab[[0, 0]]));
    }
}

mod test_hsbk_inverse {
    use super::*;

    /// Seeded uniform values in 0..1 (the Python tests use numpy's generator; any spread will do).
    fn random(rows: usize, cols: usize, seed: u64) -> Array2<f32> {
        let mut state = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        Array2::from_shape_fn((rows, cols), |_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 40) as f32) / (1u64 << 24) as f32
        })
    }

    #[test]
    fn test_any_srgb_color_comes_back_exactly() {
        let pixels = random(2000, 3, 0);
        let hsbk = conv(&pixels, "srgb", "hsbk");
        assert_eq!(hsbk.shape(), &[2000, 4]);
        assert!(in_unit(&hsbk));
        assert_allclose(&flat(&conv(&hsbk, "hsbk", "srgb")), &wide(&pixels), 1e-5);
    }

    #[test]
    fn test_any_hsbk_value_keeps_its_color() {
        let hsbk = random(2000, 4, 1);
        let srgb = conv(&hsbk, "hsbk", "srgb");
        assert_allclose(
            &flat(&conv(&conv(&srgb, "srgb", "hsbk"), "hsbk", "srgb")),
            &wide(&srgb),
            1e-5,
        );
    }

    #[test]
    fn test_a_tinted_white_keeps_its_color_but_not_its_temperature() {
        let kelvin: Vec<f32> = (0..40).map(|i| (f64::from(i) / 39.0) as f32).collect();
        let white = Array2::from_shape_fn((40, 4), |(i, j)| [0.0, 0.0, 0.7, kelvin[i]][j]);
        let srgb = conv(&white, "hsbk", "srgb");
        let recovered = conv(&srgb, "srgb", "hsbk");
        assert_allclose(&flat(&conv(&recovered, "hsbk", "srgb")), &wide(&srgb), 1e-5);
        let neutral = (6600.0 - 1500.0) / 7500.0;
        for i in 0..40 {
            assert_allclose(&[recovered[[i, 3]]], &[neutral], 1e-6);
        }
    }

    /// A color near the warm whites is that color, never a warm white with another hue mixed in:
    /// a bulb shows such a split as white.
    #[test]
    fn test_a_warm_color_keeps_its_own_hue_and_saturation() {
        let warm = array![
            [0.633_f32, 0.259, 0.117], // orange
            [0.4, 0.22, 0.15],         // brown
            [0.6, 0.1, 0.1],           // red
            [0.24, 0.3, 0.52]          // muted blue
        ];
        let hsbk = conv(&warm, "srgb", "hsbk");
        let hsv = conv(&warm, "srgb", "hsv");
        assert_allclose(
            &flat(&hsbk.slice(ndarray::s![.., ..3]).to_owned()),
            &wide(&hsv),
            1e-6,
        );
        // the orange: hue 16.5 degrees, 82% saturated
        assert_allclose(&[hsbk[[0, 0]], hsbk[[0, 1]]], &[16.5 / 360.0, 0.815], 1e-3);
    }

    #[test]
    fn test_a_saturated_color_is_plain_hsv_at_the_neutral_temperature() {
        let recovered = conv(
            &array![[0.0_f32, 0.0, 1.0], [0.0, 0.5, 0.0]],
            "srgb",
            "hsbk",
        );
        let neutral = (6600.0 - 1500.0) / 7500.0;
        assert_allclose(
            &recovered.row(0).to_vec(),
            &[2.0 / 3.0, 1.0, 1.0, neutral],
            1e-3,
        );
        assert_allclose(
            &recovered.row(1).to_vec(),
            &[1.0 / 3.0, 1.0, 0.5, neutral],
            1e-3,
        );
    }

    #[test]
    fn test_grey_is_white_at_the_neutral_temperature() {
        let recovered = conv(&array![[0.4_f32, 0.4, 0.4]], "srgb", "hsbk");
        assert_allclose(
            &recovered.row(0).to_vec(),
            &[0.0, 0.0, 0.4, (6600.0 - 1500.0) / 7500.0],
            1e-3,
        );
    }
}
