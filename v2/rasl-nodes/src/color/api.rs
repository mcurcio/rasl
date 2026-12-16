//! The one place this crate calls into `rasl-color`: color types, conversion, light and the
//! hue table, under the names the nodes use. Each is Python's function of the same name.

use ndarray::{Array1, Array2, ArrayView2};
use rasl_signal::bins::SlotKind;
use rasl_signal::{MatrixPayload, Payload, PayloadType};

pub use rasl_color::hue_table::{
    Cells, COLUMNS, DARK_PEAK, HUE_ROWS, HUE_TABLE, MIN_SATURATION, MIN_SATURATION_CEILING,
    MIN_SATURATION_FLOOR, ROWS, TABLE_LAYOUT,
};
pub use rasl_color::{COLOR, LIGHT_TYPES, LINEAR, OKLAB};

/// A hue table payload over `data`, checked.
///
/// # Errors
/// Python's message for data that is no valid table.
pub fn new_hue_table(data: Array2<f32>) -> Result<MatrixPayload, String> {
    rasl_color::hue_table::new_hue_table(data).map_err(|e| e.to_string())
}

/// The registered color type of a model name, aliases taken (`rgb` is sRGB).
///
/// # Errors
/// Python's message for an unknown model.
pub fn model_type(model: &str) -> Result<&'static PayloadType, String> {
    rasl_color::model_type(model).map_err(|e| e.to_string())
}

/// A payload of color type `ty` over `data`, a single column regrouped into the model's
/// elements, labelled with `encoding` (the type's own when `None`).
///
/// # Errors
/// The type's refusal of the data's shape.
pub fn new_color(
    ty: &'static PayloadType,
    data: Array2<f32>,
    encoding: Option<&str>,
) -> Result<MatrixPayload, String> {
    rasl_color::new_color(ty, data, encoding).map_err(|e| e.to_string())
}

/// Whether a payload type is a color.
pub fn is_color(ty: &'static PayloadType) -> bool {
    ty.is_a(&COLOR)
}

/// A color payload converted to `target`'s model (`ColorPayload.to_model`).
///
/// # Errors
/// If the payload is not a color or `target` names no model.
pub fn to_model(
    color: &MatrixPayload,
    target: &'static PayloadType,
) -> Result<MatrixPayload, String> {
    rasl_color::to_model(color, target).map_err(|e| e.to_string())
}

/// A payload's colours as `target` (`as_model`): a plain k x 3 matrix is sRGB, NaN rows stay NaN.
///
/// # Errors
/// Python's message for a payload that is no color by the coercion rule.
pub fn as_model(payload: &Payload, target: &'static PayloadType) -> Result<MatrixPayload, String> {
    rasl_color::as_model(payload, target).map_err(|e| e.to_string())
}

/// A payload read as a color by the one coercion rule (`ColorPayload.coerce`).
///
/// # Errors
/// Python's message when it cannot be.
pub fn coerce_color(payload: &Payload) -> Result<MatrixPayload, String> {
    rasl_color::coerce_color(payload).map_err(|e| e.to_string())
}

/// Each colour's largest linear-light sRGB channel (`peak_light`).
///
/// # Errors
/// Python's message for a payload that is no color.
pub fn peak_light(color: &MatrixPayload) -> Result<Array1<f64>, String> {
    rasl_color::light::peak_light(&Payload::Matrix(color.clone())).map_err(|e| e.to_string())
}

/// The colours' rows with each one's linear light times `factor` (`scale_light`).
///
/// # Errors
/// A model whose light does not scale in its own space, or a bad factor.
pub fn scale_light(color: &MatrixPayload, factor: &Array1<f64>) -> Result<Array2<f32>, String> {
    let factor = factor.as_slice().expect("a factor array is contiguous");
    rasl_color::light::scale_light(
        &Payload::Matrix(color.clone()),
        rasl_color::light::Factor::PerRow(factor),
    )
    .map_err(|e| e.to_string())
}

/// The sRGB transfer function's inverse for one value (`srgb_decode`).
pub fn srgb_decode(encoded: f64) -> f64 {
    rasl_color::light::srgb_decode(encoded)
}

/// A picture's cells as the hue table reads them (`read_cells`).
///
/// # Errors
/// Python's message for a payload that is no picture of colours.
pub fn read_cells(payload: &Payload) -> Result<Cells, String> {
    rasl_color::hue_table::read_cells(payload).map_err(|e| e.to_string())
}

/// Which cells are coloured (`is_coloured`).
pub fn is_coloured(cells: &Cells, min_saturation: f64) -> Vec<bool> {
    rasl_color::hue_table::is_coloured(cells, min_saturation)
        .into_iter()
        .collect()
}

/// One picture's hue table (`measure`).
///
/// # Errors
/// A picture of no cells.
pub fn measure(cells: &Cells, min_saturation: f64) -> Result<MatrixPayload, String> {
    rasl_color::hue_table::measure(cells, min_saturation).map_err(|e| e.to_string())
}

/// How far apart two hue tables are (`distance`).
pub fn distance(x: &MatrixPayload, y: &MatrixPayload) -> f64 {
    rasl_color::hue_table::distance(x, y)
}

/// A hue table's 1 x 1 readings, in HueStats' output order, each with the top of its range.
pub fn readings(table: &MatrixPayload) -> [(&'static str, f64, Option<f64>); 6] {
    use rasl_color::hue_table as h;
    [
        ("brightness", h::brightness(table), Some(1.0)),
        ("dark", h::dark(table), Some(1.0)),
        ("neutral", h::neutral(table), Some(1.0)),
        ("coloured", h::coloured(table), Some(1.0)),
        ("dark_depth", h::dark_depth(table), Some(DARK_PEAK)),
        ("saturation", h::saturation(table), None),
    ]
}

/// The coloured cells' chroma share per hue row (`hues`).
pub fn hues(table: &MatrixPayload) -> Array1<f64> {
    rasl_color::hue_table::hues(table)
}

/// Each slot's colour from its summed hue-table rows (`slot_colors`).
///
/// # Errors
/// Python's message for sums of the wrong shape or a kind count that differs.
pub fn slot_colors(sums: ArrayView2<'_, f64>, kinds: &[SlotKind]) -> Result<Array2<f64>, String> {
    rasl_color::hue_table::slot_colors(sums, kinds).map_err(|e| e.to_string())
}
