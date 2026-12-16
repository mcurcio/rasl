//! Okhsl and Okhsv (Björn Ottosson's perceptual HSL and HSV), to and from sRGB.
//! Port of `convert/okhsx.py`, one pixel at a time, in the precision numpy uses at each step.

use std::f64::consts::PI;

use super::oklab::{cube, oklab_to_linear_rgb, oklab_to_srgb_direct, srgb_to_oklab_direct};
use crate::np::{self, Real};

const K1: f64 = 0.206;
const K2: f64 = 0.03;
const K3: f64 = (1.0 + K1) / (1.0 + K2);

/// Saturation of the middle of Okhsl's saturation scale.
const MID: f64 = 0.8;

/// Okhsv's saturation at the cusp's own lightness.
const S_0: f64 = 0.5;

/// Map Oklab lightness L to the lightness estimate Lr that Okhsl and Okhsv use.
#[inline]
fn toe(x: f64) -> f64 {
    let y = K3 * x - K1;
    0.5 * (y + (y * y + 4.0 * K2 * K3 * x).sqrt())
}

/// Inverse of [`toe`]: the lightness estimate Lr back to Oklab L.
#[inline]
fn toe_inv(x: f64) -> f64 {
    (x * x + K1 * x) / (K3 * (x + K2))
}

/// The largest saturation C/L inside the sRGB gamut for the hue (a, b), a unit vector in the Oklab
/// a-b plane: a polynomial estimate refined by one Halley step.
fn compute_max_saturation<F: Real>(a: F, b: F) -> f64 {
    let cond_r = F::c(-1.88170328) * a - F::c(0.80936493) * b > F::one();
    let cond_g = F::c(1.81444104) * a - F::c(1.19445276) * b > F::one();
    let (k0, k1, k2, k3, k4, wl, wm, ws) = if cond_r {
        (
            1.19086277,
            1.76576728,
            0.59662641,
            0.75515197,
            0.56771245,
            4.0767416621,
            -3.3077115913,
            0.2309699292,
        )
    } else if cond_g {
        (
            0.73956515,
            -0.45954404,
            0.08285427,
            0.12541070,
            0.14503204,
            -1.2684380046,
            2.6097574011,
            -0.3413193965,
        )
    } else {
        (
            1.35733652,
            -0.00915799,
            -1.15130210,
            -0.50559606,
            0.00692167,
            -0.0041960863,
            -0.7034186147,
            1.7076147010,
        )
    };
    let (aw, bw) = (a.wide(), b.wide());
    let sat = k0 + k1 * aw + k2 * bw + k3 * aw * aw + k4 * aw * bw;

    let k_l = F::c(0.3963377774) * a + F::c(0.2158037573) * b;
    let k_m = F::c(-0.1055613458) * a - F::c(0.0638541728) * b;
    let k_s = F::c(-0.0894841775) * a - F::c(1.2914855480) * b;

    let l_ = 1.0 + sat * k_l.wide();
    let m_ = 1.0 + sat * k_m.wide();
    let s_ = 1.0 + sat * k_s.wide();
    let (l, m, s) = (cube(l_), cube(m_), cube(s_));

    let l_ds = (F::c(3.0) * k_l).wide() * l_ * l_;
    let m_ds = (F::c(3.0) * k_m).wide() * m_ * m_;
    let s_ds = (F::c(3.0) * k_s).wide() * s_ * s_;

    let l_ds2 = (F::c(6.0) * k_l * k_l).wide() * l_;
    let m_ds2 = (F::c(6.0) * k_m * k_m).wide() * m_;
    let s_ds2 = (F::c(6.0) * k_s * k_s).wide() * s_;

    let f = wl * l + wm * m + ws * s;
    let f1 = wl * l_ds + wm * m_ds + ws * s_ds;
    let f2 = wl * l_ds2 + wm * m_ds2 + ws * s_ds2;

    sat - f * f1 / (f1 * f1 - 0.5 * f * f2 + 1e-10)
}

/// (L, C) of the sRGB gamut's cusp, its most chromatic point, for the hue (a, b).
fn get_cusp<F: Real>(a: F, b: F) -> (f64, f64) {
    let s_cusp = compute_max_saturation(a, b);
    let rgb = oklab_to_linear_rgb([1.0, s_cusp * a.wide(), s_cusp * b.wide()]);
    let max_rgb = np::maximum(np::max3(rgb), 1e-10);
    let l_cusp = (1.0 / max_rgb).c_pow(1.0 / 3.0);
    (l_cusp, l_cusp * s_cusp)
}

