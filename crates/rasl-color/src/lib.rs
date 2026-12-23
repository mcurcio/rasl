//! rasl-color: the colour models rasl knows, converting between them, light, and the hue table.
//!
//! Its modules:
//!
//! - [`models`]: model names, each model's components, their ranges and which are hue angles
//!   ([`Model`], [`clamp_to_model`]), and the short way round the hue wheel ([`difference`],
//!   [`wrap_hues`])
//! - [`convert()`]: pixels from one model to another
//! - [`light`]: a colour's largest channel in linear light ([`light::peak_light`]), scaling a
//!   colour's light in its own model ([`light::scale_light`]) and the sRGB transfer function
//! - [`payloads`]: the colour payload types ([`COLOR`], one per model such as [`OKLAB`]), building
//!   them ([`new_color`]), converting them ([`to_model`], [`as_model`])
//! - [`hue_table`]: a picture summed by hue ([`hue_table::HUE_TABLE`]), and every rule about it
//!   ([`hue_table::measure`], [`hue_table::distance`], the readings)
//!
//! Each conversion runs in the precision numpy uses for it in Python (most of it float32), so a
//! result matches Python's within a few float32 ULP (`tests/parity.rs` measures it against
//! fixtures recorded from Python, frozen). A conversion to HSBK is the exception: it names the same
//! colour as Python's, with another hue, saturation, brightness and kelvin.

#![warn(missing_docs)]

pub mod convert;
mod error;
pub mod hue_table;
pub mod light;
pub mod models;
mod np;
pub mod payloads;

use ndarray::{Array2, ArrayView2, ArrayViewMut2};

pub use convert::hsbk::{
    kelvin_to_hsbk, MAX_KELVIN as HSBK_MAX_KELVIN, MIN_KELVIN as HSBK_MIN_KELVIN,
};
pub use convert::xyz::{peak_luminance, D65_XY};
pub use convert::{convert, convert_into};
pub use error::ColorError;
pub use light::LIGHT_TYPES;
pub use models::{
    clamp_to_model, clamp_to_model_in_place, difference, difference_at, hue_columns, mix_into,
    normalize_model, wrap_hue, wrap_hues, wrap_hues_in_place, Component, Model, MAX_COMPONENTS,
};
pub use np::{libc_version, maths_drift, system_maths, REFERENCE_LIBC};
pub use payloads::{
    as_model, coerce_color, color_rows, model_type, new_color, new_generic_color, to_model, COLOR,
    HSBK, HSL, HSV, LINEAR, OKHSL, OKHSV, OKLAB, OKLCH, REC709_RGB_PRIME, RGB, RGBW, RGBWW, XYY,
};

/// `rows` of `from` converted to `to`, a row holding NaN or inf converted as 0 and given back as NaN,
/// so no conversion sees a non-finite value: what `as_model` does when it converts.
///
/// # Errors
/// [`ColorError::Value`] if `rows` does not have `from`'s number of columns.
pub fn convert_finite(
    rows: ArrayView2<'_, f32>,
    from: Model,
    to: Model,
) -> Result<Array2<f32>, ColorError> {
    let bad: Vec<bool> = rows
        .rows()
        .into_iter()
        .map(|r| !r.iter().all(|v| v.is_finite()))
        .collect();
    if !bad.iter().any(|&b| b) {
        return convert(rows, from, to);
    }
    let mut clean = rows.to_owned();
    for (mut row, &b) in clean.rows_mut().into_iter().zip(&bad) {
        if b {
            row.fill(0.0);
        }
    }
    let mut out = convert(clean.view(), from, to)?;
    for (mut row, &b) in out.rows_mut().into_iter().zip(&bad) {
        if b {
            row.fill(f32::NAN);
        }
    }
    Ok(out)
}

/// [`convert_finite`] into `out` (one row per row of `rows`, `to`'s components), allocating
/// nothing: the same values, bit for bit. A row holding NaN or inf gives a row of NaN; when
/// the two models are the same, every other row is copied.
///
/// # Errors
/// [`ColorError::Value`] if `rows` does not have `from`'s number of columns, or `out` is not
/// `rows`' rows by `to`'s components.
pub fn convert_finite_into(
    rows: ArrayView2<'_, f32>,
    from: Model,
    to: Model,
    mut out: ArrayViewMut2<'_, f32>,
) -> Result<(), ColorError> {
    convert::convert_rows_into(rows, from, to, out.view_mut(), true)
}
