//! A `node` directive: its type, its id, and the settings it gives. A port of Python's
//! `rasl.config.node_directive`.
//!
//! A node type declares its settings as a serde struct (with a JSON schema); each directive in
//! the node's block is one setting, by name. This module turns a directive into the
//! [`ConfigValue`] the type reads, refuses settings the type does not have, and places the
//! type's own refusal on the line that gave the setting.

use std::collections::BTreeMap;

use rasl_graph::{get_node_type, Node, NodeConfigError, NodeType};
use serde_json::Map;

use crate::document::{arg_texts, children, scalar};
use crate::error::{config_error, ConfigError};
use crate::structure::{ParamValue, ROUTING_KEYWORDS};
use crate::tree::{Directive, Rendered};
use crate::ConfigValue;

type Settings = Map<String, ConfigValue>;

/// A repeated setting's values once `value` is added to what earlier lines gave.
fn accumulated(existing: ConfigValue, value: ConfigValue) -> ConfigValue {
    match existing {
        ConfigValue::Array(mut items) if items.first().is_some_and(ConfigValue::is_array) => {
            items.push(value);
            ConfigValue::Array(items)
        }
        other => ConfigValue::Array(vec![other, value]),
    }
}

/// Add one setting line's value to `result`, under `key` (default: its keyword).
///
/// A nested block becomes a map (its own values, if any, as `id`: one, or `_args`: several)
/// and repeated blocks a list of maps; a line with no value is a flag (`true`); one value is a
/// scalar and several a list. A repeated key accumulates.
fn put_setting(result: &mut Settings, child: &Directive<'_>, key: Option<&str>) {
    let keyword = key.unwrap_or(child.name()).to_string();
    let mut values: Vec<ConfigValue> = child.values().iter().map(scalar).collect();
    // Python tests `if child.block:`: an empty block counts as none.
    if child.block().is_some_and(|b| !b.is_empty()) {
        let mut child_map = extract(child, &[], None);
        if values.len() == 1 {
            child_map
                .entry("id")
                .or_insert_with(|| values.pop().expect("one value"));
        } else if !values.is_empty() {
            child_map
                .entry("_args")
                .or_insert(ConfigValue::Array(values));
        }
        let child_map = ConfigValue::Object(child_map);
        // A key keeps its first place when it repeats, as a Python dict does.
        match result.get_mut(&keyword) {
            None => {
                result.insert(keyword, child_map);
            }
            Some(ConfigValue::Array(items)) => items.push(child_map),
            Some(existing) => {
                let old = std::mem::take(existing);
                *existing = ConfigValue::Array(vec![old, child_map]);
            }
        }
    } else if values.is_empty() {
        result.insert(keyword, ConfigValue::Bool(true));
    } else {
        let value = if values.len() == 1 {
            values.pop().expect("one value")
        } else {
            ConfigValue::Array(values)
        };
        // A key keeps its first place when it repeats, as a Python dict does.
        match result.get_mut(&keyword) {
            Some(existing) => {
                let old = std::mem::take(existing);
                *existing = accumulated(old, value);
            }
            None => {
                result.insert(keyword, value);
            }
        }
    }
}

/// The settings a directive's block gives, skipping `exclude`; `placed` records the line
/// that set each key (the last one, for a repeated key).
fn extract<'t>(
    directive: &Directive<'t>,
    exclude: &[&str],
    mut placed: Option<&mut BTreeMap<String, Directive<'t>>>,
) -> Settings {
    let mut result = Settings::new();
    for child in children(directive, None) {
        if exclude.contains(&child.name()) {
            continue;
        }
        put_setting(&mut result, &child, None);
        if let Some(placed) = placed.as_deref_mut() {
            placed.insert(child.name().to_string(), child);
        }
    }
    result
}

