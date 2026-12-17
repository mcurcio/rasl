//! The colour conversions the device nodes need, over rasl-color.
//!
//! Govee sends rgb and LIFX hsbk, whatever model arrives; DDP and sACN name rgb as their
//! input's `device_model`, which the graph converts to on input. A plain matrix is read as
//! sRGB (Python's `ColorPayload._from_data`), then converted with `ColorPayload.to_model`.

use rasl_signal::{MatrixPayload, Payload, PayloadType};

/// The model name of sRGB colours (Python's `RgbColorPayload.model_name`).
pub const SRGB: &str = "srgb";
/// The model name of LIFX colours (Python's `HsbkColorPayload.model_name`).
pub const HSBK: &str = "hsbk";

/// The registered payload type of a colour model (`rgb` is sRGB), `None` for an unknown name.
pub fn model_type(model: &str) -> Option<&'static PayloadType> {
    rasl_color::model_type(model).ok()
}

/// The colour model of a payload, or `None` for a plain matrix.
pub fn model_of(payload: &MatrixPayload) -> Option<String> {
    rasl_color::payloads::model_of(payload).map(|m| m.to_string())
}

/// A conversion that could not be made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ConvertError(pub String);

/// `payload` in colour model `target`: a colour converted (itself when already `target`), a
/// plain k x 3 matrix read as sRGB first.
///
/// # Errors
/// [`ConvertError`] with rasl-color's message when `target` is not a model, the payload is a
/// plain matrix not 3 wide, or the conversion fails.
pub fn to_model(payload: &MatrixPayload, target: &str) -> Result<MatrixPayload, ConvertError> {
    let err = |e: rasl_color::ColorError| ConvertError(e.to_string());
    let target = rasl_color::model_type(target).map_err(err)?;
    let color = rasl_color::coerce_color(&Payload::Matrix(payload.clone())).map_err(err)?;
    rasl_color::to_model(&color, target).map_err(err)
}
