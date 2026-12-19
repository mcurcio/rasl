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

use crate::support::{matrix_of, node_accessors, parse, schema, stamp_from, NodeBase};
use rasl_color::models::Model;
use rasl_color::payloads::{default_encoding, model_of, model_of_type};
use rasl_color::{convert_into, model_type, new_color, COLOR};
use rasl_graph::FrameHeader;
use rasl_signal::Tags;

/// The model names a Color node takes (Python's `ColorModel`, and the Rust-only `hsv`, `xyy`
/// and `rgbww`).
pub const MODELS: [&str; 15] = [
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
    "hsv",
    "xyy",
    "rgbww",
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
    target_model: Model,
    /// The header of a converted colour: the target model, its type's own encoding
    /// (`to_model`'s labels).
    converted: FrameHeader,
    /// The header of a plain matrix read as this model: the encoding is the model's name as
    /// written (`new_color(.., Some(model))`).
    labelled: FrameHeader,
}

fn tags(model: Model, encoding: &str) -> Tags {
    Tags {
        model: Some(std::sync::Arc::from(model.name())),
        encoding: Some(std::sync::Arc::from(encoding)),
    }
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
        let target_model = model_of_type(target).expect("a model's own type");
        let base = NodeBase::new(&config.base);
        let header = |tags: Tags| FrameHeader {
            topic: std::sync::Arc::from(""),
            timestamp: 0.0,
            payload_type: target,
            tags,
            metadata: std::sync::Arc::clone(base.metadata_arc()),
        };
        let converted = header(tags(target_model, default_encoding(target)));
        let labelled = header(tags(target_model, &config.model));
        Ok(Self {
            base,
            inputs: PortSpecs::new([("color", input)]),
            // The output declares its model's own type, so a port that takes only some
            // models (rgb|oklab) judges it when the graph is built
            outputs: PortSpecs::new([("color", OutputPortSpec::new(target))]),
            model: config.model.clone(),
            target,
            target_model,
            converted,
            labelled,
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
        // A handle on the input (reference counts only), so the output can be acquired
        let Some(frame) = io.read("color")?.cloned() else {
            return Ok(());
        };
        let frame = &frame;
        let payload = matrix_of(frame, self.base.id())?;
        let ty = payload.payload_type();
        // Already this model's colour: passed on as it is
        if ty.is_a(&COLOR) && ty.is_a(self.target) {
            let out = frame.with_payload(payload.clone());
            return io.write("color", out);
        }
        let data = payload.data();
        let (rows, channels) = data.dim();
        let width = self.target_model.components();
        if ty.is_a(&COLOR) {
            // Converted into the output's buffer (to_model, without the new array)
            let model = model_of(payload).expect("a colour has a model");
            if channels != model.components() {
                return Err(NodeError::from_error(
                    rasl_color::convert(payload.view(), model, self.target_model)
                        .expect_err("a width that is not the model's"),
                ));
            }
            stamp_from(&mut self.converted, frame);
            let out = io.acquire_with("color", rows, Some(width))?.buf;
            convert_into(payload.view(), model, self.target_model, out)
                .map_err(NodeError::from_error)?;
            return io.commit("color", &self.converted);
        }
        // A plain matrix read as this model: copied in, a single column regrouped into
        // elements (new_color's rules; anything else is its error)
        let fits = channels == width || (channels == 1 && rows % width == 0);
        if !fits {
            let error = new_color(self.target, data.clone(), Some(&self.model))
                .expect_err("a shape new_color refuses");
            return Err(NodeError::from_error(error));
        }
        stamp_from(&mut self.labelled, frame);
        let mut out = io
            .acquire_with("color", rows * channels / width, Some(width))?
            .buf;
        if channels == width {
            out.assign(data);
        } else {
            for (o, v) in out.iter_mut().zip(data.iter()) {
                *o = *v;
            }
        }
        io.commit("color", &self.labelled)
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
