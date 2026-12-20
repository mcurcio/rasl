//! `tests/nodes/test_color_node.py`. `test_color_node_does_not_pass_on_its_inputs_array` does
//! not apply: frames share data copy-on-write, so a passed-on array cannot change under a reader.

use rasl_graph::testing::TestIo;
use serde_json::json;

use super::*;
use crate::color::color_node::{ColorConfig, ColorNode};

fn pull(model: &str, payload: MatrixPayload) -> MatrixPayload {
    let mut node =
        ColorNode::new(&ColorConfig::parse(&json!({"id": "color", "model": model})).unwrap())
            .unwrap();
    let mut io = TestIo::for_node(&node);
    io.set("color", frame(0.0, payload));
    rasl_graph::testing::pull(&mut node, &tick_at(0, 0.0), &mut io).unwrap();
    io.last("color")
        .unwrap()
        .payload()
        .as_matrix()
        .unwrap()
        .clone()
}

#[test]
fn test_color_node_respects_configured_model() {
    let out = pull("oklch", color("srgb", rows(&[[0.2, 0.4, 0.6]])));
    assert!(std::ptr::eq(
        out.payload_type(),
        api::model_type("oklch").unwrap()
    ));
}

#[test]
fn test_color_node_converts_to_config_when_input_is_color() {
    let out = pull("okhsl", color("oklch", rows(&[[0.1, 0.8, 0.3]])));
    assert!(std::ptr::eq(
        out.payload_type(),
        api::model_type("okhsl").unwrap()
    ));
}

#[test]
fn test_color_node_assumes_matrix_is_target_model() {
    let data = rows(&[[0.063, 0.5, 0.9]]);
    let out = pull("srgb", MatrixPayload::new(data.clone()));
    assert!(std::ptr::eq(
        out.payload_type(),
        api::model_type("srgb").unwrap()
    ));
    assert_eq!(out.data(), &data);
}

#[test]
fn test_color_node_rgb_is_srgb() {
    let pixels = rows(&[[1.0, 0.5, 0.25]]);
    let out = pull("rgb", color("srgb", pixels.clone()));
    assert!(std::ptr::eq(
        out.payload_type(),
        api::model_type("srgb").unwrap()
    ));
    assert!(close(out.view(), pixels.view(), 1e-6));
    let out = pull("linear", color("srgb", pixels));
    assert!(std::ptr::eq(out.payload_type(), &api::LINEAR));
    assert!(close(
        out.view(),
        rows(&[[1.0, 0.214, 0.0508]]).view(),
        1e-3
    ));
}

#[test]
fn test_a_single_column_matrix_is_regrouped_into_the_models_elements() {
    let column = Array2::from_shape_vec((6, 1), vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6]).unwrap();
    let out = pull("srgb", MatrixPayload::new(column));
    assert_eq!(out.data().dim(), (2, 3));
}

#[test]
fn test_config_and_positional() {
    let error = ColorConfig::parse(&json!({"id": "c", "model": "cmyk"})).unwrap_err();
    assert_eq!(error.field.as_deref(), Some("model"));
    let words = vec!["oklch".to_string()];
    assert_eq!(
        crate::color::color_node::from_positional(&words, &words).unwrap()["model"],
        "oklch"
    );
    let two = vec!["a".to_string(), "b".to_string()];
    assert!(crate::color::color_node::from_positional(&two, &two)
        .unwrap_err()
        .contains("(got 2)"));
}
