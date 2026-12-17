//! `Color`: converts colours to one model. A port of `nodes/color/color_node.py`.
//!
//! ```text
//! node Color mixer oklch {}     # the model as the one value after the name
//! node Color toRgb { model rgb; }
//! ```

use std::collections::BTreeMap;

use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputCountError, InputPortSpec, InputSize, Node,
    NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, OutputSize, PortIo, PortSpecs,
    TickContext,
};
use rasl_signal::{PayloadType, LEVELS, MATRIX};
use serde::Deserialize;

use crate::support::{matrix_of, node_accessors, parse, schema, NodeBase};
use rasl_color::{model_type, new_color, to_model, COLOR};

/// The model names a Color node takes (Python's `ColorModel`).
pub const MODELS: [&str; 12] = [
    "oklch",
    "oklab",
    "okhsl",
    "okhsv",
    "hsbk",
    "srgb",
    "rgbw",
    "rgb",
    "hsl",
    "linear",
    "rec709",
    "rec709_rgb_prime",
];

/// A `Color` node's settings (Python's `ColorNode.Config`).
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ColorConfig {
    /// The settings every node has (read by [`crate::support::parse`]).
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// The output's color model: one of [`MODELS`].
    pub model: String,
}

crate::support::with_base!(ColorConfig);

impl ColorConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] on `model` when it is not one of [`MODELS`] (pydantic's literal message).
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let config: Self = parse(value)?;
        if !MODELS.contains(&config.model.as_str()) {
            let names: Vec<String> = MODELS.iter().map(|m| format!("'{m}'")).collect();
            let (last, rest) = names.split_last().expect("models are listed");
            return Err(NodeConfigError::field(
                "model",
                format!("Input should be {} or {last}", rest.join(", ")),
            ));
        }
        Ok(config)
    }
}

/// `node Color <name> <model>`: the one value is the output model (Python's `from_positional`).
///
/// # Errors
/// Python's message for more than one value.
pub fn from_positional(
    words: &[String],
    _written: &[String],
) -> Result<serde_json::Map<String, ConfigValue>, String> {
    if words.len() > 1 {
        return Err(format!(
            "a Color node takes one value after its name, the color model (got {})",
            words.len()
        ));
    }
    let mut out = serde_json::Map::new();
    if let Some(model) = words.first() {
        out.insert("model".into(), model.as_str().into());
    }
    Ok(out)
}

/// Converts its input to one color model.
///
/// A color of another model is converted (`to_model`); one already of the output's type
/// passes as it is. A plain matrix is labelled with the model as it is, a single column
/// regrouped into the model's elements. Device levels are refused when the graph is built:
/// no model reads them right.
pub struct ColorNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    model: String,
    target: &'static PayloadType,
}

impl ColorNode {
    /// A node with these settings.
    ///
    /// # Errors
    /// `Unsupported color model '<model>'` for a model no type is registered for.
    pub fn new(config: &ColorConfig) -> Result<Self, NodeConfigError> {
        let target = model_type(&config.model).map_err(|_| {
            NodeConfigError::field(
                "model",
                format!("Unsupported color model '{}'", config.model),
            )
        })?;
        let mut input = InputPortSpec::new(&MATRIX);
        // A plain single-column matrix is regrouped into this model's elements, so its
        // values must divide by the model's width (checked at load when known)
        input.values_multiple_of = target.components;
        // Device levels are no colour in any model: refused rather than mislabelled
        input.refuses = vec![&LEVELS];
        Ok(Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([("color", input)]),
            // The output declares its model's own type, so a port that takes only some
            // models (rgb|oklab) judges it when the graph is built
            outputs: PortSpecs::new([("color", OutputPortSpec::new(target))]),
            model: config.model.clone(),
            target,
        })
    }

    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&ColorConfig::parse(config)?)?))
    }
}

#[async_trait::async_trait]
impl Node for ColorNode {
    node_accessors!();

    /// Pure: A colour conversion of this tick's input.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::Pure
    }

    /// The input's element count, or for a plain single-column matrix regrouped into this
    /// model's elements, its values divided by the model's width.
    fn output_counts(
        &self,
        inputs: &BTreeMap<String, InputSize>,
    ) -> Result<BTreeMap<String, OutputSize>, InputCountError> {
        let size = inputs.get("color").copied().unwrap_or_default();
        let count = match (size.count, size.components, self.target.components) {
            (None, _, _) => None,
            (Some(n), Some(1), Some(width)) if width > 1 => Some(n / width),
            (Some(n), _, _) => Some(n),
        };
        Ok(BTreeMap::from([(
            "color".to_string(),
            OutputSize {
                count,
                components: None,
            },
        )]))
    }

    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read("color")? else {
            return Ok(());
        };
        let payload = matrix_of(frame, self.base.id())?;
        let out = if payload.payload_type().is_a(&COLOR) {
            if payload.payload_type().is_a(self.target) {
                payload.clone()
            } else {
                to_model(payload, self.target).map_err(NodeError::from_error)?
            }
        } else {
            new_color(self.target, payload.data().clone(), Some(&self.model))
                .map_err(NodeError::from_error)?
        };
        let out = frame.with_payload(out);
        io.write("color", out)
    }
}

/// Its settings' schema, with no description of `model`, as Python's has none.
fn settings_schema() -> serde_json::Value {
    let mut out = schema::<ColorConfig>();
    if let Some(model) = out["properties"]["model"].as_object_mut() {
        model.remove("description");
    }
    out
}

register_node!(NodeType::new(
    "ColorNode",
    NodeKind::Transform,
    ColorNode::build,
    settings_schema
)
.with_aliases(&["Color"])
.with_positional(from_positional));
