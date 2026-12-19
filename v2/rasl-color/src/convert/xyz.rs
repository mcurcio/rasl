//! The CIE XYZ hub: what colour-science 0.4.7 computes for `sRGB_to_XYZ`, `XYZ_to_sRGB`,
//! `RGB_to_XYZ(.., "sRGB")`, `XYZ_to_RGB(.., "sRGB")`, `Oklab_to_XYZ` and `XYZ_to_Oklab`, in float64.
//!
//! The matrices are colour-science's own values (read from it with `fixtures/gen.py --matrices`). Its
//! RGB conversions apply a CAT02 chromatic adaptation from D65 to D65, which is the identity up to
//! about 3e-17; it is kept, as a second product, so the arithmetic is the same.

use crate::np::Real;

type Matrix = [[f64; 3]; 3];

const SRGB_TO_XYZ: Matrix = [
    [0.4124, 0.3576, 0.1805],
    [0.2126, 0.7152, 0.0722],
    [0.0193, 0.1192, 0.9505],
];

const XYZ_TO_SRGB: Matrix = [
    [3.2406, -1.5372, -0.4986],
    [-0.9689, 1.8758, 0.0415],
    [0.0557, -0.204, 1.057],
];

/// CAT02 from D65 to D65 as colour-science computes it.
const CAT_D65: Matrix = [
    [1.0, -2.925337592710602e-17, -2.0424934209769367e-17],
    [1.865516512262643e-17, 1.0, -6.012863655103287e-19],
    [-1.1925326645651568e-18, -6.805220268068795e-19, 1.0],
];

const XYZ_TO_LMS: Matrix = [
    [0.8189330101, 0.3618667424, -0.1288597137],
    [0.0329845436, 0.9293118715, 0.0361456387],
    [0.0482003018, 0.2643662691, 0.633851707],
];

const LMS_TO_XYZ: Matrix = [
    [1.2270138511035211, -0.5577999806518222, 0.2812561489664678],
    [-0.0405801784232806, 1.11225686961683, -0.07167667866560119],
    [-0.0763812845057069, -0.4214819784180127, 1.5861632204407947],
];

const LMS_TO_LAB: Matrix = [
    [0.2104542553, 0.793617785, -0.0040720468],
    [1.9779984951, -2.428592205, 0.4505937099],
    [0.0259040371, 0.7827717662, -0.808675766],
];

const LAB_TO_LMS: Matrix = [
    [0.9999999984505197, 0.3963377921737678, 0.21580375806075877],
    [
        1.0000000088817607,
        -0.10556134232365633,
        -0.0638541747717059,
    ],
    [
        1.0000000546724108,
        -0.08948418209496574,
        -1.2914855378640917,
    ],
];

