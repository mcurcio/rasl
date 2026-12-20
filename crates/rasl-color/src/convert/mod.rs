//! Converting pixels from one color model to another. Port of `rasl/color/convert/`.
//!
//! [`convert`] is the one entry point. It picks a direct conversion where there is one, goes
//! through sRGB for HSBK, and through CIE XYZ otherwise; the modules beside it hold the
//! conversions, one per family of models. Each step runs in the precision numpy uses for it in the
//! Python runtime (float32 or float64), so results match Python's to a few float32 ULP.

pub(crate) mod hsbk;
pub(crate) mod hsl;
pub(crate) mod okhsx;
pub(crate) mod oklab;
pub(crate) mod rgb;
pub(crate) mod xyz;

use ndarray::{Array2, ArrayView2, ArrayViewMut2};

use crate::error::ColorError;
use crate::models::{clamp_row, Model, MAX_COMPONENTS};

/// Up to [`MAX_COMPONENTS`] components of one pixel.
type Pixel = ([f64; MAX_COMPONENTS], usize);

fn px3<T: Copy + Into<f64>>(v: [T; 3]) -> Pixel {
    ([v[0].into(), v[1].into(), v[2].into(), 0.0, 0.0], 3)
}

/// sRGB with `whites` white channels, each 0: RGBW (1) and RGBWW (2) from a colour with no
/// white of its own.
fn px_white<T: Copy + Into<f64>>(v: [T; 3], whites: usize) -> Pixel {
    (
        [v[0].into(), v[1].into(), v[2].into(), 0.0, 0.0],
        3 + whites,
    )
}

fn rgb3(p: &[f32]) -> [f32; 3] {
    [p[0], p[1], p[2]]
}

fn wide3(p: [f32; 3]) -> [f64; 3] {
    p.map(f64::from)
}

/// Convert color data from one model to another.
///
/// `data` has one row per element and one column per component of `from`. A pair with a direct
/// conversion uses it; HSBK goes through sRGB; any other pair goes through CIE XYZ. Results are kept
/// inside the target model's range ([`crate::clamp_to_model`]: clipped to 0..1, OKLab's a and b and
/// OKLCH's chroma above 0 unlimited, hue angles wrapped into 0..1), except on the HSBK paths, whose
/// conversions clip for themselves. When the two models are the same, a copy of `data`, unchecked.
///
/// # Errors
/// [`ColorError::Value`] if `data` does not have `from`'s number of columns.
pub fn convert(
    data: ArrayView2<'_, f32>,
    from: Model,
    to: Model,
) -> Result<Array2<f32>, ColorError> {
    if from == to {
        return Ok(data.to_owned());
    }
    let mut out = Array2::<f32>::zeros((data.nrows(), to.components()));
    convert_into(data, from, to, out.view_mut())?;
    Ok(out)
}

/// [`convert`] into `out` (one row per row of `data`, `to`'s components), allocating nothing:
/// the same values, bit for bit. When the two models are the same, `data` copied.
///
/// # Errors
/// [`ColorError::Value`] if `data` does not have `from`'s number of columns, or `out` is not
/// `data`'s rows by `to`'s components.
pub fn convert_into(
    data: ArrayView2<'_, f32>,
    from: Model,
    to: Model,
    out: ArrayViewMut2<'_, f32>,
) -> Result<(), ColorError> {
    convert_rows_into(data, from, to, out, false)
}

