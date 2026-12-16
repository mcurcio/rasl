//! What rasl-config's tests share: loading config texts, and a few node types registered for
//! tests only.
//!
//! The test node types have names no real node type uses (`TestWave`, `TestSink`, ...), so
//! they never clash with the node crates' registrations.

#![allow(dead_code)]

use std::any::Any;
use std::collections::BTreeMap;

use rasl_config::load::load_texts;
use rasl_config::{parse_document, ConfigError, ConfigValue, LoadError, Rendered};
use rasl_graph::{
    register_node, CountSpec, InputPortSpec, Node, NodeConfigError, NodeKind, NodeType,
    OutputPortSpec, PortSpecs,
};
use rasl_signal::{Metadata, MATRIX};
use serde_json::json;

/// Config text as Python's `parse_document` reads it (named `config`).
pub fn doc(text: &str) -> Result<Rendered, ConfigError> {
    parse_document(text)
}

/// [`doc`], for a text that loads.
pub fn tree(text: &str) -> Rendered {
    doc(text).unwrap_or_else(|e| panic!("{e}"))
}

/// Several files in memory, loaded from `root`.
pub fn files(files: &[(&str, &str)], root: &str) -> Result<Rendered, ConfigError> {
    match load_texts(files, root) {
        Ok(tree) => Ok(tree),
        Err(LoadError::Config(error)) => Err(error),
        Err(other) => panic!("{other}"),
    }
}

/// The diagnostics of `error` as (code, line, message).
pub fn diagnostics(error: &ConfigError) -> Vec<(String, usize, String)> {
    error
        .diagnostics
        .iter()
        .map(|d| {
            (
                d.code.clone(),
                d.place.span().map_or(0, |s| s.start.line + 1),
                d.message.clone(),
            )
        })
        .collect()
}

/// The codes of `error`'s diagnostics.
pub fn codes(error: &ConfigError) -> Vec<String> {
    error.diagnostics.iter().map(|d| d.code.clone()).collect()
}

/// A node for tests: its ports and settings come from its type, it computes nothing. Every
/// output has 8 elements.
pub struct TestNode {
    id: String,
    pub config: ConfigValue,
    metadata: Metadata,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
}

impl Node for TestNode {
    fn id(&self) -> &str {
        &self.id
    }
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }
    fn metadata(&self) -> &Metadata {
        &self.metadata
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn number_field(config: &ConfigValue, name: &str) -> Result<(), NodeConfigError> {
    match config.get(name) {
        None => Ok(()),
        Some(v) if v.is_number() => Ok(()),
        Some(v) => Err(NodeConfigError::field(
            name,
            format!("Input should be a valid number, unable to parse string as a number ({v})"),
        )),
    }
}

fn node(
    config: &ConfigValue,
    inputs: &[&'static str],
    outputs: &[&'static str],
) -> Result<Box<dyn Node>, NodeConfigError> {
    let id = config
        .get("id")
        .and_then(ConfigValue::as_str)
        .ok_or_else(|| NodeConfigError::field("id", "Field required"))?
        .to_string();
    Ok(Box::new(TestNode {
        id,
        config: config.clone(),
        metadata: Metadata::new(),
        inputs: PortSpecs::new(inputs.iter().map(|n| (*n, InputPortSpec::new(&MATRIX)))),
        // Every output has a fixed count of 8 elements, so connections size without inputs.
        outputs: PortSpecs::new(
            outputs
                .iter()
                .map(|n| (*n, OutputPortSpec::new(&MATRIX).count(CountSpec::Fixed(8)))),
        ),
    }))
}

fn base_properties() -> serde_json::Map<String, ConfigValue> {
    json!({
        "id": {"type": "string"},
        "metadata": {"type": "object", "additionalProperties": {"type": "string"}},
        "max_consecutive_errors": {"type": ["integer", "null"]},
    })
    .as_object()
    .cloned()
    .expect("an object")
}

fn schema(properties: ConfigValue, required: &[&str]) -> ConfigValue {
    let mut all = base_properties();
    all.extend(properties.as_object().cloned().unwrap_or_default());
    let mut required: Vec<&str> = required.to_vec();
    required.insert(0, "id");
    json!({"type": "object", "properties": all, "required": required})
}

/// `TestWave`: a source with one output `output` and an optional `fps`.
fn wave(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    number_field(config, "fps")?;
    node(config, &[], &["output"])
}
fn wave_schema() -> ConfigValue {
    schema(
        json!({"fps": {"type": "number"}, "shape": {"type": "string"}}),
        &[],
    )
}
register_node!(NodeType::new(
    "TestWave",
    NodeKind::Source,
    wave,
    wave_schema
));

/// `TestSmooth` (alias `TestSmoothing`): input `input`, output `output`, optional `alpha`.
fn smooth(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    number_field(config, "alpha")?;
    node(config, &["input"], &["output"])
}
fn smooth_schema() -> ConfigValue {
    schema(json!({"alpha": {"type": "number"}}), &[])
}
register_node!(
    NodeType::new("TestSmooth", NodeKind::Transform, smooth, smooth_schema)
        .with_aliases(&["TestSmoothing"])
);

/// `TestSink`: one input `input`, no outputs.
fn sink(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    node(config, &["input"], &[])
}
fn sink_schema() -> ConfigValue {
    schema(json!({}), &[])
}
register_node!(NodeType::new("TestSink", NodeKind::Sink, sink, sink_schema));

/// `TestNeeds`: a transform that requires `level` (a number) and takes `universe` blocks.
fn needs(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    if config.get("level").is_none() {
        return Err(NodeConfigError::field("level", "Field required"));
    }
    number_field(config, "level")?;
    node(config, &["input"], &["output"])
}
fn needs_schema() -> ConfigValue {
    schema(
        json!({
            "level": {"type": "number"},
            "universe": {"type": "array", "items": {"$ref": "#/definitions/Universe"}},
            "ports": {"type": "array", "items": {"type": "string"}},
        }),
        &["level"],
    )
}
register_node!(NodeType::new(
    "TestNeeds",
    NodeKind::Transform,
    needs,
    needs_schema
));

/// `TestModel`: takes one value after its id, its `model` (as Python's Color node does).
fn model(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    node(config, &[], &["output"])
}
fn model_schema() -> ConfigValue {
    schema(json!({"model": {"type": "string"}}), &[])
}
fn model_positional(
    words: &[String],
    _written: &[String],
) -> Result<serde_json::Map<String, ConfigValue>, String> {
    match words {
        [] => Ok(serde_json::Map::new()),
        [model] => Ok(BTreeMap::from([("model".to_string(), json!(model))])
            .into_iter()
            .collect()),
        _ => Err(format!(
            "a TestModel node takes one value after its name, the color model (got {})",
            words.len()
        )),
    }
}
register_node!(
    NodeType::new("TestModel", NodeKind::Source, model, model_schema)
        .with_positional(model_positional)
);

/// `TestSat`: a source with an optional `min_saturation` (as Python's HueHistogram and Accent).
fn sat(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    number_field(config, "min_saturation")?;
    node(config, &["input"], &["output"])
}
fn sat_schema() -> ConfigValue {
    schema(json!({"min_saturation": {"type": "number"}}), &[])
}
register_node!(NodeType::new("TestSat", NodeKind::Transform, sat, sat_schema));