#[inline]
fn vecmul(m: &Matrix, v: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

/// colour-science's `spow`: `sign(a) * |a| ** p`.
#[inline]
fn spow(a: f64, p: f64) -> f64 {
    let sign = if a > 0.0 {
        1.0
    } else if a < 0.0 {
        -1.0
    } else if a.is_nan() {
        f64::NAN
    } else {
        0.0
    };
    sign * a.abs().c_pow(p)
}

/// colour-science's `eotf_sRGB`: sRGB to linear light.
#[inline]
fn eotf_srgb(v: f64) -> f64 {
    if 0.0031308 * 12.92 >= v {
        v / 12.92
    } else {
        spow((v + 0.055) / 1.055, 2.4)
    }
}

/// colour-science's `eotf_inverse_sRGB`: linear light to sRGB.
#[inline]
fn eotf_inverse_srgb(l: f64) -> f64 {
    if l <= 0.0031308 {
        l * 12.92
    } else {
        1.055 * spow(l, 1.0 / 2.4) - 0.055
    }
}

/// Linear-light sRGB to XYZ (`RGB_to_XYZ(rgb, "sRGB")`).
pub(crate) fn linear_to_xyz(rgb: [f64; 3]) -> [f64; 3] {
    vecmul(&CAT_D65, vecmul(&SRGB_TO_XYZ, rgb))
}

/// XYZ to linear-light sRGB (`XYZ_to_RGB(xyz, "sRGB")`).
pub(crate) fn xyz_to_linear(xyz: [f64; 3]) -> [f64; 3] {
    vecmul(&XYZ_TO_SRGB, vecmul(&CAT_D65, xyz))
}

/// Gamma-encoded sRGB to XYZ (`sRGB_to_XYZ`).
pub(crate) fn srgb_to_xyz(rgb: [f64; 3]) -> [f64; 3] {
    linear_to_xyz(rgb.map(eotf_srgb))
}

/// XYZ to gamma-encoded sRGB (`XYZ_to_sRGB`), unclipped.
pub(crate) fn xyz_to_srgb(xyz: [f64; 3]) -> [f64; 3] {
    xyz_to_linear(xyz).map(eotf_inverse_srgb)
}

/// Oklab to XYZ (`Oklab_to_XYZ`).
pub(crate) fn oklab_to_xyz(lab: [f64; 3]) -> [f64; 3] {
    vecmul(&LMS_TO_XYZ, vecmul(&LAB_TO_LMS, lab).map(|v| spow(v, 3.0)))
}

/// XYZ to Oklab (`XYZ_to_Oklab`).
pub(crate) fn xyz_to_oklab(xyz: [f64; 3]) -> [f64; 3] {
    vecmul(
        &LMS_TO_LAB,
        vecmul(&XYZ_TO_LMS, xyz).map(|v| spow(v, 1.0 / 3.0)),
    )
}

/// D65's chromaticity (x, y): sRGB's white, and what colour-science's `XYZ_to_xyY` gives for
/// black.
pub const D65_XY: [f64; 2] = [0.3127, 0.3290];

/// CIE xyY to XYZ (`xyY_to_XYZ`): X = xY/y, Z = (1 - x - y)Y/y; a y of 0 is black.
pub(crate) fn xyy_to_xyz(xyy: [f64; 3]) -> [f64; 3] {
    let [x, y, big_y] = xyy;
    if y == 0.0 {
        return [0.0; 3];
    }
    [x * big_y / y, big_y, (1.0 - x - y) * big_y / y]
}

/// XYZ to CIE xyY (`XYZ_to_xyY`): x = X/(X+Y+Z), y = Y/(X+Y+Z); black (a sum of 0) takes
/// D65's chromaticity, so it reads as a neutral.
pub(crate) fn xyz_to_xyy(xyz: [f64; 3]) -> [f64; 3] {
    let [big_x, big_y, big_z] = xyz;
    let sum = big_x + big_y + big_z;
    if sum == 0.0 {
        return [D65_XY[0], D65_XY[1], big_y];
    }
    [big_x / sum, big_y / sum, big_y]
}

/// The largest relative luminance Y at which chromaticity `(x, y)` stays inside the sRGB
/// gamut: the Y that puts the brightest linear-light sRGB channel at exactly 1 (Home
/// Assistant's `color_xy_to_RGB` scales the same way, so its brightest channel is full). An
/// xyY colour at that Y converts to sRGB with its hue and saturation kept, where a fixed Y of
/// 1 would clip each channel on its own and shift them.
///
/// A chromaticity outside the gamut (one linear channel negative at every Y) gets the same
/// rule, so its brightest channel is full; converting it clips the negative channel to 0, as
/// Home Assistant does. A `y` of 0, or a chromaticity with no positive channel, gives 1.
pub fn peak_luminance(x: f64, y: f64) -> f64 {
    if y <= 0.0 {
        return 1.0;
    }
    let peak = xyz_to_linear(xyy_to_xyz([x, y, 1.0]))
        .into_iter()
        .fold(f64::NEG_INFINITY, f64::max);
    if peak > 0.0 && peak.is_finite() {
        1.0 / peak
    } else {
        1.0
    }
}
