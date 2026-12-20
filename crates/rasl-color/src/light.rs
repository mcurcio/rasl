//! How much light a colour gives: its largest channel in linear light, scaling that light, and the
//! sRGB transfer function. Port of the array rules in `rasl/color/light.py`.
//!
//! "Brightness" in rasl is a colour's largest sRGB channel. [`peak_light`] reads that channel in
//! linear light from any model, unclipped, and [`scale_light_rows`] scales a colour's light in its own
//! model, exactly, for the models in [`LIGHT_MODELS`]. [`light_linear`] and [`light_scaled`] are the
//! one home of how each of those models reads as linear light and scales.

use ndarray::{Array1, Array2, ArrayView2, ArrayViewMut2};

use crate::convert::{oklab, rgb};
use crate::error::{shape_repr, ColorError};
use crate::models::Model;
use crate::np;
use crate::np::Real;
use crate::payloads;
use rasl_signal::{Payload, PayloadType};

/// sRGB values (gamma-encoded) as linear light, unclipped: `v / 12.92` up to 0.04045 (negatives
/// included), else `((v + 0.055) / 1.055) ** 2.4` (above 1 included). NaN stays NaN.
pub fn srgb_decode(encoded: f64) -> f64 {
    rgb::srgb_to_linear(encoded)
}

/// Linear-light values as sRGB (gamma-encoded), unclipped: `12.92 * v` up to 0.0031308 (negatives
/// included), else `1.055 * v ** (1 / 2.4) - 0.055`. The inverse of [`srgb_decode`]. NaN stays NaN.
pub fn srgb_encode(linear: f64) -> f64 {
    rgb::linear_to_srgb(linear)
}

/// The models [`scale_light_rows`] scales in their own space, sorted by name: linear, OKLab, OKLCH,
/// Rec. 709 and sRGB.
///
/// Scaling linear light keeps a colour's chromaticity, so in OKLCH the hue and the ratio of chroma
/// to lightness are unchanged. The others (HSL, Okhsl, Okhsv, HSBK, RGBW) have no exact scaling of
/// light in their own space.
pub const LIGHT_MODELS: [Model; 5] = [
    Model::Linear,
    Model::Oklab,
    Model::Oklch,
    Model::Rec709RgbPrime,
    Model::Srgb,
];

/// One row (float64) of a model in [`LIGHT_MODELS`] as linear-light sRGB, unclipped; `None` for
/// any other model. Rec. 709 values below code 16 or above 235 read as black or white, as the model
/// defines.
pub fn light_linear(model: Model, row: [f64; 3]) -> Option<[f64; 3]> {
    Some(match model {
        Model::Srgb => row.map(srgb_decode),
        Model::Linear => row,
        Model::Rec709RgbPrime => row.map(|v| f64::from(rgb::rec709_rgb_prime_to_linear(v))),
        Model::Oklab => oklab::oklab_to_linear_rgb(row),
        Model::Oklch => oklab::oklab_to_linear_rgb(oklab::oklch_to_oklab(row)),
        _ => return None,
    })
}

/// One row (float64) of a model in [`LIGHT_MODELS`] with its linear light times `factor` (0 or more),
/// in the same model; `None` for any other model.
///
/// OKLab is the cube root of linear light (then linear maps), so light times f is OKLab times
/// cbrt(f); OKLCH scales its lightness and chroma by the same.
pub fn light_scaled(model: Model, row: [f64; 3], factor: f64) -> Option<[f64; 3]> {
    Some(match model {
        Model::Srgb => row.map(|v| srgb_encode(srgb_decode(v) * factor)),
        Model::Linear => row.map(|v| v * factor),
        Model::Rec709RgbPrime => row.map(|v| {
            let linear = f64::from(rgb::rec709_rgb_prime_to_linear(v));
            f64::from(rgb::linear_to_rec709_rgb_prime(linear * factor))
        }),
        Model::Oklab => row.map(|v| v * factor.c_cbrt()),
        Model::Oklch => [row[0] * factor.c_cbrt(), row[1] * factor.c_cbrt(), row[2]],
        _ => return None,
    })
}

