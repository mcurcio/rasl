//! The color cases of Python's `test_literal_node.py`; compiled once rasl-color registers
//! the color payload types.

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
