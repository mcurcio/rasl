//! The colour conversions the device nodes need, behind one seam.
//!
//! Govee sends rgb and LIFX hsbk, whatever model arrives; DDP and sACN name rgb as their
//! input's `device_model`, which the graph converts to on input. The conversions are
//! rasl-color's (stream S3 of the port). Until that crate is in the workspace this module
//! handles what needs no colour math: a colour already in the target model, and a plain
//! matrix, which every device reads as sRGB (Python's `ColorPayload._from_data`). Any
//! other model is an error naming the gap, and the node drops the frame and logs it, as
//! Python does when a conversion fails. Swap the body of [`to_model`] for rasl-color's
//! `to_model` when it lands; callers do not change.

use rasl_signal::{get_payload_type, MatrixPayload, PayloadType};

/// The model name of sRGB colours (Python's `RgbColorPayload.model_name`).
pub const SRGB: &str = "srgb";
/// The model name of LIFX colours (Python's `HsbkColorPayload.model_name`).
pub const HSBK: &str = "hsbk";

/// The registered payload type of a colour model (`color:srgb`), if rasl-color is linked.
pub fn model_type(model: &str) -> Option<&'static PayloadType> {
    get_payload_type(&format!("color:{model}"))
}

/// Whether a payload type is a colour type (`ColorPayload` or a descendant).
pub fn is_color_type(ty: &'static PayloadType) -> bool {
    ty.ancestry().any(|t| t.domain == "color")
}

/// The colour model of a payload, or `None` for a plain matrix.
///
/// The model is the payload's `model` tag; a colour type without the tag is the model its
/// domain names (`color:hsbk` is hsbk).
pub fn model_of(payload: &MatrixPayload) -> Option<String> {
    if !is_color_type(payload.payload_type()) {
        return None;
    }
    if let Some(model) = &payload.tags().model {
        return Some(normalize(model).to_string());
    }
    payload
        .payload_type()
        .domain
        .strip_prefix("color:")
        .map(|m| normalize(m).to_string())
}

/// A colour model name as Python normalises it (`rgb` is `srgb`).
pub fn normalize(model: &str) -> &str {
    match model {
        "rgb" => SRGB,
        other => other,
    }
}

/// A conversion that could not be made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ConvertError(pub String);

/// `payload`'s data in colour model `target`, with its width checked: a plain matrix is
/// read as sRGB, as Python's devices read it.
///
/// # Errors
/// [`ConvertError`] when the payload is a colour of another model (the conversion is
/// rasl-color's, not yet in the workspace), or a plain matrix is converted to a model
/// other than sRGB, or the width is not the model's.
pub fn to_model(payload: &MatrixPayload, target: &str) -> Result<MatrixPayload, ConvertError> {
    let target = normalize(target);
    let source = model_of(payload).unwrap_or_else(|| SRGB.to_string());
    if source != target {
        return Err(ConvertError(format!(
            "converting {source} to {target} needs rasl-color, which this build does not link yet"
        )));
    }
    let width = match target {
        HSBK | "rgbw" => 4,
        _ => 3,
    };
    if payload.channels() != width {
        return Err(ConvertError(format!(
            "a {target} colour has {width} components, got {}",
            payload.channels()
        )));
    }
    Ok(payload.clone())
}