/// [`convert_into`]; with `finite`, a row holding NaN or inf is not converted but given back
/// as NaN ([`crate::convert_finite`]'s rule).
pub(crate) fn convert_rows_into(
    data: ArrayView2<'_, f32>,
    from: Model,
    to: Model,
    mut out: ArrayViewMut2<'_, f32>,
    finite: bool,
) -> Result<(), ColorError> {
    if out.dim() != (data.nrows(), to.components()) {
        return Err(ColorError::value(format!(
            "Expected an output of {} x {}, got {} x {}",
            data.nrows(),
            to.components(),
            out.nrows(),
            out.ncols()
        )));
    }
    let bad = |row: &ndarray::ArrayView1<'_, f32>| finite && !row.iter().all(|v| v.is_finite());
    if from == to {
        for (row, mut target) in data.rows().into_iter().zip(out.rows_mut()) {
            if bad(&row) {
                target.fill(f32::NAN);
            } else {
                target.assign(&row);
            }
        }
        return Ok(());
    }
    let channels = data.ncols();
    if channels != from.components() {
        return Err(ColorError::value(format!(
            "Expected data with {} components per element, got {channels}",
            from.components()
        )));
    }
    let mut src = [0.0_f32; MAX_COMPONENTS];
    for (row, mut target) in data.rows().into_iter().zip(out.rows_mut()) {
        if bad(&row) {
            target.fill(f32::NAN);
            continue;
        }
        for (s, v) in src.iter_mut().zip(row.iter()) {
            *s = *v;
        }
        let (converted, n) = convert_row(&src[..channels], from, to);
        for (t, v) in target.iter_mut().zip(converted[..n].iter()) {
            *t = *v;
        }
    }
    Ok(())
}

/// One converted pixel: up to [`MAX_COMPONENTS`] components, and how many there are.
pub(crate) type Row = ([f32; MAX_COMPONENTS], usize);

fn row3(v: [f32; 3]) -> Row {
    ([v[0], v[1], v[2], 0.0, 0.0], 3)
}

/// One pixel (`from`'s components, `from != to`) in `to`'s components.
pub(crate) fn convert_row(p: &[f32], from: Model, to: Model) -> Row {
    if from == Model::Hsbk {
        let srgb = hsbk::hsbk_to_srgb([p[0], p[1], p[2], p[3]]);
        return match to {
            Model::Srgb => row3(srgb),
            Model::Rgbw => ([srgb[0], srgb[1], srgb[2], 0.0, 0.0], 4),
            Model::Rgbww => ([srgb[0], srgb[1], srgb[2], 0.0, 0.0], 5),
            _ => convert_row(&srgb, Model::Srgb, to),
        };
    }
    if to == Model::Hsbk {
        let srgb = match from {
            Model::Srgb | Model::Rgbw | Model::Rgbww => rgb3(p),
            _ => {
                let (v, _) = convert_row(p, from, Model::Srgb);
                [v[0], v[1], v[2]]
            }
        };
        let [h, s, b, k] = hsbk::srgb_to_hsbk(srgb);
        return ([h, s, b, k, 0.0], 4);
    }
    let (values, n) = direct(p, from, to).unwrap_or_else(|| from_xyz(to_xyz(p, from), to));
    let mut row = [0.0_f32; MAX_COMPONENTS];
    for (r, v) in row.iter_mut().zip(&values[..n]) {
        *r = *v as f32;
    }
    clamp_row(&mut row[..n], to);
    (row, n)
}

/// The hand-written conversion for this pair of models, in float32 input; `None` if there is none.
fn direct(p: &[f32], from: Model, to: Model) -> Option<Pixel> {
    use Model::*;
    let v = || rgb3(p);
    Some(match (from, to) {
        (Okhsl, Srgb) => px3(okhsx::okhsl_to_srgb(v())),
        (Srgb, Okhsl) => px3(okhsx::srgb_to_okhsl(v())),
        (Okhsv, Srgb) => px3(okhsx::okhsv_to_srgb(v())),
        (Srgb, Okhsv) => px3(okhsx::srgb_to_okhsv(v())),
        (Oklab, Srgb) => px3(oklab::oklab_to_srgb_direct(v())),
        (Srgb, Oklab) => px3(oklab::srgb_to_oklab_direct(v())),
        (Hsl, Srgb) => px3(hsl::hsl_to_srgb(v())),
        (Hsv, Srgb) => px3(hsl::hsv_to_srgb(v())),
        (Srgb, Hsv) => px3(hsl::srgb_to_hsv(v())),
        (Srgb, Hsl) => px3(hsl::srgb_to_hsl(v())),
        (Oklch, Oklab) => px3(oklab::oklch_to_oklab(v())),
        (Oklab, Oklch) => px3(oklab::oklab_to_oklch(v())),
        (Oklch, Srgb) => px3(oklab::oklab_to_srgb_direct(oklab::oklch_to_oklab(v()))),
        (Srgb, Oklch) => px3(oklab::oklab_to_oklch(oklab::srgb_to_oklab_direct(v()))),
        (Linear, Srgb) => px3(v().map(rgb::linear_to_srgb)),
        (Srgb, Linear) => px3(v().map(rgb::srgb_to_linear)),
        (Linear, Rec709RgbPrime) => px3(v().map(rgb::linear_to_rec709_rgb_prime)),
        (Rec709RgbPrime, Linear) => px3(v().map(rgb::rec709_rgb_prime_to_linear)),
        _ => return None,
    })
}