fn row3(rows: &ArrayView2<'_, f32>, i: usize) -> [f64; 3] {
    [rows[[i, 0]], rows[[i, 1]], rows[[i, 2]]].map(f64::from)
}

/// Each colour's largest channel in linear-light sRGB, unclipped. `rows` are k colours of `model`.
///
/// A colour brighter than the sRGB gamut gives more than 1; an out-of-gamut one keeps its negative
/// channels, and the largest is taken as it is. The models in [`LIGHT_MODELS`] are read exactly;
/// every other model is converted to linear (a row holding NaN or inf giving NaN). A row holding NaN
/// gives NaN.
///
/// # Errors
/// [`ColorError::Value`] if `rows` does not have the model's number of columns.
pub fn peak_light_rows(model: Model, rows: ArrayView2<'_, f32>) -> Result<Array1<f64>, ColorError> {
    if rows.ncols() != model.components() {
        return Err(ColorError::value(format!(
            "{model} values are k x {}, got shape {}",
            model.components(),
            shape_repr(rows.shape())
        )));
    }
    let mut out = Array1::zeros(0);
    peak_light_rows_into(model, rows, &mut out, &mut Array2::zeros((0, 3)))?;
    Ok(out)
}

/// [`peak_light_rows`] into `out` (resized to k), a model outside [`LIGHT_MODELS`] converted
/// through `linear` (reused): the same values, allocating nothing once they have grown.
///
/// # Errors
/// As [`peak_light_rows`].
pub fn peak_light_rows_into(
    model: Model,
    rows: ArrayView2<'_, f32>,
    out: &mut Array1<f64>,
    linear: &mut Array2<f32>,
) -> Result<(), ColorError> {
    if rows.ncols() != model.components() {
        return Err(ColorError::value(format!(
            "{model} values are k x {}, got shape {}",
            model.components(),
            shape_repr(rows.shape())
        )));
    }
    np::fit1(out, rows.nrows());
    if light_linear(model, [0.0; 3]).is_some() {
        for (i, v) in out.iter_mut().enumerate() {
            *v = np::max3(light_linear(model, row3(&rows, i)).expect("a light model"));
        }
        return Ok(());
    }
    np::fit2(linear, (rows.nrows(), 3));
    crate::convert_finite_into(rows, model, Model::Linear, linear.view_mut())?;
    let view = linear.view();
    for (i, v) in out.iter_mut().enumerate() {
        *v = np::max3(row3(&view, i));
    }
    Ok(())
}

/// The factor [`scale_light_rows`] scales each row's light by: one number, or one per row.
#[derive(Debug, Clone, Copy)]
pub enum Factor<'a> {
    /// The same factor for every row.
    All(f64),
    /// One factor per row.
    PerRow(&'a [f64]),
}

/// `rows` (k colours of `model`, in that model) with each one's linear light times `factor`.
///
/// `factor` is one number or one per row, each 0 or more: 0 gives the model's black (Rec. 709: code
/// 16). Exact to float rounding, with no clip, for sRGB, linear, OKLab and OKLCH: an out-of-gamut
/// colour keeps its negative linear channels, scaled, and its hue; Rec. 709 is exact within its video
/// range. A NaN value stays NaN.
///
/// # Errors
/// [`ColorError::Type`] if `model` is not in [`LIGHT_MODELS`]; [`ColorError::Value`] if a factor is
/// negative, the factors are not one per row, or `rows` is not k x 3.
pub fn scale_light_rows(
    model: Model,
    rows: ArrayView2<'_, f32>,
    factor: Factor<'_>,
) -> Result<Array2<f32>, ColorError> {
    if light_scaled(model, [0.0; 3], 1.0).is_none() {
        let names: Vec<String> = LIGHT_MODELS.iter().map(|m| format!("'{m}'")).collect();
        return Err(ColorError::type_error(format!(
            "the light of {model} colours cannot be scaled in {model}: convert them to one of [{}]",
            names.join(", ")
        )));
    }
    if rows.ncols() != 3 {
        return Err(ColorError::value(format!(
            "{model} values are k x 3, got shape {}",
            shape_repr(rows.shape())
        )));
    }
    let mut out = rows.to_owned();
    scale_light_in_place(model, out.view_mut(), factor)?;
    Ok(out)
}