/// A node's `metadata`, from its string and block forms, or `None` if it has none.
///
/// `metadata "room=den" "zone=2";` gives each `key=value` value (a value with no `=` is
/// ignored); `metadata { room den; zone 2; }` gives each line's one value. Several
/// `metadata` directives, of either form, merge.
///
/// # Errors
/// `rasl/metadata` on the line at fault, for a block line with no value or several, a
/// nested block, a value on a block's own line, or a key given twice.
fn metadata(directive: &Directive<'_>, tree: &Rendered) -> Result<Option<Settings>, ConfigError> {
    let found = children(directive, Some("metadata"));
    if found.is_empty() {
        return Ok(None);
    }
    let mut result = Settings::new();
    let mut put = |key: &str, value: &str, at: &Directive<'_>| -> Result<(), ConfigError> {
        if result.contains_key(key) {
            return Err(config_error(
                at,
                &format!("metadata key '{key}' is given twice"),
                "rasl/metadata",
                tree,
            ));
        }
        result.insert(key.to_string(), ConfigValue::String(value.to_string()));
        Ok(())
    };
    for item in &found {
        if item.block().is_none() {
            for text in arg_texts(item) {
                if let Some((key, value)) = text.split_once('=') {
                    put(key, value, item)?;
                }
            }
            continue;
        }
        if !item.values().is_empty() {
            return Err(config_error(
                item,
                "a metadata block takes no values on its own line; put each entry inside it",
                "rasl/metadata",
                tree,
            ));
        }
        for entry in children(item, None) {
            let values = arg_texts(&entry);
            if entry.block().is_some() || values.len() != 1 {
                return Err(config_error(
                    &entry,
                    &format!(
                        "metadata entry '{}' takes exactly one value, like `{} value;`",
                        entry.name(),
                        entry.name()
                    ),
                    "rasl/metadata",
                    tree,
                ));
            }
            put(entry.name(), &values[0], &entry)?;
        }
    }
    Ok(Some(result))
}

/// Whether a schema property is a list of blocks (maps or structs), also inside an optional.
/// Lists of plain values are left alone: a block such as `ports { h; s; l; }` is their whole value.
fn is_list_of_blocks(property: &ConfigValue, definitions: Option<&ConfigValue>) -> bool {
    let resolve = |schema: &'_ ConfigValue| -> Option<ConfigValue> {
        match schema.get("$ref").and_then(ConfigValue::as_str) {
            Some(reference) => {
                let name = reference.rsplit('/').next()?;
                definitions.and_then(|d| d.get(name)).cloned()
            }
            None => Some(schema.clone()),
        }
    };
    let Some(property) = resolve(property) else {
        return false;
    };
    for key in ["anyOf", "oneOf", "allOf"] {
        if let Some(options) = property.get(key).and_then(ConfigValue::as_array) {
            if options.iter().any(|o| is_list_of_blocks(o, definitions)) {
                return true;
            }
        }
    }
    let is_array = match property.get("type") {
        Some(ConfigValue::String(t)) => t == "array",
        Some(ConfigValue::Array(types)) => types.iter().any(|t| t == "array"),
        _ => false,
    };
    if !is_array {
        return false;
    }
    let Some(items) = property.get("items") else {
        return false;
    };
    if items.get("$ref").is_some() {
        return true;
    }
    let Some(items) = resolve(items) else {
        return false;
    };
    match items.get("type") {
        Some(ConfigValue::String(t)) => t == "object",
        Some(ConfigValue::Array(types)) => types.iter().any(|t| t == "object"),
        _ => items.get("properties").is_some(),
    }
}

fn definitions(schema: &ConfigValue) -> Option<&ConfigValue> {
    schema.get("definitions").or_else(|| schema.get("$defs"))
}

/// Make a lone nested block a one-item list where the setting takes a list of blocks.
fn wrap_single_blocks(schema: &ConfigValue, raw: &mut Settings) {
    let Some(properties) = schema.get("properties").and_then(ConfigValue::as_object) else {
        return;
    };
    let defs = definitions(schema);
    for (name, property) in properties {
        if raw.get(name).is_some_and(ConfigValue::is_object) && is_list_of_blocks(property, defs) {
            let single = raw.get_mut(name).expect("present");
            let value = std::mem::take(single);
            *single = ConfigValue::Array(vec![value]);
        }
    }
}

/// The settings a node type's schema lists, or `None` when it lists none (a schema that does
/// not say, so nothing is refused).
fn known_settings(schema: &ConfigValue) -> Option<Vec<&str>> {
    let properties = schema.get("properties")?.as_object()?;
    Some(properties.keys().map(String::as_str).collect())
}

fn invalid(node_id: &str, problems: &[(String, String)]) -> String {
    let joined: Vec<String> = problems
        .iter()
        .map(|(key, message)| {
            if key.is_empty() {
                message.clone()
            } else {
                format!("{key}: {message}")
            }
        })
        .collect();
    format!("Invalid config for node '{node_id}': {}", joined.join("; "))
}

/// Replace `raw`'s settings with what a node of a graph type gives them: each key a param
/// names loses the inner line's own value, then the params' lines give it theirs.
fn apply_params<'t>(
    raw: &mut Settings,
    placed: &mut BTreeMap<String, Directive<'t>>,
    params: &[ParamValue<'t>],
) {
    for param in params {
        raw.shift_remove(&param.key);
    }
    for param in params {
        put_setting(raw, &param.directive, Some(&param.key));
        placed.insert(param.key.clone(), param.directive);
    }
}

