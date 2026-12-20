//! HSL and HSV, to and from sRGB. Port of `convert/hsl.py`, one pixel at a time.

use crate::np::{self, Real};

/// One channel of HSL to sRGB: `t` is the hue shifted by a third of a turn for red and blue.
#[inline]
fn hue_to_rgb<F: Real>(p: F, q: F, t: F) -> F {
    let t = np::rem(t, F::one());
    if t < F::c(1.0 / 6.0) {
        p + (q - p) * F::c(6.0) * t
    } else if t < F::c(1.0 / 2.0) {
        q
    } else if t < F::c(2.0 / 3.0) {
        p + (q - p) * (F::c(2.0 / 3.0) - t) * F::c(6.0)
    } else {
        p
    }
}

/// HSL (hue 0..1, wrapped; S and L 0..1) to sRGB in float64, unclipped.
pub(crate) fn hsl_to_srgb<F: Real>(hsl: [F; 3]) -> [f64; 3] {
    let [h, s, l] = hsl;
    let q = if l < F::c(0.5) {
        l * (F::one() + s)
    } else {
        l + s - l * s
    };
    let p = F::c(2.0) * l - q;
    if s > F::zero() {
        [
            hue_to_rgb(p, q, h + F::c(1.0 / 3.0)).wide(),
            hue_to_rgb(p, q, h).wide(),
            hue_to_rgb(p, q, h - F::c(1.0 / 3.0)).wide(),
        ]
    } else {
        [l.wide(); 3]
    }
}

/// sRGB in 0..1 to HSL in float64, hue in 0..1. Gray gets hue 0, saturation 0.
pub(crate) fn srgb_to_hsl<F: Real>(rgb: [F; 3]) -> [f64; 3] {
    let [r, g, b] = rgb;
    let maxc = np::max3(rgb);
    let minc = np::min3(rgb);
    let l = (minc + maxc) / F::c(2.0);
    let (mut h, mut s) = (0.0_f64, 0.0_f64);
    if maxc != minc {
        let d = maxc - minc;
        s = if l > F::c(0.5) {
            d / (F::c(2.0) - maxc - minc)
        } else {
            d / (maxc + minc)
        }
        .wide();
        let hm = if maxc == r {
            (g - b) / d
        } else if maxc == g {
            (b - r) / d + F::c(2.0)
        } else {
            (r - g) / d + F::c(4.0)
        };
        h = np::rem(hm.wide() / 6.0, 1.0);
    }
    [h, s, l.wide()]
}

/// sRGB, clipped to 0..1, to HSV in float32, hue in 0..1. Gray gets hue 0.
pub(crate) fn srgb_to_hsv<F: Real>(rgb: [F; 3]) -> [f32; 3] {
    let rgb = rgb.map(|v| np::clip(v, F::zero(), F::one()).wide());
    let [r, g, b] = rgb;
    let maxc = np::max3(rgb);
    let minc = np::min3(rgb);
    let delta = maxc - minc;
    let v = maxc;
    let s = if maxc <= 1e-10 {
        0.0
    } else {
        delta / np::maximum(maxc, 1e-10)
    };
    let mut h = 0.0_f64;
    if delta > 1e-6 {
        let span = np::maximum(delta, 1e-10);
        let rc = (maxc - r) / span;
        let gc = (maxc - g) / span;
        let bc = (maxc - b) / span;
        // numpy assigns red, then green, then blue: the last that holds wins
        if maxc == b {
            h = 4.0 + gc - rc;
        } else if maxc == g {
            h = 2.0 + rc - bc;
        } else if maxc == r {
            h = bc - gc;
        }
    }
    h = np::rem(h / 6.0, 1.0);
    [h as f32, s as f32, v as f32]
}

/// HSV, every component clipped to 0..1, to sRGB in 0..1 as float32.
pub(crate) fn hsv_to_srgb<F: Real>(hsv: [F; 3]) -> [f32; 3] {
    let [h, s, v] = hsv.map(|x| np::clip(x, F::zero(), F::one()).wide());
    // numpy's astype(int32) of NaN is int32's least value on x86 (Rust's `as` would give 0)
    let scaled = (h * 6.0).floor();
    let i = if scaled.is_nan() {
        i32::MIN
    } else {
        scaled as i32
    };
    let f = h * 6.0 - f64::from(i);
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    let rgb = if s <= 1e-6 {
        [v, v, v]
    } else {
        match i.rem_euclid(6) {
            0 => [v, t, p],
            1 => [q, v, p],
            2 => [p, v, t],
            3 => [p, q, v],
            4 => [t, p, v],
            _ => [v, p, q],
        }
    };
    rgb.map(|x| np::clip(x, 0.0, 1.0) as f32)
}
