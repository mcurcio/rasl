//! Oklab and Oklch. Port of `convert/oklab.py`, one pixel at a time.

use std::f64::consts::PI;

use crate::np::{self, Real};

/// numpy's `x ** 3` (a call to `pow`, not `x * x * x`).
#[inline]
pub(crate) fn cube<F: Real>(x: F) -> F {
    x.c_pow(F::c(3.0))
}

/// Oklab (L, a, b) to Oklch (L, C, h), hue a 0..1 fraction of a turn.
pub(crate) fn oklab_to_oklch<F: Real>([l, a, b]: [F; 3]) -> [F; 3] {
    let c = (a * a + b * b).sqrt();
    let h = np::rem(b.c_atan2(a) / F::c(2.0 * PI), F::one());
    [l, c, h]
}

/// Oklch (L, C, h), hue a fraction of a turn, to Oklab (L, a, b).
pub(crate) fn oklch_to_oklab<F: Real>([l, c, h]: [F; 3]) -> [F; 3] {
    let h_rad = h * F::c(2.0) * F::c(PI);
    [l, c * h_rad.c_cos(), c * h_rad.c_sin()]
}

/// Gamma-encoded sRGB in 0..1 to Oklab, not going through XYZ.
pub(crate) fn srgb_to_oklab_direct<F: Real>(rgb: [F; 3]) -> [F; 3] {
    let [r, g, b] = rgb.map(|v| {
        if v <= F::c(0.04045) {
            v / F::c(12.92)
        } else {
            ((v + F::c(0.055)) / F::c(1.055)).c_pow(F::c(2.4))
        }
    });
    let l = F::c(0.4122214708) * r + F::c(0.5363325363) * g + F::c(0.0514459929) * b;
    let m = F::c(0.2119034982) * r + F::c(0.6806995451) * g + F::c(0.1073969566) * b;
    let s = F::c(0.0883024619) * r + F::c(0.2817188376) * g + F::c(0.6299787005) * b;
    let (l_, m_, s_) = (l.c_cbrt(), m.c_cbrt(), s.c_cbrt());
    [
        F::c(0.2104542553) * l_ + F::c(0.7936177850) * m_ - F::c(0.0040720468) * s_,
        F::c(1.9779984951) * l_ - F::c(2.4285922050) * m_ + F::c(0.4505937099) * s_,
        F::c(0.0259040371) * l_ + F::c(0.7827717662) * m_ - F::c(0.8086757660) * s_,
    ]
}

/// Oklab to linear-light sRGB, unclipped: out-of-gamut colours leave 0..1.
pub(crate) fn oklab_to_linear_rgb<F: Real>([lightness, a, b]: [F; 3]) -> [F; 3] {
    let l_ = lightness + F::c(0.3963377774) * a + F::c(0.2158037573) * b;
    let m_ = lightness - F::c(0.1055613458) * a - F::c(0.0638541728) * b;
    let s_ = lightness - F::c(0.0894841775) * a - F::c(1.2914855480) * b;
    let (l, m, s) = (cube(l_), cube(m_), cube(s_));
    [
        F::c(4.0767416621) * l - F::c(3.3077115913) * m + F::c(0.2309699292) * s,
        F::c(-1.2684380046) * l + F::c(2.6097574011) * m - F::c(0.3413193965) * s,
        F::c(-0.0041960863) * l - F::c(0.7034186147) * m + F::c(1.7076147010) * s,
    ]
}

/// Oklab to gamma-encoded sRGB clipped to 0..1, not going through XYZ.
pub(crate) fn oklab_to_srgb_direct<F: Real>(lab: [F; 3]) -> [F; 3] {
    oklab_to_linear_rgb(lab).map(|v| {
        let encoded = if v <= F::c(0.0031308) {
            F::c(12.92) * v
        } else {
            F::c(1.055) * np::maximum(v, F::zero()).c_pow(F::c(1.0 / 2.4)) - F::c(0.055)
        };
        np::clip(encoded, F::zero(), F::one())
    })
}
