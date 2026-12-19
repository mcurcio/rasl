//! Port of tests/color/test_payloads.py: the generic colour type and each model's own type.
//! Python's parametrized tests loop over the cases here.

use ndarray::{array, Array2};
use rasl_color::payloads::{channel, set_channel, ChannelValue};
use rasl_color::{
    as_model, convert, new_color, new_generic_color, ColorError, Model, COLOR, HSBK, HSL, HSV,
    LINEAR, OKHSL, OKHSV, OKLAB, OKLCH, REC709_RGB_PRIME, RGB, RGBW, RGBWW, XYY,
};
use rasl_signal::{get_payload_type, MatrixPayload, Payload, PayloadType};

const MODEL_TYPES: [&PayloadType; 13] = [
    &HSV,
    &XYY,
    &RGB,
    &LINEAR,
    &REC709_RGB_PRIME,
    &HSL,
    &OKLAB,
    &OKLCH,
    &OKHSL,
    &OKHSV,
    &RGBW,
    &RGBWW,
    &HSBK,
];

fn width(ty: &'static PayloadType) -> usize {
    ty.components.unwrap()
}

fn close(actual: &[f32], desired: &[f32], atol: f32) {
    assert_eq!(actual.len(), desired.len());
    for (a, d) in actual.iter().zip(desired) {
        assert!(
            (a - d).abs() <= atol + 1e-7 * d.abs(),
            "{actual:?} != {desired:?}"
        );
    }
}

#[test]
fn test_repeat_keeps_the_class_and_the_component_count() {
    for ty in MODEL_TYPES {
        let payload = new_color(ty, Array2::from_elem((2, width(ty)), 0.25), None).unwrap();
        let repeated = payload.repeat(3);
        assert!(std::ptr::eq(repeated.payload_type(), ty));
        assert_eq!(repeated.data().dim(), (6, width(ty)));
        assert_eq!(repeated.tags().model, payload.tags().model);
    }
}

#[test]
fn test_repeat_once_is_the_same_payload() {
    let payload = new_color(&RGB, Array2::zeros((2, 3)), None).unwrap();
    let once = payload.repeat(1);
    assert!(std::sync::Arc::ptr_eq(
        once.shared_data(),
        payload.shared_data()
    ));
}

#[test]
fn test_the_generic_class_takes_its_component_count_from_the_model() {
    for (model, components) in [
        (Model::Srgb, 3),
        (Model::Oklch, 3),
        (Model::Rgbw, 4),
        (Model::Rgbww, 5),
        (Model::Hsbk, 4),
    ] {
        let payload = new_generic_color(model, Array2::zeros((2, components)), None).unwrap();
        assert_eq!(payload.data().dim(), (2, components));
        assert_eq!(payload.repeat(2).data().dim(), (4, components));
        let err = new_generic_color(model, Array2::zeros((2, components + 1)), None).unwrap_err();
        assert!(
            err.message()
                .contains(&format!("expects data with {components} components")),
            "{err}"
        );
    }
}

#[test]
fn test_every_color_class_has_the_color_repr() {
    for ty in MODEL_TYPES {
        let payload = new_color(ty, Array2::zeros((1, width(ty))), None).unwrap();
        let repr = payload.repr();
        let model = payload.tags().model.as_deref().unwrap().to_string();
        assert!(repr.contains(&format!("model={model}")), "{repr}");
    }
}

#[test]
fn test_channel_properties_read_and_write_a_component() {
    let mut payload = new_color(&HSL, array![[0.1, 0.2, 0.3], [0.4, 0.5, 0.6]], None).unwrap();
    close(
        &channel(&payload, "hue").unwrap().to_vec(),
        &[0.1, 0.4],
        0.0,
    );
    close(
        &channel(&payload, "saturation").unwrap().to_vec(),
        &[0.2, 0.5],
        0.0,
    );
    set_channel(&mut payload, "hue", ChannelValue::All(0.9)).unwrap();
    close(&payload.data().column(0).to_vec(), &[0.9, 0.9], 0.0);
    let mut hsbk = new_color(&HSBK, Array2::zeros((2, 4)), None).unwrap();
    set_channel(&mut hsbk, "kelvin", ChannelValue::PerElement(&[0.25, 0.75])).unwrap();
    close(&hsbk.data().column(3).to_vec(), &[0.25, 0.75], 0.0);
}

