//! The Rust-only models `hsv` (HSV over sRGB) and `xyy` (CIE 1931 xyY): their known values,
//! their round trips through every hub model, and HSBK's kelvin column.

use ndarray::{array, Array2};
use rasl_color::{
    convert, kelvin_to_hsbk, model_type, new_color, normalize_model, Model, HSBK_MAX_KELVIN,
    HSBK_MIN_KELVIN, HSV, XYY,
};

fn conv(data: &Array2<f32>, from: Model, to: Model) -> Array2<f32> {
    convert(data.view(), from, to).unwrap()
}

fn close(actual: &Array2<f32>, desired: &Array2<f32>, atol: f32) {
    assert_eq!(actual.shape(), desired.shape());
    for (a, d) in actual.iter().zip(desired) {
        assert!(
            (a - d).abs() <= atol,
            "{actual:?} != {desired:?} within {atol}"
        );
    }
}

/// sRGB colours across the cube: primaries, secondaries, grays and mixes.
fn colours() -> Array2<f32> {
    array![
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [1.0, 1.0, 0.0],
        [0.0, 1.0, 1.0],
        [1.0, 0.0, 1.0],
        [1.0, 1.0, 1.0],
        [0.5, 0.5, 0.5],
        [0.2, 0.6, 0.4],
        [0.9, 0.3, 0.1],
    ]
}

#[test]
fn test_names_parse_and_have_their_own_payload_types() {
    assert_eq!(normalize_model("hsv").unwrap(), Model::Hsv);
    assert_eq!(normalize_model("xyY").unwrap(), Model::Xyy);
    assert!(std::ptr::eq(model_type("hsv").unwrap(), &HSV));
    assert!(std::ptr::eq(model_type("xyy").unwrap(), &XYY));
    assert_eq!(Model::Hsv.hue_columns(), &[0]);
    assert_eq!(Model::Xyy.hue_columns(), &[] as &[usize]);
    let names: Vec<&str> = Model::Xyy.columns().iter().map(|c| c.name).collect();
    assert_eq!(names, ["x", "y", "Y"]);
}

#[test]
fn test_hsv_is_the_colour_wheel() {
    let hsv = array![
        [0.0, 1.0, 1.0],
        [1.0 / 3.0, 1.0, 1.0],
        [2.0 / 3.0, 1.0, 1.0],
        [0.0, 0.0, 1.0],
        [0.5, 0.5, 1.0],
    ];
    let rgb = conv(&hsv, Model::Hsv, Model::Srgb);
    close(
        &rgb,
        &array![
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            [0.5, 1.0, 1.0]
        ],
        1e-6,
    );
}

#[test]
fn test_xyy_of_srgb_white_is_d65_at_luminance_1() {
    let xyy = conv(&array![[1.0, 1.0, 1.0]], Model::Srgb, Model::Xyy);
    close(&xyy, &array![[0.3127, 0.3290, 1.0]], 2e-4);
    // sRGB's red primary
    let red = conv(&array![[1.0, 0.0, 0.0]], Model::Srgb, Model::Xyy);
    close(&red, &array![[0.64, 0.33, 0.2126]], 2e-4);
}

#[test]
fn test_black_has_d65_chromaticity_and_a_y_of_0_is_black() {
    let black = conv(&array![[0.0, 0.0, 0.0]], Model::Srgb, Model::Xyy);
    close(&black, &array![[0.3127, 0.3290, 0.0]], 1e-6);
    let rgb = conv(&array![[0.3, 0.0, 1.0]], Model::Xyy, Model::Srgb);
    close(&rgb, &array![[0.0, 0.0, 0.0]], 0.0);
}

#[test]
fn test_srgb_round_trips_through_hsv_and_xyy() {
    for via in [Model::Hsv, Model::Xyy] {
        let there = conv(&colours(), Model::Srgb, via);
        let back = conv(&there, via, Model::Srgb);
        // colour-science's sRGB matrices are 4-digit, not exact inverses: about 6e-4 apart
        close(&back, &colours(), 1e-3);
    }
}

#[test]
fn test_hsv_and_xyy_round_trip_through_the_hub_models() {
    for model in [Model::Hsv, Model::Xyy] {
        let values = conv(&colours(), Model::Srgb, model);
        for hub in [Model::Linear, Model::Oklab, Model::Oklch, Model::Hsl] {
            let back = conv(&conv(&values, model, hub), hub, model);
            // A gray's hue is 0 either way; compare in sRGB, where every model meets
            close(
                &conv(&back, model, Model::Srgb),
                &conv(&values, model, Model::Srgb),
                1e-3,
            );
        }
    }
}

#[test]
fn test_results_stay_in_range_and_payloads_take_three_columns() {
    let wild = array![[1.5, -0.25, 2.0], [-1.0, 0.5, 0.5]];
    for model in [Model::Hsv, Model::Xyy] {
        let out = conv(&wild, Model::Oklab, model);
        assert!(
            out.iter().all(|v| (0.0..=1.0).contains(v)),
            "{model}: {out:?}"
        );
        let payload = new_color(model_type(model.name()).unwrap(), out, None).unwrap();
        assert_eq!(payload.tags().model.as_deref(), Some(model.name()));
        assert!(new_color(
            model_type(model.name()).unwrap(),
            Array2::zeros((1, 4)),
            None
        )
        .is_err());
    }
}

#[test]
fn test_kelvin_maps_onto_hsbk_s_kelvin_column() {
    assert_eq!(kelvin_to_hsbk(HSBK_MIN_KELVIN), 0.0);
    assert_eq!(kelvin_to_hsbk(HSBK_MAX_KELVIN), 1.0);
    assert_eq!(kelvin_to_hsbk(5250.0), 0.5);
    assert_eq!(kelvin_to_hsbk(100.0), 0.0);
    assert_eq!(kelvin_to_hsbk(20_000.0), 1.0);
}