/// [`scale_light_rows`] in place: `rows` (k colours of `model`) scaled where they are,
/// allocating nothing; the same values, bit for bit.
///
/// # Errors
/// As [`scale_light_rows`]; on an error `rows` is unchanged.
pub fn scale_light_in_place(
    model: Model,
    mut rows: ArrayViewMut2<'_, f32>,
    factor: Factor<'_>,
) -> Result<(), ColorError> {
    if light_scaled(model, [0.0; 3], 1.0).is_none() {
        let names: Vec<String> = LIGHT_MODELS.iter().map(|m| format!("'{m}'")).collect();
        return Err(ColorError::type_error(format!(
            "the light of {model} colours cannot be scaled in {model}: convert them to one of [{}]",
            names.join(", ")
        )));
    }
    if rows.ncols() != 3 {
        return Err(ColorError::value(format!(
            "{model} values are k x 3, got shape {}",
            shape_repr(rows.shape())
        )));
    }
    let k = rows.nrows();
    let negative = match factor {
        Factor::All(f) => f < 0.0,
        Factor::PerRow(f) if f.len() == k => f.iter().any(|&f| f < 0.0),
        Factor::PerRow(f) => {
            return Err(ColorError::value(format!(
                "factor must be one number or one per row ({k}), got shape {}",
                shape_repr(&[f.len()])
            )))
        }
    };
    if negative {
        return Err(ColorError::value("factor must be 0 or more"));
    }
    for i in 0..k {
        let f = match factor {
            Factor::All(f) => f,
            Factor::PerRow(f) => f[i],
        };
        let row = [rows[[i, 0]], rows[[i, 1]], rows[[i, 2]]].map(f64::from);
        let scaled = light_scaled(model, row, f).expect("a light model");
        for (j, v) in scaled.iter().enumerate() {
            rows[[i, j]] = *v as f32;
        }
    }
    Ok(())
}

/// The registered type of each model in [`LIGHT_MODELS`], sorted by model name (linear, oklab,
/// oklch, rec709_rgb_prime, srgb): the types a node that scales light in a colour's own model
/// takes as they are.
pub static LIGHT_TYPES: [&PayloadType; 5] = [
    &payloads::LINEAR,
    &payloads::OKLAB,
    &payloads::OKLCH,
    &payloads::REC709_RGB_PRIME,
    &payloads::RGB,
];

/// Each colour's largest channel in linear-light sRGB, shape (k,), unclipped: [`peak_light_rows`]
/// of the payload read as a colour by the one coercion rule (a plain k x 3 matrix is sRGB).
///
/// # Errors
/// [`ColorError::Coercion`] if `payload` is not a matrix, or a plain matrix not 3 wide.
pub fn peak_light(payload: &Payload) -> Result<Array1<f64>, ColorError> {
    let (model, color) = payloads::rows_of(payload)?;
    peak_light_rows(model, color.view())
}

/// The colours' rows (k x 3, in their own model) with each one's linear light times `factor`:
/// [`scale_light_rows`] of the payload read as a colour by the one coercion rule.
///
/// # Errors
/// [`ColorError::Coercion`] if `payload` is not a matrix, or a plain matrix not 3 wide; else as
/// [`scale_light_rows`].
pub fn scale_light(payload: &Payload, factor: Factor<'_>) -> Result<Array2<f32>, ColorError> {
    let (model, color) = payloads::rows_of(payload)?;
    scale_light_rows(model, color.view(), factor)
}
