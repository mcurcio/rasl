//! Port of tests/color/test_models.py: the color models' facts, components, ranges, hue columns,
//! and keeping values inside a model.

mod common;

use common::assert_allclose;
use ndarray::{array, Array2};
use rasl_color::{clamp_to_model, convert, difference, hue_columns, wrap_hues, Model};

fn flat(a: &Array2<f32>) -> Vec<f32> {
    a.iter().copied().collect()
}

#[test]
fn test_each_model_s_own_payload_type_has_its_number_of_components() {
    for model in Model::ALL {
        let ty = rasl_signal::get_payload_type(&format!("color:{model}")).unwrap();
        assert_eq!(ty.components, Some(model.columns().len()));
        assert_eq!(ty.components, Some(model.components()));
    }
}

#[test]
fn test_hue_columns_are_the_angle_columns() {
    for (model, hues) in [
        ("hsl", &[0][..]),
        ("okhsl", &[0]),
        ("okhsv", &[0]),
        ("hsv", &[0]),
        ("hsbk", &[0]),
        ("xyy", &[]),
        ("oklch", &[2]),
        ("oklab", &[]),
        ("srgb", &[]),
    ] {
        assert_eq!(hue_columns(model).unwrap(), hues, "{model}");
    }
}

#[test]
fn test_hue_columns_takes_an_alias_and_refuses_an_unknown_model() {
    assert_eq!(hue_columns("rgb").unwrap(), &[] as &[usize]);
    let err = hue_columns("cmyk").unwrap_err();
    assert!(err.message().contains("Unknown color model"), "{err}");
}

#[test]
fn test_clamp_wraps_hue_columns_and_clips_the_rest_to_their_range() {
    let out = clamp_to_model(
        array![[1.2, -0.5, 1.25], [0.5, 0.1, -0.25]].view(),
        Model::Oklch,
    )
    .unwrap();
    assert_allclose(&flat(&out), &[1.0, 0.0, 0.25, 0.5, 0.1, 0.75], 1e-6);
    let out = clamp_to_model(array![[-0.25, 1.5, 0.5]].view(), Model::Hsl).unwrap();
    assert_allclose(&flat(&out), &[0.75, 1.0, 0.5], 1e-6);
}

#[test]
fn test_clamp_keeps_oklab_s_signed_a_and_b_and_oklch_s_chroma_above_1() {
    let out = clamp_to_model(array![[1.2, -0.5, 1.25]].view(), Model::Oklab).unwrap();
    assert_allclose(&flat(&out), &[1.0, -0.5, 1.25], 0.0);
    assert_eq!(Model::Oklch.columns()[1].high, f64::INFINITY);
    let out = clamp_to_model(array![[0.5, 1.5, 0.1]].view(), Model::Oklch).unwrap();
    assert_allclose(&flat(&out), &[0.5, 1.5, 0.1], 0.0);
}

#[test]
fn test_clamp_keeps_nan_returns_a_new_array_and_refuses_a_wrong_width() {
    let data = array![[f32::NAN, 2.0, 0.5]];
    let out = clamp_to_model(data.view(), Model::Srgb).unwrap();
    assert!(out[[0, 0]].is_nan() && out[[0, 1]] == 1.0 && out.as_ptr() != data.as_ptr());
    let err = clamp_to_model(Array2::<f32>::zeros((2, 4)).view(), Model::Srgb).unwrap_err();
    assert!(err.message().contains("k x 3"), "{err}");
    assert_eq!(err.message(), "srgb values are k x 3, got shape (2, 4)");
}

#[test]
fn test_a_conversion_keeps_its_result_inside_the_target_model() {
    // Far outside sRGB: OKLab keeps signed a and b; sRGB is clipped to 0..1
    let lab = array![[0.6_f32, -0.35, 0.3]];
    let lch = convert(lab.view(), Model::Oklab, Model::Oklch).unwrap();
    assert!(convert(lch.view(), Model::Oklch, Model::Oklab).unwrap()[[0, 1]] < 0.0);
    let srgb = convert(lab.view(), Model::Oklab, Model::Srgb).unwrap();
    assert!(srgb.iter().all(|&v| (0.0..=1.0).contains(&v)));
}

