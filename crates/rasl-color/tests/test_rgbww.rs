//! The Rust-only model `rgbww` (sRGB plus a cold white and a warm white channel): its name and
//! payload type, and its conversions, which treat the white channels as rgbw's: dropped on the
//! way out, 0 on the way in.

use ndarray::{array, Array2};
use rasl_color::payloads::channel;
use rasl_color::{convert, model_type, new_color, normalize_model, Model, RGBWW};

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

#[test]
fn test_rgbww_is_a_model_of_five_columns_with_its_own_payload_type() {
    assert_eq!(normalize_model("RGBWW").unwrap(), Model::Rgbww);
    assert!(std::ptr::eq(model_type("rgbww").unwrap(), &RGBWW));
    let names: Vec<&str> = Model::Rgbww.columns().iter().map(|c| c.name).collect();
    assert_eq!(names, ["red", "green", "blue", "cold_white", "warm_white"]);
    assert_eq!(Model::Rgbww.components(), 5);
    assert_eq!(Model::Rgbww.hue_columns(), &[] as &[usize]);
    let payload = new_color(&RGBWW, array![[0.1, 0.2, 0.3, 0.4, 0.5]], None).unwrap();
    assert_eq!(payload.tags().model.as_deref(), Some("rgbww"));
    assert_eq!(channel(&payload, "warm_white").unwrap().to_vec(), [0.5]);
    assert_eq!(channel(&payload, "cold_white").unwrap().to_vec(), [0.4]);
    assert!(new_color(&RGBWW, Array2::zeros((1, 4)), None).is_err());
}

#[test]
fn test_its_white_channels_are_dropped_out_and_zero_in_as_rgbw_s_are() {
    let rgbww = array![[1.0, 0.5, 0.25, 0.8, 0.6], [0.0, 0.0, 0.0, 1.0, 1.0]];
    let rgbw = array![[1.0, 0.5, 0.25, 0.8], [0.0, 0.0, 0.0, 1.0]];
    for to in [
        Model::Srgb,
        Model::Oklab,
        Model::Hsv,
        Model::Hsbk,
        Model::Xyy,
    ] {
        close(
            &conv(&rgbww, Model::Rgbww, to),
            &conv(&rgbw, Model::Rgbw, to),
            1e-6,
        );
    }
    close(
        &conv(&rgbww, Model::Rgbww, Model::Srgb),
        &array![[1.0, 0.5, 0.25], [0.0, 0.0, 0.0]],
        1e-3,
    );
    // In: sRGB's colour, both whites 0, from every family of models
    let srgb = array![[0.9, 0.3, 0.1], [1.0, 1.0, 1.0]];
    for from in [Model::Srgb, Model::Oklch, Model::Hsv, Model::Hsbk] {
        let there = conv(&conv(&srgb, Model::Srgb, from), from, Model::Rgbww);
        assert_eq!(there.ncols(), 5);
        close(
            &there.slice(ndarray::s![.., ..3]).to_owned(),
            &conv(&conv(&srgb, Model::Srgb, from), from, Model::Srgb),
            1e-3,
        );
        assert!(there
            .column(3)
            .iter()
            .chain(there.column(4))
            .all(|&w| w == 0.0));
    }
    // rgbw and rgbww meet through sRGB
    close(
        &conv(&rgbw, Model::Rgbw, Model::Rgbww),
        &array![[1.0, 0.5, 0.25, 0.0, 0.0], [0.0, 0.0, 0.0, 0.0, 0.0]],
        1e-3,
    );
}

#[test]
fn test_values_outside_0_to_1_are_clipped_into_it() {
    let wild = array![[1.5, -0.25, 2.0]];
    let out = conv(&wild, Model::Oklab, Model::Rgbww);
    assert!(out.iter().all(|v| (0.0..=1.0).contains(v)), "{out:?}");
}
