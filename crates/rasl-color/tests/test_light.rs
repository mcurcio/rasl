//! Port of tests/color/test_light.py: a colour's largest channel in linear light, scaling it, and the
//! sRGB transfer function. Python passes payloads; so do these.

mod common;

use common::assert_allclose;
use ndarray::{array, Array2};
use rasl_color::light::{
    light_linear, peak_light, scale_light, srgb_decode, srgb_encode, Factor, LIGHT_MODELS,
};
use rasl_color::payloads::type_of_model;
use rasl_color::{convert, new_color, Model};
use rasl_signal::{MatrixPayload, Payload};

/// Seeded uniform values in `low..high`.
fn uniform(n: usize, seed: u64, low: f64, high: f64) -> Vec<f64> {
    let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
    (0..n)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            low + (high - low) * ((state >> 11) as f64 / (1u64 << 53) as f64)
        })
        .collect()
}

fn srgb() -> Array2<f32> {
    Array2::from_shape_vec(
        (64, 3),
        uniform(192, 17, 0.0, 1.0)
            .into_iter()
            .map(|v| v as f32)
            .collect(),
    )
    .unwrap()
}

fn conv(rows: &Array2<f32>, from: Model, to: Model) -> Array2<f32> {
    convert(rows.view(), from, to).unwrap()
}

fn max_rows(a: &Array2<f32>) -> Vec<f64> {
    a.rows()
        .into_iter()
        .map(|r| f64::from(r.iter().copied().fold(f32::MIN, f32::max)))
        .collect()
}

fn linear_of(model: Model, rows: &Array2<f32>) -> Vec<f64> {
    rows.rows()
        .into_iter()
        .flat_map(|r| light_linear(model, [r[0], r[1], r[2]].map(f64::from)).unwrap())
        .collect()
}

/// `rows` as a payload of `model`'s own type.
fn color(model: Model, rows: ndarray::ArrayView2<'_, f32>) -> Payload {
    new_color(type_of_model(model), rows.to_owned(), None)
        .unwrap()
        .into()
}

/// `rows` as a plain matrix payload.
fn plain(rows: ndarray::ArrayView2<'_, f32>) -> Payload {
    MatrixPayload::new(rows.to_owned()).into()
}

#[test]
fn test_srgb_encode_and_decode_are_inverse_and_unclipped_without_a_warning() {
    for v in [-0.2, 0.0, 0.002, 0.04, 0.5, 1.0, 1.5] {
        assert!((srgb_encode(srgb_decode(v)) - v).abs() <= 1e-12, "{v}"); // float64 kept
    }
    assert!(srgb_decode(1.5) > 1.0 && srgb_decode(-0.2) < 0.0);
    let half = conv(&Array2::from_elem((1, 3), 0.5), Model::Srgb, Model::Linear);
    assert!((srgb_decode(0.5) - f64::from(half[[0, 0]])).abs() <= 1e-6);
}

#[test]
fn test_peak_light_is_the_largest_linear_channel_from_any_model() {
    let srgb = srgb();
    let want = max_rows(&conv(&srgb, Model::Srgb, Model::Linear));
    for model in [
        Model::Srgb,
        Model::Linear,
        Model::Oklab,
        Model::Oklch,
        Model::Hsl,
    ] {
        let rows = conv(&srgb, Model::Srgb, model);
        let got: Vec<f32> = peak_light(&color(model, rows.view()))
            .unwrap()
            .iter()
            .map(|&v| v as f32)
            .collect();
        assert_allclose(&got, &want, 1e-4); // float32 round trips
    }
}

#[test]
fn test_peak_light_is_unclipped_for_a_colour_brighter_than_the_gamut() {
    let peaks = peak_light(&color(
        Model::Oklab,
        array![[1.2_f32, 0.0, 0.0], [0.9, 0.2, 0.1]].view(),
    ))
    .unwrap();
    let white = 1.2_f64.powi(3); // white: every linear channel is L cubed
    assert!((peaks[0] - white).abs() <= 1e-4 * white);
    assert!(peaks[1] > 1.0);
}

#[test]
fn test_peak_light_gives_nan_for_a_nan_row_without_a_warning_and_reads_a_plain_matrix_as_srgb() {
    let peaks = peak_light(&color(
        Model::Oklab,
        array![[f32::NAN, 0.1, 0.1], [0.5, 0.0, 0.0]].view(),
    ))
    .unwrap();
    assert!(peaks[0].is_nan() && (peaks[1] - 0.125).abs() <= 1.25e-5);
    // a plain matrix is read as sRGB (the payload rule; rasl-color's payload tests check the reading)
    let peak = peak_light(&plain(array![[0.5_f32, 0.25, 0.0]].view())).unwrap()[0];
    assert!((peak - srgb_decode(0.5)).abs() <= 1e-6 * srgb_decode(0.5));
}

#[test]
fn test_scale_light_scales_linear_light_in_the_colour_s_own_model() {
    let srgb = srgb();
    let factor = uniform(64, 18, 0.0, 1.0);
    for model in [Model::Srgb, Model::Linear, Model::Oklab, Model::Oklch] {
        let rows = conv(&srgb, Model::Srgb, model);
        let out = scale_light(&color(model, rows.view()), Factor::PerRow(&factor)).unwrap();
        // Every linear channel times its row's factor (read by the model's own exact reading of light)
        let want: Vec<f64> = linear_of(model, &rows)
            .iter()
            .enumerate()
            .map(|(i, v)| v * factor[i / 3])
            .collect();
        let got: Vec<f32> = linear_of(model, &out).iter().map(|&v| v as f32).collect();
        assert_allclose(&got, &want, 2e-6);
        let before = peak_light(&color(model, rows.view())).unwrap();
        let after: Vec<f32> = peak_light(&color(model, out.view()))
            .unwrap()
            .iter()
            .map(|&v| v as f32)
            .collect();
        let want: Vec<f64> = before.iter().zip(&factor).map(|(p, f)| p * f).collect();
        assert_allclose(&after, &want, 2e-6);
    }
}

