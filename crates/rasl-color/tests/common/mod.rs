//! Shared helpers for rasl-color's tests: the Python fixtures and the float comparison.

#![allow(dead_code)]

use std::sync::OnceLock;

use ndarray::Array2;
use serde_json::Value;

/// The fixtures recorded from the retired Python runtime (frozen).
pub fn fixtures() -> &'static Value {
    static DATA: OnceLock<Value> = OnceLock::new();
    DATA.get_or_init(|| {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/color.json");
        let text = std::fs::read_to_string(path)
            .expect("fixtures/color.json (recorded from Python, frozen)");
        serde_json::from_str(&text).expect("fixtures/color.json is JSON")
    })
}

fn b64_decode(text: &str) -> Vec<u8> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut table = [255u8; 256];
    for (i, &c) in ALPHABET.iter().enumerate() {
        table[c as usize] = i as u8;
    }
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &c in text.as_bytes() {
        if c == b'=' {
            break;
        }
        acc = (acc << 6) | u32::from(table[c as usize]);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// Base64 of little-endian float32 values.
pub fn f32s(value: &Value) -> Vec<f32> {
    b64_decode(value.as_str().expect("a base64 string"))
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect()
}

/// Base64 of little-endian float64 values.
pub fn f64s(value: &Value) -> Vec<f64> {
    b64_decode(value.as_str().expect("a base64 string"))
        .chunks_exact(8)
        .map(|b| f64::from_le_bytes(b.try_into().expect("8 bytes")))
        .collect()
}

/// Float32 values as a k x `width` array.
pub fn rows(value: &Value, width: usize) -> Array2<f32> {
    let flat = f32s(value);
    let k = flat.len() / width;
    Array2::from_shape_vec((k, width), flat).expect("whole rows")
}

/// Float32 ULPs between two values (0 for two NaNs; u64::MAX for NaN against a number).
pub fn ulps32(a: f32, b: f32) -> u64 {
    if a.is_nan() || b.is_nan() {
        return if a.is_nan() && b.is_nan() {
            0
        } else {
            u64::MAX
        };
    }
    let key = |x: f32| {
        let bits = x.to_bits() as i32;
        i64::from(if bits < 0 { i32::MIN - bits } else { bits })
    };
    (key(a) - key(b)).unsigned_abs()
}

/// Contract 3's float32 rule: within 4 ULP or 1e-6 absolute, whichever is looser; NaN matches NaN.
pub fn close32(a: f32, b: f32) -> bool {
    ulps32(a, b) <= 4 || (a - b).abs() <= 1e-6
}

/// Contract 3's float64 rule: within 1e-12 absolute or relative; NaN matches NaN.
pub fn close64(a: f64, b: f64) -> bool {
    (a.is_nan() && b.is_nan()) || a == b || (a - b).abs() <= 1e-12 * a.abs().max(b.abs()).max(1.0)
}

/// numpy's `assert_allclose(actual, desired, atol=atol)`: `|a - d| <= atol + 1e-7 * |d|`, NaN equal.
pub fn assert_allclose(actual: &[f32], desired: &[f64], atol: f64) {
    assert_eq!(
        actual.len(),
        desired.len(),
        "lengths differ: {actual:?} vs {desired:?}"
    );
    for (i, (&a, &d)) in actual.iter().zip(desired).enumerate() {
        let ok = (a.is_nan() && d.is_nan()) || (f64::from(a) - d).abs() <= atol + 1e-7 * d.abs();
        assert!(ok, "index {i}: {a} vs {d} (atol {atol}); actual {actual:?}");
    }
}
