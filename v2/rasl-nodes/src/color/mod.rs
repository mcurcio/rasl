//! Color nodes. A port of `nodes/color/`.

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