#[test]
fn test_difference_takes_each_hue_column_the_short_way_and_the_rest_plainly() {
    // OKLCH: L and C subtract plainly; the hue 0.95 -> 0.05 is +0.1 turn through 0, not -0.9
    let d = difference(
        array![[0.6, 0.1, 0.05]].view(),
        array![[0.5, 0.2, 0.95]].view(),
        Some(Model::Oklch),
    )
    .unwrap();
    assert_allclose(&flat(&d), &[0.1, -0.1, 0.1], 1e-6);
    // HSL: the hue is column 0; 0.1 -> 0.8 is -0.3 turn
    let d = difference(
        array![[0.8, 0.5, 0.5]].view(),
        array![[0.1, 0.5, 0.25]].view(),
        Some(Model::Hsl),
    )
    .unwrap();
    assert_allclose(&flat(&d), &[-0.3, 0.0, 0.25], 1e-6);
    // No hue column, or no model: plain subtraction, broadcast one row against many
    let d = difference(
        array![[0.95, -0.4, 0.3]].view(),
        array![[0.05, 0.5, 0.3], [0.0, 0.0, 0.0]].view(),
        Some(Model::Oklab),
    )
    .unwrap();
    assert_allclose(&flat(&d), &[0.9, -0.9, 0.0, 0.95, -0.4, 0.3], 1e-6);
    let d = difference(array![[0.95]].view(), array![[0.05]].view(), None).unwrap();
    assert_allclose(&flat(&d), &[0.9], 1e-6);
}

#[test]
fn test_difference_of_exactly_half_a_turn_is_minus_half_and_keeps_nan() {
    let out = difference(
        array![[0.75, 0.5, f32::NAN]].view(),
        array![[0.25, 0.5, 0.5]].view(),
        Some(Model::Hsl),
    )
    .unwrap();
    assert!((out[[0, 0]] + 0.5).abs() < 1e-6 && out[[0, 2]].is_nan());
}

#[test]
fn test_difference_and_wrap_hues_refuse_a_width_the_model_does_not_have() {
    let z = Array2::<f32>::zeros((1, 4));
    let err = difference(z.view(), z.view(), Some(Model::Oklch)).unwrap_err();
    assert!(err.message().contains("k x 3"), "{err}");
    let err = wrap_hues(Array2::<f32>::zeros((1, 3)).view(), Some(Model::Hsbk)).unwrap_err();
    assert!(err.message().contains("k x 4"), "{err}");
}

#[test]
fn test_wrap_hues_puts_hues_back_on_the_wheel_and_clips_nothing_else() {
    let data = array![[1.25_f32, -0.5, 1.5], [-0.25, 2.0, -1.0]];
    let out = wrap_hues(data.view(), Some(Model::Hsl)).unwrap();
    assert_allclose(&flat(&out), &[0.25, -0.5, 1.5, 0.75, 2.0, -1.0], 1e-6);
    assert!(out.as_ptr() != data.as_ptr());
    let same: Vec<f64> = data.iter().map(|&v| f64::from(v)).collect();
    assert_allclose(&flat(&wrap_hues(data.view(), None).unwrap()), &same, 0.0);
    assert_allclose(
        &flat(&wrap_hues(data.view(), Some(Model::Srgb)).unwrap()),
        &same,
        0.0,
    );
}

#[test]
fn test_a_tiny_negative_hue_wraps_to_0_never_1() {
    let data = array![[-1e-9_f32, 0.5, 0.5], [f32::NAN, 0.5, 0.5]];
    for out in [
        wrap_hues(data.view(), Some(Model::Hsl)).unwrap(),
        clamp_to_model(data.view(), Model::Hsl).unwrap(),
    ] {
        assert!(out[[0, 0]] == 0.0 && out[[1, 0]].is_nan());
    }
}
