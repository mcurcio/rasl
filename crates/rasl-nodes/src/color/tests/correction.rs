//! `tests/nodes/test_correction_node.py`, the pull tests. The graph tests (k x 3 device
//! levels declared, a one-column source refused, levels refused by color readers) build a
//! config and belong with S4/S8.

use rasl_graph::testing::TestIo;
use serde_json::json;

use super::*;
use crate::color::correction::{ColorCorrectionConfig, ColorCorrectionNode};

fn correct(payload: MatrixPayload, settings: serde_json::Value) -> MatrixPayload {
    let mut config = json!({"id": "c"});
    config
        .as_object_mut()
        .unwrap()
        .extend(settings.as_object().unwrap().clone());
    let mut node = ColorCorrectionNode::new(&ColorCorrectionConfig::parse(&config).unwrap());
    let mut io = TestIo::for_node(&node);
    io.set("input", frame(0.0, payload));
    rasl_graph::testing::pull(&mut node, &tick_at(0, 0.0), &mut io).unwrap();
    let out = io
        .last("out")
        .unwrap()
        .payload()
        .as_matrix()
        .unwrap()
        .clone();
    assert!(std::ptr::eq(out.payload_type(), &rasl_signal::LEVELS));
    out
}

fn linear_of(payload: &MatrixPayload) -> Array2<f32> {
    api::as_model(&Payload::Matrix(payload.clone()), &api::LINEAR)
        .unwrap()
        .data()
        .clone()
}

#[test]
fn test_any_number_of_pixels() {
    for pixels in [1, 2, 3, 7] {
        let out = correct(
            color("linear", Array2::from_elem((pixels, 3), 0.5)),
            json!({"gamma": 2.0}),
        );
        assert!(close(
            out.view(),
            Array2::from_elem((pixels, 3), 0.5f32.sqrt()).view(),
            1e-5
        ));
    }
}

#[test]
fn test_channel_scale_and_brightness_apply_in_linear_light() {
    let data = rows(&[[0.8, 0.8, 0.8], [0.2, 0.4, 0.6]]);
    let out = correct(
        color("linear", data.clone()),
        json!({"gamma": 1.0, "r_scale": 0.5, "g_scale": 1.0, "b_scale": 0.25, "brightness": 0.5}),
    );
    let want = Array2::from_shape_fn((2, 3), |(r, c)| data[[r, c]] * [0.5, 1.0, 0.25][c] * 0.5);
    assert!(close(out.view(), want.view(), 1e-6));
}

#[test]
fn test_saturation_zero_gives_grey_at_the_pixel_luminance() {
    let out = correct(
        color("linear", rows(&[[1.0, 0.0, 0.0]])),
        json!({"gamma": 1.0, "saturation": 0.0}),
    );
    assert!(close(
        out.view(),
        rows(&[[0.2126, 0.2126, 0.2126]]).view(),
        1e-6
    ));
}

#[test]
fn test_srgb_input_is_linearised_first() {
    let srgb = color("srgb", rows(&[[0.5, 0.5, 0.5]]));
    let linear = linear_of(&srgb);
    let out = correct(srgb, json!({"gamma": 1.0}));
    assert!(close(out.view(), linear.view(), 1e-6));
}

#[test]
fn test_a_plain_matrix_of_triplets_is_read_as_srgb() {
    let data = rows(&[[0.5, 0.5, 0.5], [1.0, 0.0, 0.0]]);
    let from_matrix = correct(MatrixPayload::new(data.clone()), json!({"gamma": 2.2}));
    let from_srgb = correct(color("srgb", data), json!({"gamma": 2.2}));
    assert!(close(from_matrix.view(), from_srgb.view(), 1e-6));
}

#[test]
fn test_a_four_component_model_is_converted() {
    let hsbk = color(
        "hsbk",
        Array2::from_shape_vec((1, 4), vec![0.0, 1.0, 1.0, 0.5]).unwrap(),
    );
    let out = correct(hsbk, json!({"gamma": 1.0}));
    assert_eq!(out.data().dim(), (1, 3));
    assert!((out.data()[[0, 0]] - 1.0).abs() <= 1e-3);
}

#[test]
fn test_the_output_is_plain_device_levels_at_every_gamma() {
    for gamma in [1.0f32, 1.2, 2.2] {
        let srgb = color("srgb", rows(&[[0.5, 0.25, 1.0], [0.1, 0.9, 0.0]]));
        let want = linear_of(&srgb).mapv(|v| v.clamp(0.0, 1.0).powf(1.0 / gamma));
        let out = correct(srgb, json!({"gamma": gamma}));
        assert!(close(out.view(), want.view(), 1e-6), "gamma {gamma}");
    }
}

#[test]
fn test_other_models_are_converted_to_linear_light_on_input() {
    for payload in [
        color(
            "hsbk",
            Array2::from_shape_vec((1, 4), vec![0.3, 0.7, 0.8, 0.5]).unwrap(),
        ),
        color("oklab", rows(&[[0.6, 0.05, -0.08]])),
    ] {
        let want = linear_of(&payload).mapv(|v| v.clamp(0.0, 1.0));
        let out = correct(payload, json!({"gamma": 1.0}));
        assert!(close(out.view(), want.view(), 1e-5));
    }
}

#[test]
fn test_settings_out_of_range_are_refused() {
    let error = ColorCorrectionConfig::parse(&json!({"id": "c", "gamma": 0.5})).unwrap_err();
    assert_eq!(error.field.as_deref(), Some("gamma"));
}