/// A node's settings, read from its directive and checked against its type's schema, with the
/// lines that gave each (Python's `node_config`, up to the point where pydantic validates).
pub struct NodeSettings<'t> {
    /// The node's registered type.
    pub node_type: &'static NodeType,
    /// Its settings, `id` included, as its type reads them.
    pub config: ConfigValue,
    placed: BTreeMap<String, Directive<'t>>,
    directive: Directive<'t>,
    node_id: String,
}

impl<'t> NodeSettings<'t> {
    /// Where a problem with setting `field` goes: the line that gave it, else the node's line.
    pub fn place_of(&self, field: Option<&str>) -> Directive<'t> {
        field
            .and_then(|f| self.placed.get(f))
            .copied()
            .unwrap_or(self.directive)
    }

    /// The node type's refusal of these settings as a [`ConfigError`], placed on the line
    /// that gave the setting at fault (`rasl/invalid-node`).
    pub fn refused(&self, error: &NodeConfigError, tree: &Rendered) -> ConfigError {
        let problem = (
            error.field.clone().unwrap_or_default(),
            error.message.clone(),
        );
        config_error(
            &self.place_of(error.field.as_deref()),
            &invalid(&self.node_id, &[problem]),
            "rasl/invalid-node",
            tree,
        )
    }

    /// A new node from these settings.
    ///
    /// # Errors
    /// The type's refusal, placed by [`NodeSettings::refused`].
    pub fn build(&self, tree: &Rendered) -> Result<Box<dyn Node>, ConfigError> {
        (self.node_type.build)(&self.config).map_err(|e| self.refused(&e, tree))
    }
}

/// A node's registered type and its settings, from its directive.
///
/// `params` are values a node of a graph type gives this inner node: each replaces the
/// directive's own setting of its key (several for one key accumulate), and a problem with
/// one is placed on the line that gives it.
///
/// # Errors
/// `rasl/unknown-node` for a type that is not registered; `rasl/node-syntax` for values after
/// the id the type does not take; `rasl/metadata`; `rasl/invalid-node` for a setting the
/// type's schema does not list (Python's "Extra inputs are not permitted").
pub fn node_settings<'t>(
    type_name: &str,
    node_id: &str,
    directive: Directive<'t>,
    tree: &Rendered,
    params: &[ParamValue<'t>],
) -> Result<NodeSettings<'t>, ConfigError> {
    let Some(node_type) = get_node_type(type_name) else {
        return Err(config_error(
            &directive,
            &format!("Unknown node type '{type_name}'"),
            "rasl/unknown-node",
            tree,
        ));
    };
    let mut placed = BTreeMap::new();
    let mut raw = extract(&directive, ROUTING_KEYWORDS, Some(&mut placed));
    apply_params(&mut raw, &mut placed, params);
    raw.insert("id".into(), ConfigValue::String(node_id.to_string()));

    // Values on the node's own line, after its type and name, are the node type's to read
    let words: Vec<String> = arg_texts(&directive).into_iter().skip(2).collect();
    let written: Vec<String> = directive
        .values()
        .iter()
        .skip(2)
        .map(|v| v.text.clone())
        .collect();
    let positional = match node_type.positional {
        Some(read) => read(&words, &written),
        None if words.is_empty() => Ok(Map::new()),
        None => Err("this node type takes no values after its name".to_string()),
    };
    match positional {
        Ok(found) => raw.extend(found),
        Err(message) => return Err(config_error(&directive, &message, "rasl/node-syntax", tree)),
    }

    if let Some(found) = metadata(&directive, tree)? {
        raw.insert("metadata".into(), ConfigValue::Object(found));
    }
    raw.shift_remove("type");

    let schema = (node_type.schema)();
    wrap_single_blocks(&schema, &mut raw);
    if let Some(known) = known_settings(&schema) {
        let extra: Vec<(String, String)> = raw
            .keys()
            .filter(|key| !known.contains(&key.as_str()))
            .map(|key| (key.clone(), "Extra inputs are not permitted".to_string()))
            .collect();
        if let Some((first, _)) = extra.first() {
            let at = placed.get(first).copied().unwrap_or(directive);
            return Err(config_error(
                &at,
                &invalid(node_id, &extra),
                "rasl/invalid-node",
                tree,
            ));
        }
    }
    Ok(NodeSettings {
        node_type,
        config: ConfigValue::Object(raw),
        placed,
        directive,
        node_id: node_id.to_string(),
    })
}