/// The polynomial fits (S_mid, T_mid) behind Okhsl's mid chroma, for the hue (a, b).
fn st_mid<F: Real>(a: F, b: F) -> (F, F) {
    let c = F::c;
    let s_inner = c(-4.24894561) + c(5.38770819) * b + c(4.69891013) * a;
    let s_inner = c(-2.13704948) - c(10.02301043) * b + a * s_inner;
    let s_inner = c(-2.19557347) + c(1.75198401) * b + a * s_inner;
    let s = c(0.11516993) + c(1.0) / (c(7.44778970) + c(4.15901240) * b + a * s_inner);

    let t_inner = c(0.00299215) - c(0.45399568) * b - c(0.14661872) * a;
    let t_inner = c(-0.27087943) + c(0.61223990) * b + a * t_inner;
    let t_inner = c(0.40370612) + c(0.90148123) * b + a * t_inner;
    let t = c(0.11239642) + c(1.0) / (c(1.61320320) - c(0.68124379) * b + a * t_inner);
    (s, t)
}

/// The chromas (C_0, C_mid, C_max) that Okhsl's saturation is scaled by, at Oklab lightness `l` and
/// the hue (a, b). C_max comes from the cusp alone, and is 0 at L <= 0 and L >= 1.
fn get_cs<F: Real>(l: F, a: F, b: F) -> (F, f64, f64) {
    let (l_cusp, c_cusp) = get_cusp(a, b);
    let s_max = c_cusp / (l_cusp + 1e-10);
    let t_max = c_cusp / (1.0 - l_cusp + 1e-10);

    let denom = np::minimum(l.wide() * s_max, (F::one() - l).wide() * t_max);
    let denom = np::maximum(denom, 1e-10);
    let k = if l > F::zero() && l < F::one() {
        c_cusp / denom
    } else {
        0.0
    };

    let (s_mid, t_mid) = st_mid(a, b);
    let c_a = l * s_mid;
    let c_b = (F::one() - l) * t_mid;
    let c_a4 = c_a.c_pow(F::c(4.0)) + F::c(1e-10);
    let c_b4 = c_b.c_pow(F::c(4.0)) + F::c(1e-10);
    let c_mid = 0.9
        * k
        * (F::one() / (F::one() / c_a4 + F::one() / c_b4))
            .sqrt()
            .sqrt()
            .wide();

    let c_a0 = l * F::c(0.4);
    let c_b0 = (F::one() - l) * F::c(0.8);
    let c_a0_sq = c_a0 * c_a0 + F::c(1e-10);
    let c_b0_sq = c_b0 * c_b0 + F::c(1e-10);
    let c0 = (F::one() / (F::one() / c_a0_sq + F::one() / c_b0_sq)).sqrt();

    (c0, c_mid, k * c_cusp)
}

/// An Oklab colour's chroma, hue unit vector and hue in turns (0 for gray, under 1e-10 chroma).
struct Polar<F> {
    c: F,
    a_: F,
    b_: F,
    h: F,
    gray: bool,
}

fn polar<F: Real>(a: F, b: F) -> Polar<F> {
    let c = (a * a + b * b).sqrt();
    let gray = c < F::c(1e-10);
    let c_safe = if gray { F::one() } else { c };
    let (a_, b_) = (a / c_safe, b / c_safe);
    let h = F::c(0.5) + F::c(0.5) * (-b_).c_atan2(-a_) / F::c(PI);
    let h = np::rem(h, F::one());
    Polar { c, a_, b_, h, gray }
}

/// sRGB in 0..1 to Okhsl: hue 0..1, saturation 0..1, lightness. Gray gets hue 0, saturation 0.
pub(crate) fn srgb_to_okhsl<F: Real>(rgb: [F; 3]) -> [f32; 3] {
    let [lightness, a, b] = srgb_to_oklab_direct(rgb);
    let Polar { c, a_, b_, h, gray } = polar(a, b);
    let (c0, c_mid, c_max) = get_cs(lightness, a_, b_);
    let cw = c.wide();

    let k1_lo = F::c(MID) * c0;
    let k2_lo = 1.0 - k1_lo.wide() / (c_mid + 1e-10);
    let t_lo = cw / (k1_lo.wide() + k2_lo * cw + 1e-10);
    let s_lo = t_lo * MID;

    let k0_hi = c_mid;
    let k1_hi = (1.0 - MID) * c_mid * c_mid / (F::c(MID * MID) * c0 + F::c(1e-10)).wide();
    let k2_hi = 1.0 - k1_hi / (c_max - c_mid + 1e-10);
    let t_hi = (cw - k0_hi) / (k1_hi + k2_hi * (cw - k0_hi) + 1e-10);
    let s_hi = MID + (1.0 - MID) * t_hi;

    let s = np::clip(if cw < c_mid { s_lo } else { s_hi }, 0.0, 1.0);
    let (h, s) = if gray { (0.0, 0.0) } else { (h.wide(), s) };
    [h, s, toe(lightness.wide())].map(|v| v as f32)
}

