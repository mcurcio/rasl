//! rasl-color: the colour models rasl knows, converting between them, light, and the hue table.
//!
//! A port of the Python package `rasl.color`:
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
//! fixtures written by `fixtures/gen.py`).

#![warn(missing_docs)]

pub mod convert;
mod error;
pub mod hue_table;
pub mod light;
pub mod models;
mod np;
pub mod payloads;

use ndarray::{Array2, ArrayView2};

pub use convert::convert;
pub use error::ColorError;
pub use light::LIGHT_TYPES;
pub use models::{
    clamp_to_model, difference, hue_columns, normalize_model, wrap_hues, Component, Model,
};
pub use np::{libc_version, maths_drift, system_maths, REFERENCE_LIBC};
pub use payloads::{
    as_model, coerce_color, color_rows, model_type, new_color, new_generic_color, to_model, COLOR,
    HSBK, HSL, LINEAR, OKHSL, OKHSV, OKLAB, OKLCH, REC709_RGB_PRIME, RGB, RGBW,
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