#[test]
fn test_scale_light_keeps_an_oklch_hue_and_chroma_over_lightness_exactly() {
    let rows = conv(&srgb(), Model::Srgb, Model::Oklch);
    let out = scale_light(&color(Model::Oklch, rows.view()), Factor::All(0.3)).unwrap();
    assert_eq!(out.column(2), rows.column(2));
    for i in 0..rows.nrows() {
        let (a, b) = (out[[i, 1]] / out[[i, 0]], rows[[i, 1]] / rows[[i, 0]]);
        assert!((a - b).abs() <= 1e-6 * b.abs(), "row {i}: {a} vs {b}");
    }
}

#[test]
fn test_scale_light_keeps_an_out_of_gamut_colour_s_negative_channel_and_its_hue() {
    let lab = array![[0.6_f32, -0.3, 0.05]];
    let out = scale_light(&color(Model::Oklab, lab.view()), Factor::All(0.2)).unwrap();
    for c in 1..3 {
        let (a, b) = (out[[0, c]] / out[[0, 0]], lab[[0, c]] / lab[[0, 0]]);
        assert!((a - b).abs() <= 1e-6 * b.abs()); // same hue and chroma ratio
    }
    let (after, before) = (
        peak_light(&color(Model::Oklab, out.view())).unwrap()[0],
        peak_light(&color(Model::Oklab, lab.view())).unwrap()[0],
    );
    assert!((after - 0.2 * before).abs() <= 1e-5 * (0.2 * before).abs());
    let linear = light_linear(
        Model::Oklab,
        [out[[0, 0]], out[[0, 1]], out[[0, 2]]].map(f64::from),
    )
    .unwrap();
    assert!(linear.iter().copied().fold(f64::MAX, f64::min) < 0.0); // not clipped
}

#[test]
fn test_scale_light_in_rec709_is_exact_within_video_range_and_0_gives_its_black() {
    let rows = conv(&srgb(), Model::Srgb, Model::Rec709RgbPrime);
    let out = scale_light(&color(Model::Rec709RgbPrime, rows.view()), Factor::All(0.5)).unwrap();
    let got: Vec<f32> = conv(&out, Model::Rec709RgbPrime, Model::Linear)
        .iter()
        .copied()
        .collect();
    let want: Vec<f64> = conv(&rows, Model::Rec709RgbPrime, Model::Linear)
        .iter()
        .map(|&v| f64::from(v) * 0.5)
        .collect();
    assert_allclose(&got, &want, 1e-5);
    let black = scale_light(
        &color(Model::Rec709RgbPrime, rows.slice(ndarray::s![..1, ..])),
        Factor::All(0.0),
    )
    .unwrap();
    assert_allclose(
        &black.iter().copied().collect::<Vec<_>>(),
        &[16.0 / 255.0; 3],
        1e-6,
    );
}

#[test]
fn test_scale_light_reads_a_plain_matrix_as_srgb_and_keeps_nan() {
    let out = scale_light(
        &plain(array![[0.5_f32, 0.25, f32::NAN]].view()),
        Factor::All(0.5),
    )
    .unwrap();
    let want = srgb_encode(srgb_decode(0.5) * 0.5);
    assert!((f64::from(out[[0, 0]]) - want).abs() <= 1e-6 * want && out[[0, 2]].is_nan());
}

#[test]
fn test_scale_light_refuses_a_model_it_cannot_scale_a_negative_factor_and_a_wrong_shape() {
    let mut names: Vec<&str> = LIGHT_MODELS.iter().map(|m| m.name()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["linear", "oklab", "oklch", "rec709_rgb_prime", "srgb"]
    );
    let err = scale_light(
        &color(Model::Hsl, Array2::from_elem((1, 3), 0.5).view()),
        Factor::All(0.5),
    )
    .unwrap_err();
    assert!(err.message().contains("cannot be scaled in hsl"), "{err}");
    let two = srgb().slice(ndarray::s![..2, ..]).to_owned();
    let err = scale_light(
        &color(Model::Srgb, two.view()),
        Factor::PerRow(&[0.5, -0.1]),
    )
    .unwrap_err();
    assert!(err.message().contains("0 or more"), "{err}");
    let err = scale_light(
        &color(Model::Srgb, two.view()),
        Factor::PerRow(&[0.5, 0.5, 0.5]),
    )
    .unwrap_err();
    assert!(err.message().contains("one per row"), "{err}");
}

#[test]
fn test_peak_light_reads_rec709_exactly() {
    let rows = conv(&srgb(), Model::Srgb, Model::Rec709RgbPrime);
    let got: Vec<f32> = peak_light(&color(Model::Rec709RgbPrime, rows.view()))
        .unwrap()
        .iter()
        .map(|&v| v as f32)
        .collect();
    assert_allclose(
        &got,
        &max_rows(&conv(&rows, Model::Rec709RgbPrime, Model::Linear)),
        1e-6,
    );
}