/// Okhsl (hue 0..1, S and L 0..1) to sRGB clipped to 0..1. Black, white and zero saturation give a
/// gray of the same lightness.
pub(crate) fn okhsl_to_srgb(hsl: [f32; 3]) -> [f32; 3] {
    let [h, s, l] = hsl.map(f64::from);
    let lightness = toe_inv(l);
    let achromatic = lightness <= 0.0 || lightness >= 1.0 || s <= 0.0;
    let angle = 2.0 * PI * h;
    let (a_, b_) = (angle.c_cos(), angle.c_sin());
    let (c0, c_mid, c_max) = get_cs(lightness, a_, b_);

    let t_lo = s / MID;
    let k1_lo = MID * c0;
    let k2_lo = 1.0 - k1_lo / (c_mid + 1e-10);
    let c_lo = 0.0 + t_lo * k1_lo / (1.0 - k2_lo * t_lo + 1e-10);

    let t_hi = (s - MID) / (1.0 - MID + 1e-10);
    let k0_hi = c_mid;
    let k1_hi = (1.0 - MID) * c_mid * c_mid / (MID * MID * c0 + 1e-10);
    let k2_hi = 1.0 - k1_hi / (c_max - c_mid + 1e-10);
    let c_hi = k0_hi + t_hi * k1_hi / (1.0 - k2_hi * t_hi + 1e-10);

    let c = if achromatic {
        0.0
    } else if s < MID {
        c_lo
    } else {
        c_hi
    };
    oklab_to_srgb_direct([lightness, c * a_, c * b_]).map(|v| v as f32)
}

/// The scale that takes the triangle's top at (l_v, c_v) back onto the gamut, for the hue (a_, b_).
fn gamut_scale(l_v: f64, c_v: f64, a_: f64, b_: f64) -> f64 {
    let l_vt = toe_inv(l_v);
    let c_vt = c_v * l_vt / (l_v + 1e-10);
    let rgb = oklab_to_linear_rgb([l_vt, a_ * c_vt, b_ * c_vt]);
    (1.0 / np::maximum(np::max3(rgb), 1e-10)).c_pow(1.0 / 3.0)
}

/// sRGB in 0..1 to Okhsv: hue 0..1, with S and V clipped to 0..1. Gray gets hue 0, saturation 0.
pub(crate) fn srgb_to_okhsv<F: Real>(rgb: [F; 3]) -> [f32; 3] {
    let [lightness, a, b] = srgb_to_oklab_direct(rgb);
    let Polar { c, a_, b_, h, gray } = polar(a, b);
    let (l_cusp, c_cusp) = get_cusp(a_, b_);
    let s_max = c_cusp / (l_cusp + 1e-10);
    let t_max = c_cusp / (1.0 - l_cusp + 1e-10);
    let k = 1.0 - S_0 / (s_max + 1e-10);
    let (lw, cw) = (lightness.wide(), c.wide());

    let t = t_max / (cw + lw * t_max + 1e-10);
    let l_v = t * lw;
    let c_v = t * cw;
    let scale = gamut_scale(l_v, c_v, a_.wide(), b_.wide());

    let l_scaled = toe(lw / scale);
    let v = l_scaled / (l_v + 1e-10);
    let s = (S_0 + t_max) * c_v / (t_max * S_0 + t_max * k * c_v + 1e-10);

    let (h, s, v) = if gray {
        (0.0, 0.0, toe(lw))
    } else {
        (h.wide(), s, v)
    };
    [h, np::clip(s, 0.0, 1.0), np::clip(v, 0.0, 1.0)].map(|x| x as f32)
}

/// Okhsv (hue 0..1, S and V 0..1) to sRGB clipped to 0..1.
pub(crate) fn okhsv_to_srgb(hsv: [f32; 3]) -> [f32; 3] {
    let [h, s, v] = hsv.map(f64::from);
    let angle = 2.0 * PI * h;
    let (a_, b_) = (angle.c_cos(), angle.c_sin());
    let (l_cusp, c_cusp) = get_cusp(a_, b_);
    let s_max = c_cusp / (l_cusp + 1e-10);
    let t_max = c_cusp / (1.0 - l_cusp + 1e-10);
    let k = 1.0 - S_0 / (s_max + 1e-10);

    let den = S_0 + t_max - t_max * k * s + 1e-10;
    let l_v = 1.0 - s * S_0 / den;
    let c_v = s * t_max * S_0 / den;

    let lightness = v * l_v;
    let c = v * c_v;
    let l_new = toe_inv(lightness);
    let c = c * l_new / (lightness + 1e-10);
    let scale = gamut_scale(l_v, c_v, a_, b_);

    let (lightness, c) = if v <= 0.0 {
        (0.0, 0.0)
    } else {
        (l_new * scale, c * scale)
    };
    oklab_to_srgb_direct([lightness, c * a_, c * b_]).map(|x| x as f32)
}