/// A pixel of any model but HSBK (float32) in CIE XYZ (float64).
fn to_xyz(p: &[f32], model: Model) -> [f64; 3] {
    let v = rgb3(p);
    match model {
        // The white channels have no defined colour: dropped, as Python's RGBW does
        Model::Srgb | Model::Rgbw | Model::Rgbww => xyz::srgb_to_xyz(wide3(v)),
        Model::Linear => xyz::linear_to_xyz(wide3(v)),
        Model::Rec709RgbPrime => xyz::linear_to_xyz(wide3(v.map(rgb::rec709_rgb_prime_to_linear))),
        Model::Oklab => xyz::oklab_to_xyz(wide3(v)),
        Model::Oklch => xyz::oklab_to_xyz(wide3(oklab::oklch_to_oklab(v))),
        Model::Hsl => xyz::srgb_to_xyz(hsl::hsl_to_srgb(v)),
        Model::Hsv => xyz::srgb_to_xyz(wide3(hsl::hsv_to_srgb(v))),
        Model::Xyy => xyz::xyy_to_xyz(wide3(v)),
        Model::Okhsl => xyz::srgb_to_xyz(wide3(okhsx::okhsl_to_srgb(v))),
        Model::Okhsv => xyz::srgb_to_xyz(wide3(okhsx::okhsv_to_srgb(v))),
        Model::Hsbk => unreachable!("HSBK converts through sRGB"),
    }
}

/// A CIE XYZ pixel (float64) in any model but HSBK.
fn from_xyz(xyz: [f64; 3], model: Model) -> Pixel {
    match model {
        Model::Srgb => px3(xyz::xyz_to_srgb(xyz)),
        // A colour with no white of its own: every white channel 0
        Model::Rgbw => px_white(xyz::xyz_to_srgb(xyz), 1),
        Model::Rgbww => px_white(xyz::xyz_to_srgb(xyz), 2),
        Model::Linear => px3(xyz::xyz_to_linear(xyz)),
        Model::Rec709RgbPrime => px3(xyz::xyz_to_linear(xyz).map(rgb::linear_to_rec709_rgb_prime)),
        Model::Oklab => px3(xyz::xyz_to_oklab(xyz)),
        Model::Oklch => px3(oklab::oklab_to_oklch(xyz::xyz_to_oklab(xyz))),
        Model::Hsl => px3(hsl::srgb_to_hsl(xyz::xyz_to_srgb(xyz))),
        Model::Hsv => px3(hsl::srgb_to_hsv(xyz::xyz_to_srgb(xyz))),
        Model::Xyy => px3(xyz::xyz_to_xyy(xyz)),
        Model::Okhsl => px3(okhsx::srgb_to_okhsl(xyz::xyz_to_srgb(xyz))),
        Model::Okhsv => px3(okhsx::srgb_to_okhsv(xyz::xyz_to_srgb(xyz))),
        Model::Hsbk => unreachable!("HSBK converts through sRGB"),
    }
}
