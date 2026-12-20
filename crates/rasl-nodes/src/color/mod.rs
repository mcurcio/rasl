//! Color nodes. A port of `nodes/color/`.

use ndarray::Array2;
use rasl_color::{ColorError, COLOR};
use rasl_graph::NodeError;
use rasl_signal::MatrixPayload;

pub mod accent;
pub mod color_node;
pub mod compose;
pub mod correction;
pub mod hue_color;
pub mod hue_distance;
pub mod hue_histogram;
pub mod hue_stats;
pub mod lift;

pub use accent::AccentNode;
pub use color_node::ColorNode;
pub use compose::ComposeNode;
pub use correction::ColorCorrectionNode;
pub use hue_color::HueColorNode;
pub use hue_distance::HueDistanceNode;
pub use hue_histogram::HueHistogramNode;
pub use hue_stats::HueStatsNode;
pub use lift::LiftNode;

/// The settings of a node type whose `Config` adds nothing to the base.
#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlainConfig {
    /// The settings every node has (read by [`crate::support::parse`]).
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: rasl_graph::BaseNodeConfig,
}

crate::support::with_base!(PlainConfig);

impl PlainConfig {
    /// Read the settings.
    ///
    /// # Errors
    /// [`rasl_graph::NodeConfigError`] for a setting no node of this kind has.
    pub fn parse(value: &rasl_graph::ConfigValue) -> Result<Self, rasl_graph::NodeConfigError> {
        crate::support::parse(value)
    }
}

/// A payload of `model`'s own color type over `data` (Python's
/// `get_payload_type(f"color:{normalize_model(model)}")(data)`).
///
/// # Errors
/// An unknown model, or data the type refuses.
pub fn model_payload(model: &str, data: Array2<f32>) -> Result<MatrixPayload, ColorError> {
    rasl_color::new_color(rasl_color::model_type(model)?, data, None)
}

/// A payload of type `ty` over `data` (Python's `payload_cls(data)`): a color model's own type
/// through its constructor, any other type as it is.
///
/// # Errors
/// The type's refusal of the data, as its own error.
pub fn typed_payload(
    ty: &'static rasl_signal::PayloadType,
    data: Array2<f32>,
) -> Result<MatrixPayload, NodeError> {
    if ty.is_a(&COLOR) && !std::ptr::eq(ty, &COLOR) {
        return rasl_color::new_color(ty, data, None).map_err(NodeError::from_error);
    }
    MatrixPayload::of_type(ty, data, rasl_signal::Tags::default()).map_err(NodeError::from_error)
}

#[cfg(test)]
mod tests;
