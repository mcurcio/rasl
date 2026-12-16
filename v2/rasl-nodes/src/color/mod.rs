//! Color nodes. A port of `nodes/color/`.

pub mod compose;

pub use compose::ComposeNode;

/// The settings of a node type whose `Config` adds nothing to the base.
#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
pub struct PlainConfig {
    /// The settings every node has.
    #[serde(flatten)]
    pub base: rasl_graph::BaseNodeConfig,
}

use ndarray::Array2;
use rasl_signal::{get_payload_type, MatrixPayload, Tags};

/// A payload of `model`'s own color type over `data` (Python's
/// `get_payload_type(f"color:{normalize_model(model)}")(data)`).
///
/// # Errors
/// An unknown model, or data the type refuses.
pub fn model_payload(model: &str, data: Array2<f32>) -> Result<MatrixPayload, String> {
    // TODO(S3): rasl_color::normalize_model and the color types' own constructor.
    let lower = model.to_lowercase();
    let name = match lower.as_str() {
        "rgb" => "srgb",
        "linear_rgb" | "linearrgb" => "linear",
        "rec709" | "rec709_rgb" | "rec709rgb" => "rec709_rgb_prime",
        other => other,
    };
    let ty = get_payload_type(&format!("color:{name}"))
        .ok_or_else(|| format!("Unknown color model: {name}"))?;
    MatrixPayload::of_type(ty, data, Tags::default()).map_err(|e| e.0)
}

/// A payload of type `ty` over `data` (Python's `payload_cls(data)`).
///
/// # Errors
/// The type's refusal of the data.
pub fn typed_payload(
    ty: &'static rasl_signal::PayloadType,
    data: Array2<f32>,
) -> Result<MatrixPayload, String> {
    // TODO(S3): a color type's own constructor (its model and encoding tags).
    MatrixPayload::of_type(ty, data, Tags::default()).map_err(|e| e.0)
}
