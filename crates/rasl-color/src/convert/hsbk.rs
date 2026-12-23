//! HSBK (hue, saturation, brightness, kelvin), to and from sRGB. Port of
//! `convert/hsbk.py`, but for the split from sRGB (`srgb_to_hsbk`).

use super::hsl::{hsv_to_srgb, srgb_to_hsv};
use crate::np::{self, Real};

/// The warmest white HSBK's kelvin column holds (its 0).
pub const MIN_KELVIN: f64 = 1500.0;
/// The coolest white HSBK's kelvin column holds (its 1).
pub const MAX_KELVIN: f64 = 9000.0;
const KELVIN_RANGE: f64 = MAX_KELVIN - MIN_KELVIN;

/// The temperature whose white is (1, 1, 1): at it, HSBK is plain HSV.
const NEUTRAL_KELVIN: f64 = 6600.0;

/// A colour temperature in kelvin as HSBK's kelvin column: 0 at [`MIN_KELVIN`], 1 at
/// [`MAX_KELVIN`], clipped to that range (float32, as the column holds it).
pub fn kelvin_to_hsbk(kelvin: f64) -> f32 {
    np::clip((kelvin - MIN_KELVIN) / KELVIN_RANGE, 0.0, 1.0) as f32
}

/// The approximate sRGB colour, 0..1, of white at a temperature in kelvin (clipped to 1500..9000 K).
pub(crate) fn kelvin_to_srgb_white<F: Real>(kelvin: F) -> [f32; 3] {
    let k = np::clip(kelvin, F::c(MIN_KELVIN), F::c(MAX_KELVIN)).wide() / 100.0;
    let clamp = |v: f64| np::clip(v, 0.0, 255.0);
    let red = if k <= 66.0 {
        255.0
    } else {
        clamp(329.698727446 * np::maximum(k - 60.0, 1e-3).c_pow(-0.1332047592))
    };
    let green = if k <= 66.0 {
        clamp(99.4708025861 * np::maximum(k, 1e-3).c_ln() - 161.1195681661)
    } else {
        clamp(288.1221695283 * np::maximum(k - 60.0, 1e-3).c_pow(-0.0755148492))
    };
    let blue = if k >= 66.0 {
        255.0
    } else if k <= 19.0 {
        0.0
    } else {
        clamp(138.5177312231 * np::maximum(k - 10.0, 1e-3).c_ln() - 305.0447927307)
    };
    [red, green, blue].map(|c| np::clip(c / 255.0, 0.0, 1.0) as f32)
}

/// sRGB, clipped to 0..1, to HSBK: the colour's own HSV hue, saturation and brightness, at the
/// neutral 6600 K.
///
/// Many HSBK values name one colour: any white it holds can be given another temperature, with the
/// hue making up the rest. This is the one whose hue and saturation are the colour's, because a
/// device mixes white and hue in its own way: a split that leans on a tinted white (an orange as
/// 1500 K white and a little violet) shows as white on a bulb. A white's temperature is not read
/// back from sRGB; give a device HSBK to choose it. [`hsbk_to_srgb`] gives the colour back.
pub(crate) fn srgb_to_hsbk(srgb: [f32; 3]) -> [f32; 4] {
    let [h, s, v] = srgb_to_hsv(srgb);
    [h, s, v, kelvin_to_hsbk(NEUTRAL_KELVIN)]
}

/// HSBK, components clipped to 0..1, to sRGB in 0..1.
///
/// The HSV colour is shifted toward the kelvin white in proportion to 1 - S, so K has full effect on
/// white and none on a fully saturated colour.
pub(crate) fn hsbk_to_srgb(hsbk: [f32; 4]) -> [f32; 3] {
    let h = np::clip(hsbk[0], 0.0, 1.0);
    let s = np::clip(hsbk[1], 0.0, 1.0);
    let v = np::clip(hsbk[2], 0.0, 1.0);
    let kelvin = np::clip(hsbk[3], 0.0, 1.0) * KELVIN_RANGE as f32 + MIN_KELVIN as f32;
    let rgb = hsv_to_srgb([h, s, v]);
    let white = kelvin_to_srgb_white(kelvin);
    let blend = 1.0 - s;
    std::array::from_fn(|c| {
        let tint = (white[c] * v - v) * blend;
        np::clip(f64::from(rgb[c]) + f64::from(tint), 0.0, 1.0) as f32
    })
}
