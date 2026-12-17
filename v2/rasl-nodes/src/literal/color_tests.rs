//! The color cases of Python's `test_literal_node.py` (`TestBuildPayload`).

use super::*;

#[test]
fn test_build_payload_shapes_color() {
    let cases = [
        (Some("rgbw"), "[[1, 0, 0, 0.5]]", (1, 4)),
        (Some("hsbk"), "[[0.1, 1, 1, 0.5], [0.2, 1, 1, 0.5]]", (2, 4)),
    ];
    for (subtype, value, shape) in cases {
        let payload = build_payload("color", subtype, &parse_literal(value).unwrap()).unwrap();
        assert_eq!(payload.as_matrix().unwrap().data().dim(), shape, "{value}");
    }
}

/// The color payload's type and shape.
fn built(
    subtype: Option<&str>,
    value: &str,
) -> (&'static rasl_signal::PayloadType, (usize, usize)) {
    let payload = build_payload("color", subtype, &parse_literal(value).unwrap()).unwrap();
    let matrix = payload.as_matrix().unwrap();
    assert!(crate::color::api::is_color(matrix.payload_type()));
    (matrix.payload_type(), matrix.data().dim())
}

#[test]
fn test_build_color_payload_2d() {
    let (ty, shape) = built(Some("hsl"), "[[1, 0, 0], [0.5, 0, 0], [0.3, 0, 0]]");
    assert!(std::ptr::eq(
        ty,
        crate::color::api::model_type("hsl").unwrap()
    ));
    assert_eq!(shape, (3, 3));
}

#[test]
fn test_build_color_payload_1d() {
    let (ty, shape) = built(Some("okhsl"), "[0.1, 0.8, 0.65]");
    assert!(std::ptr::eq(
        ty,
        crate::color::api::model_type("okhsl").unwrap()
    ));
    assert_eq!(shape, (1, 3));
}

#[test]
fn test_build_color_payload_default_model() {
    let (ty, _) = built(None, "[[1, 0, 0]]");
    assert!(std::ptr::eq(
        ty,
        crate::color::api::model_type("srgb").unwrap()
    ));
}
