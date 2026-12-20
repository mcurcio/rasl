//! `TestPayloadDecorator` and `TestBuiltinPayloads` of `tests/graph/test_registry.py`: the
//! payload registry (rasl-signal's) as the graph reads it. The colour names are this test's
//! own colour types (`common`), registered as rasl-color registers the real ones.

mod common;

use rasl_signal::{
    get_payload_type, list_payload_types, register_payload_type, PayloadKind, PayloadType, MATRIX,
};

static TEST_PAYLOAD: PayloadType = PayloadType::plain(
    "TestPayload",
    "test",
    Some(&MATRIX),
    None,
    PayloadKind::Matrix,
);
static PAYLOAD_A: PayloadType =
    PayloadType::plain("PayloadA", "test", Some(&MATRIX), None, PayloadKind::Matrix);
static PAYLOAD_B: PayloadType =
    PayloadType::plain("PayloadB", "test", Some(&MATRIX), None, PayloadKind::Matrix);

register_payload_type!(TEST_PAYLOAD, "test_payload");
register_payload_type!(PAYLOAD_A, "payload_a");
register_payload_type!(PAYLOAD_B, "payload_b");

#[test]
fn test_payload_registers_class() {
    assert!(std::ptr::eq(
        get_payload_type("test_payload").unwrap(),
        &TEST_PAYLOAD
    ));
}

#[test]
fn test_get_payload_type_returns_none_for_unknown() {
    assert!(get_payload_type("unknown_payload").is_none());
}

#[test]
fn test_list_payload_types() {
    let types = list_payload_types();
    assert!(types.contains(&"payload_a") && types.contains(&"payload_b"));
}

#[test]
fn test_array_payload_registered() {
    assert!(std::ptr::eq(get_payload_type("array").unwrap(), &MATRIX));
}

#[test]
fn test_color_payloads_registered() {
    assert!(get_payload_type("color").is_some());
    assert!(get_payload_type("rgb").is_none());
    assert!(get_payload_type("hsl").is_none());
    assert!(std::ptr::eq(
        get_payload_type("color:rgb").unwrap(),
        &common::RGB
    ));
    assert!(std::ptr::eq(
        get_payload_type("color:hsl").unwrap(),
        &common::HSL
    ));
}
