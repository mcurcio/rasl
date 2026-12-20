//! HSBK (hue, saturation, brightness, kelvin), to and from sRGB. Port of `convert/hsbk.py`.

use std::sync::OnceLock;

use super::hsl::{hsv_to_srgb, srgb_to_hsv};
use crate::np::{self, Real};

/// The warmest white HSBK's kelvin column holds (its 0).
pub const MIN_KELVIN: f64 = 1500.0;
/// The coolest white HSBK's kelvin column holds (its 1).
pub const MAX_KELVIN: f64 = 9000.0;
const KELVIN_RANGE: f64 = MAX_KELVIN - MIN_KELVIN;

/// The temperature whose white is (1, 1, 1): at it, HSBK is plain HSV.
const NEUTRAL_KELVIN: f64 = 6600.0;

/// Temperatures [`srgb_to_hsbk`] chooses from: 1500 K to 9000 K, 50 K apart (6600 K is one of them).
const KELVIN_STEPS: usize = 151;

/// A colour temperature in kelvin as HSBK's kelvin column: 0 at [`MIN_KELVIN`], 1 at
/// [`MAX_KELVIN`], clipped to that range (float32, as the column holds it).
pub fn kelvin_to_hsbk(kelvin: f64) -> f32 {
    np::clip((kelvin - MIN_KELVIN) / KELVIN_RANGE, 0.0, 1.0) as f32
}

#[inline]
fn kelvin_at(step: usize) -> f64 {
    // numpy's linspace(1500, 9000, 151): step * 50.0 + 1500.0, all exact
    step as f64 * 50.0 + MIN_KELVIN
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

fn grid_whites() -> &'static [[f64; 3]; KELVIN_STEPS] {
    static WHITES: OnceLock<[[f64; 3]; KELVIN_STEPS]> = OnceLock::new();
    WHITES.get_or_init(|| {
        let mut whites = [[0.0; 3]; KELVIN_STEPS];
        for (step, white) in whites.iter_mut().enumerate() {
            *white = kelvin_to_srgb_white(kelvin_at(step)).map(f64::from);
        }
        whites
    })
}

/// sRGB to HSBK such that [`hsbk_to_srgb`] gives the colour back.
///
/// HSBK describes a colour as white light of temperature K plus a fully saturated hue:
/// `rgb = B * (1 - S) * white(K) + B * S * hue(H)`. Of the descriptions of a colour this picks the one
/// with as much white as possible, at whatever temperature allows the most (on a tie, the one nearest
/// the neutral 6600 K), and the hue for the rest.
pub(crate) fn srgb_to_hsbk(srgb: [f32; 3]) -> [f32; 4] {
    let rgb = srgb.map(|v| np::clip(f64::from(v), 0.0, 1.0));
    let whites = grid_whites();

    let mut white_share = [0.0_f64; KELVIN_STEPS];
    let mut rest = [[0.0_f64; 3]; KELVIN_STEPS];
    let mut hue_share = [0.0_f64; KELVIN_STEPS];
    let mut score = [0.0_f64; KELVIN_STEPS];
    for (step, white) in whites.iter().enumerate() {
        let ratio: [f64; 3] = std::array::from_fn(|c| {
            if white[c] > 1e-6 {
                rgb[c] / white[c]
            } else {
                f64::INFINITY
            }
        });
        let share = np::min3(ratio);
        let left: [f64; 3] = std::array::from_fn(|c| np::maximum(rgb[c] - share * white[c], 0.0));
        let hue = np::max3(left);
        white_share[step] = share;
        rest[step] = left;
        hue_share[step] = hue;
        score[step] = if share + hue <= 1.0 + 1e-6 {
            share
        } else {
            -1.0
        };
    }
    let best = score.iter().copied().fold(f64::NEG_INFINITY, np::maximum);
    let mut chosen = 0;
    let mut nearest = f64::INFINITY;
    for (step, &s) in score.iter().enumerate() {
        let distance = if s >= best - 1e-6 {
            (kelvin_at(step) - NEUTRAL_KELVIN).abs()
        } else {
            f64::INFINITY
        };
        if distance < nearest {
            nearest = distance;
            chosen = step;
        }
    }
    let (share, left, hue) = (white_share[chosen], rest[chosen], hue_share[chosen]);
    let brightness = share + hue;
    let saturation = if brightness > 1e-9 {
        hue / np::maximum(brightness, 1e-9)
    } else {
        0.0
    };
    let pure = left.map(|c| {
        if hue > 1e-9 {
            c / np::maximum(hue, 1e-9)
        } else {
            0.0
        }
    });
    let h = srgb_to_hsv(pure)[0];
    let kelvin = np::clip((kelvin_at(chosen) - MIN_KELVIN) / KELVIN_RANGE, 0.0, 1.0);
    [
        f64::from(h),
        saturation,
        np::clip(brightness, 0.0, 1.0),
        kelvin,
    ]
    .map(|v| v as f32)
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