#[test]
fn test_rgb_is_a_name_for_the_srgb_payload() {
    assert!(std::ptr::eq(get_payload_type("color:rgb").unwrap(), &RGB));
    assert!(std::ptr::eq(get_payload_type("color:srgb").unwrap(), &RGB));
}

#[test]
fn test_repr_names_the_class() {
    for ty in MODEL_TYPES {
        let payload = new_color(ty, Array2::zeros((1, width(ty))), None).unwrap();
        assert!(
            payload.repr().starts_with(&format!("{}<", ty.class_name)),
            "{}",
            payload.repr()
        );
    }
}

#[test]
fn test_as_model_hands_back_a_payload_already_of_the_model_itself() {
    let lab = new_color(&OKLAB, array![[0.5, 0.1, -0.1], [f32::NAN, 0.0, 0.0]], None).unwrap();
    let out = as_model(&lab.clone().into(), &OKLAB).unwrap();
    assert!(std::sync::Arc::ptr_eq(out.shared_data(), lab.shared_data()));
    assert!(std::ptr::eq(out.payload_type(), &OKLAB));
}

#[test]
fn test_as_model_retypes_a_generic_color_of_the_model_without_converting() {
    let generic = new_generic_color(Model::Oklab, array![[0.5, 0.1, -0.1]], None).unwrap();
    let out = as_model(&generic.clone().into(), &OKLAB).unwrap();
    assert!(std::ptr::eq(out.payload_type(), &OKLAB));
    assert!(std::sync::Arc::ptr_eq(
        out.shared_data(),
        generic.shared_data()
    ));
}

#[test]
fn test_as_model_converts_any_other_model_and_keeps_a_nan_row_nan_without_a_warning() {
    let srgb: Array2<f32> = array![[1.0, 0.0, 0.0], [f32::NAN, 0.5, 0.5], [0.2, 0.4, 0.6]];
    let out = as_model(&new_color(&RGB, srgb.clone(), None).unwrap().into(), &OKLCH).unwrap();
    assert!(std::ptr::eq(out.payload_type(), &OKLCH));
    assert!(out.data().row(1).iter().all(|v| v.is_nan()));
    let finite = ndarray::stack![ndarray::Axis(0), srgb.row(0), srgb.row(2)];
    let want = convert(finite.view(), Model::Srgb, Model::Oklch).unwrap();
    for (got, row) in [(0, 0), (2, 1)] {
        close(&out.data().row(got).to_vec(), &want.row(row).to_vec(), 1e-6);
    }
}

#[test]
fn test_as_model_reads_a_plain_k_x_3_matrix_as_srgb() {
    let blue: Array2<f32> = array![[0.0, 0.0, 1.0]];
    let out = as_model(&MatrixPayload::new(blue.clone()).into(), &OKLAB).unwrap();
    let want = convert(blue.view(), Model::Srgb, Model::Oklab).unwrap();
    close(&out.data().row(0).to_vec(), &want.row(0).to_vec(), 1e-6);
}

#[test]
fn test_as_model_refuses_the_generic_type_and_a_plain_matrix_not_3_wide() {
    let rgb: Payload = new_color(&RGB, Array2::zeros((1, 3)), None).unwrap().into();
    let err = as_model(&rgb, &COLOR).unwrap_err();
    assert!(
        matches!(&err, ColorError::Type(m) if m.contains("concrete")),
        "{err:?}"
    );
    let err = as_model(&MatrixPayload::new(Array2::zeros((2, 1))).into(), &OKLAB).unwrap_err();
    assert!(matches!(err, ColorError::Coercion(_)), "{err:?}");
}

/// Python's `TestColorPayloadToModel` (in tests/color/test_convert.py).
mod test_color_payload_to_model {
    use super::*;
    use rasl_color::to_model;

    fn almost_equal(actual: &Array2<f32>, desired: &Array2<f32>, decimal: i32) {
        let limit = 1.5 * 10f64.powi(-decimal);
        for (a, d) in actual.iter().zip(desired) {
            assert!(
                (f64::from(*a) - f64::from(*d)).abs() < limit,
                "{actual:?} vs {desired:?}"
            );
        }
    }

    fn in_unit_range(payload: &MatrixPayload) -> bool {
        payload.data().iter().all(|v| (0.0..=1.0).contains(v))
    }

