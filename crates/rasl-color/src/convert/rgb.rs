//! RGB encodings: sRGB and linear light, Rec. 709 video levels, RGBW. Port of `convert/rgb.py`.
//!
//! Each function works on one value and runs in the precision numpy would use for its input.

use crate::np::{self, Real};

/// Decode one gamma-encoded sRGB value to linear light, unclipped: negatives stay on the linear
/// segment, values above 1 follow the curve.
#[inline]
pub(crate) fn srgb_to_linear<F: Real>(v: F) -> F {
    if v <= F::c(0.04045) {
        v / F::c(12.92)
    } else {
        np::maximum((v + F::c(0.055)) / F::c(1.055), F::zero()).c_pow(F::c(2.4))
    }
}

/// Encode one linear-light value as gamma-encoded sRGB, unclipped; negatives stay linear.
#[inline]
pub(crate) fn linear_to_srgb<F: Real>(v: F) -> F {
    if v <= F::c(0.0031308) {
        F::c(12.92) * v
    } else {
        F::c(1.055) * np::maximum(v, F::zero()).c_pow(F::c(1.0 / 2.4)) - F::c(0.055)
    }
}

const REC709_LEVEL_MIN: f64 = 16.0 / 255.0;
const REC709_LEVEL_MAX: f64 = 235.0 / 255.0;
const REC709_LEVEL_RANGE: f64 = REC709_LEVEL_MAX - REC709_LEVEL_MIN;

/// Normalized video level (0..1 is code 0..255) to encoded Rec. 709 R′ in 0..1.
#[inline]
fn video_to_encoded<F: Real>(v: F) -> F {
    np::clip(
        (v - F::c(REC709_LEVEL_MIN)) / F::c(REC709_LEVEL_RANGE),
        F::zero(),
        F::one(),
    )
}

/// Encoded Rec. 709 R′ back to a normalized video level, clipped to 0..1.
#[inline]
fn encoded_to_video(v: f32) -> f32 {
    np::clip(
        v * REC709_LEVEL_RANGE as f32 + REC709_LEVEL_MIN as f32,
        0.0,
        1.0,
    )
}

/// Full-range Rec. 709 R′ in 0..1 to linear light, as float32.
#[inline]
fn rec709_gamma_to_linear<F: Real>(v: F) -> f32 {
    let out = if v <= F::c(0.081) {
        v / F::c(4.5)
    } else {
        ((v + F::c(0.099)) / F::c(1.099)).c_pow(F::c(1.0 / 0.45))
    };
    out.narrow()
}

/// Linear light, clipped to 0..1, as full-range Rec. 709 R′, as float32.
#[inline]
fn linear_to_rec709_gamma<F: Real>(v: F) -> f32 {
    let v = np::clip(v, F::zero(), F::one());
    let out = if v <= F::c(0.018) {
        F::c(4.5) * v
    } else {
        F::c(1.099) * np::maximum(v, F::zero()).c_pow(F::c(0.45)) - F::c(0.099)
    };
    out.narrow()
}

/// One Rec. 709 video level (0..1 is code 0..255, active range 16..235) to linear light, as float32.
#[inline]
pub(crate) fn rec709_rgb_prime_to_linear<F: Real>(v: F) -> f32 {
    rec709_gamma_to_linear(video_to_encoded(v))
}

/// One linear-light value, clipped to 0..1, to a Rec. 709 video level, as float32.
#[inline]
pub(crate) fn linear_to_rec709_rgb_prime<F: Real>(v: F) -> f32 {
    encoded_to_video(linear_to_rec709_gamma(v))
}
