//! Node settings as a config gives them. A port of `graph/node/config.py`.
//!
//! The config layer (S8) turns each `node` directive into a [`ConfigValue`]: a JSON-like
//! tree of the directive's settings, `id` included, values as knobly renders them. A node
//! type reads it with [`parse_node_config`] into the [`BaseNodeConfig`] every node has and
//! its own `serde` struct, which names every other field as the Python `Config` class does
//! (so the same `.conf` files load) and carries `#[serde(deny_unknown_fields)]` (Python's
//! `extra="forbid"`). The two are read apart, not with `#[serde(flatten)]`, so an error
//! names its setting and unknown settings are refused. [`node_config_schema`] gives the
//! JSON Schema of both together.
//!
//! The messages are serde's, with the setting in [`NodeConfigError::field`]. Turning them
//! into Python's wording where a diagnostic is compared is the config layer's job.

use std::collections::BTreeMap;

use serde::Deserialize;

/// A node's settings as the config gives them.
pub type ConfigValue = serde_json::Value;

/// A node's settings refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct NodeConfigError {
    /// The setting it is about (`fps`), or `None` for the node as a whole.
    pub field: Option<String>,
    /// What is wrong, as Python's validation says it where the parity tests compare it.
    pub message: String,
}

impl NodeConfigError {
    /// An error on a field.
    pub fn field(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: Some(field.into()),
            message: message.into(),
        }
    }

    /// An error on the whole node.
    pub fn node(message: impl Into<String>) -> Self {
        Self {
            field: None,
            message: message.into(),
        }
    }
}

/// Settings every node has (Python's `BaseNodeConfig`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
pub struct BaseNodeConfig {
    /// The node's id, unique in its graph.
    #[schemars(description = "Unique node identifier")]
    pub id: String,
    /// Key-value metadata attached to the frames the node makes.
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    /// Failed pulls in a row after which the node is disabled, or `None` for the default.
    #[serde(default)]
    pub max_consecutive_errors: Option<u32>,
}

/// Read a node type's config struct from a [`ConfigValue`], mapping serde's error to a
/// [`NodeConfigError`].
///
/// # Errors
/// [`NodeConfigError`] if the value does not fit `T`.
pub fn parse_config<T: serde::de::DeserializeOwned>(
    value: &ConfigValue,
) -> Result<T, NodeConfigError> {
    serde_path_to_error::deserialize(value).map_err(|e| {
        let path = e.path().to_string();
        let message = e.into_inner().to_string();
        if path.is_empty() || path == "." {
            NodeConfigError::node(message)
        } else {
            NodeConfigError::field(path, message)
        }
    })
}

/// The names [`BaseNodeConfig`] takes; [`parse_node_config`] gives the rest to the node.
pub const BASE_SETTINGS: [&str; 3] = ["id", "metadata", "max_consecutive_errors"];

/// Read a node's settings: the [`BaseNodeConfig`] from the base settings, and `T` from all
/// the others.
///
/// # Errors
/// [`NodeConfigError`], naming the setting, if either part does not fit or the value is not
/// a map.
pub fn parse_node_config<T: serde::de::DeserializeOwned>(
    value: &ConfigValue,
) -> Result<(BaseNodeConfig, T), NodeConfigError> {
    let map = value
        .as_object()
        .ok_or_else(|| NodeConfigError::node("a node's settings are a map"))?;
    let (base, own): (serde_json::Map<_, _>, serde_json::Map<_, _>) = map
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .partition(|(k, _)| BASE_SETTINGS.contains(&k.as_str()));
    let base = parse_config(&ConfigValue::Object(base))?;
    let own = parse_config(&ConfigValue::Object(own)).map_err(|mut error| {
        // serde names an unknown setting only in its message
        if error.field.is_none() {
            if let Some(name) = error
                .message
                .strip_prefix("unknown field `")
                .and_then(|m| m.split('`').next())
            {
                error.field = Some(name.to_string());
            }
        }
        error
    })?;
    Ok((base, own))
}

/// The JSON Schema of a node type's settings: `T`'s, with [`BaseNodeConfig`]'s properties
/// and required names added, and no other properties allowed.
pub fn node_config_schema<T: schemars::JsonSchema>() -> serde_json::Value {
    let mut schema = serde_json::to_value(schemars::schema_for!(T)).expect("a schema is JSON");
    let base =
        serde_json::to_value(schemars::schema_for!(BaseNodeConfig)).expect("a schema is JSON");
    let object = schema
        .as_object_mut()
        .expect("a struct's schema is an object");
    let properties = object
        .entry("properties")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .expect("properties is an object");
    for (name, property) in base["properties"].as_object().into_iter().flatten() {
        properties.insert(name.clone(), property.clone());
    }
    let required = object
        .entry("required")
        .or_insert_with(|| serde_json::json!([]))
        .as_array_mut()
        .expect("required is a list");
    for name in base["required"].as_array().into_iter().flatten() {
        if !required.contains(name) {
            required.push(name.clone());
        }
    }
    if let Some(definitions) = base.get("definitions").and_then(|d| d.as_object()) {
        let own = object
            .entry("definitions")
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .expect("definitions is an object");
        for (name, definition) in definitions {
            own.entry(name.clone())
                .or_insert_with(|| definition.clone());
        }
    }
    object.insert(
        "additionalProperties".into(),
        serde_json::Value::Bool(false),
    );
    schema
}

/// A source's output frame rate (Python's `SourceNodeConfig.fps`): a [`Frequency`] from
/// 0.1 Hz to 1000 Hz. A source's config has `#[serde(default)] fps: Option<Fps>`.
///
/// [`Frequency`]: rasl_units::Frequency
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
pub struct Fps(rasl_units::Frequency);

impl Fps {
    /// `frequency`, if it is a frame rate a source takes.
    ///
    /// # Errors
    /// Python's message, if it is outside 0.1 Hz to 1000 Hz.
    pub fn new(frequency: rasl_units::Frequency) -> Result<Self, String> {
        if (0.1..=1000.0).contains(&frequency.hz()) {
            Ok(Self(frequency))
        } else {
            Err(format!(
                "fps must be between 0.1hz and 1000hz (got {frequency})"
            ))
        }
    }

    /// The rate.
    pub fn frequency(self) -> rasl_units::Frequency {
        self.0
    }

    /// The rate in hertz.
    pub fn hz(self) -> f64 {
        self.0.hz()
    }
}

impl<'de> Deserialize<'de> for Fps {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(rasl_units::Frequency::deserialize(deserializer)?)
            .map_err(serde::de::Error::custom)
    }
}

impl schemars::JsonSchema for Fps {
    fn schema_name() -> String {
        "Fps".into()
    }

    fn json_schema(generator: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
        let mut schema = rasl_units::Frequency::json_schema(generator).into_object();
        schema.metadata().description = Some("Output frame rate (e.g. '30', '30hz')".into());
        schema.into()
    }
}