    #[test]
    fn test_to_model_same_returns_self() {
        let payload = new_color(&RGB, array![[0.5, 0.5, 0.5]], None).unwrap();
        let result = to_model(&payload, &RGB).unwrap();
        assert!(std::sync::Arc::ptr_eq(
            result.shared_data(),
            payload.shared_data()
        ));
    }

    #[test]
    fn test_to_model_converts() {
        let payload = new_color(&RGB, array![[1.0, 0.0, 0.0]], None).unwrap();
        let result = to_model(&payload, &OKLCH).unwrap();
        assert_eq!(result.tags().model.as_deref(), Some("oklch"));
        assert!(std::ptr::eq(result.payload_type(), &OKLCH));
        assert!(!std::sync::Arc::ptr_eq(
            result.shared_data(),
            payload.shared_data()
        ));
    }

    #[test]
    fn test_to_model_okhsl() {
        let payload = new_color(&RGB, array![[0.8, 0.3, 0.5]], None).unwrap();
        let result = to_model(&payload, &OKHSL).unwrap();
        assert_eq!(result.tags().model.as_deref(), Some("okhsl"));
        assert!(std::ptr::eq(result.payload_type(), &OKHSL));
        assert!(in_unit_range(&result));
    }

    #[test]
    fn test_to_model_uses_target_encoding() {
        let payload =
            new_generic_color(Model::Srgb, array![[0.5, 0.5, 0.5]], Some("linear")).unwrap();
        let result = to_model(&payload, &OKLCH).unwrap();
        assert_eq!(result.tags().encoding.as_deref(), Some("srgb"));
    }

    #[test]
    fn test_to_model_requires_subclass() {
        let payload = new_color(&RGB, array![[0.5, 0.5, 0.5]], None).unwrap();
        let err = to_model(&payload, &COLOR).unwrap_err();
        assert!(
            matches!(&err, ColorError::Type(m) if m.contains("requires a concrete ColorPayload subclass")),
            "{err:?}"
        );
    }

    #[test]
    fn test_to_model_roundtrip() {
        let data: Array2<f32> = array![[0.8, 0.3, 0.5]];
        let payload = new_color(&RGB, data.clone(), None).unwrap();
        let oklch = to_model(&payload, &OKLCH).unwrap();
        let recovered = to_model(&oklch, &RGB).unwrap();
        almost_equal(recovered.data(), &data, 4);
    }

    #[test]
    fn test_to_model_rec709() {
        let linear: Array2<f32> = array![[0.05, 0.2, 0.7]];
        let payload = new_color(&LINEAR, linear.clone(), None).unwrap();
        let rec709 = to_model(&payload, &REC709_RGB_PRIME).unwrap();
        assert_eq!(rec709.tags().model.as_deref(), Some("rec709_rgb_prime"));
        assert!(std::ptr::eq(rec709.payload_type(), &REC709_RGB_PRIME));
        assert!(in_unit_range(&rec709));
        let recovered = to_model(&rec709, &LINEAR).unwrap();
        almost_equal(recovered.data(), &linear, 4);
    }

    #[test]
    fn test_to_model_hsbk() {
        let payload = new_color(&RGB, array![[0.2, 0.6, 0.9]], None).unwrap();
        let hsbk = to_model(&payload, &HSBK).unwrap();
        assert_eq!(hsbk.tags().model.as_deref(), Some("hsbk"));
        assert!(std::ptr::eq(hsbk.payload_type(), &HSBK));
        assert_eq!(hsbk.data().dim(), (1, 4));
        assert!(in_unit_range(&hsbk));
    }
}

/// The signal contract's per-type conversion: every model's type names its model and converts a
/// colour of any other model into itself.
#[test]
fn every_model_type_names_its_model_and_converts_into_itself() {
    let red = new_color(&RGB, array![[1.0, 0.0, 0.0]], None).unwrap();
    for ty in MODEL_TYPES {
        let model = ty.model.expect("a model's own type names its model");
        let into = ty.to_model.expect("a colour converts into every model");
        let out = into(ty, &red).unwrap();
        assert!(std::ptr::eq(out.payload_type(), ty));
        assert_eq!(out.tags().model.as_deref(), Some(model));
    }
    assert!(COLOR.model.is_none() && COLOR.to_model.is_none());
}
