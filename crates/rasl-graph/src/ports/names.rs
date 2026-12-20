//! Port names a node takes from its settings. A port of `graph/ports/names.py` (mcurcio/rasl
//! PR 26).
//!
//! A node may name its ports in its settings, written as a block of bare names:
//! `effects { movie; ambient; }` (`HassLight`'s `effects`), `ports { hue; lightness; }`
//! (`Compose`'s). The config hands such a block over as a map of names to `true`;
//! [`names_of_block`] reads it as the list of names, in the order written, and
//! [`labeled_names_of_block`] as names each with an optional label (`movie "Movie night";`). A port name is
//! what a `connect` line can reach ([`PORT_NAME_PATTERN`]); the config's port references
//! build on the same pattern.

use serde::{Deserialize, Deserializer};

use crate::ConfigValue;

/// What a port name may be: a letter or `_`, then letters, digits and `_`. The one home of
/// this rule: the config's port references (`node.port`) and [`is_port_name`] follow it.
pub const PORT_NAME_PATTERN: &str = r"[A-Za-z_][A-Za-z0-9_]*";

/// Whether `name` is a port name ([`PORT_NAME_PATTERN`], whole).
pub fn is_port_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A setting that may be written as a block of bare names (`name { a; b; }`), as a list of
/// strings: a map's keys in the order written, or a list as it is. Use it as
/// `#[serde(deserialize_with = "rasl_graph::ports::names::names_of_block")]`; the node checks
/// the names themselves (with [`is_port_name`] when they name ports).
///
/// # Errors
/// serde's, when the value is neither a map nor a list of strings.
pub fn names_of_block<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    match ConfigValue::deserialize(d)? {
        ConfigValue::Object(map) => Ok(map.keys().cloned().collect()),
        other => Vec::<String>::deserialize(other).map_err(serde::de::Error::custom),
    }
}

/// A name written in a block, and the label written after it, if any
/// ([`labeled_names_of_block`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabeledName {
    /// The name, as written.
    pub name: String,
    /// The string written after it; `None` for a bare name.
    pub label: Option<String>,
}

/// A setting written as a block of names, each bare or followed by one string, its label:
/// `options { movie "Movie night"; ambient; }`. A bare name is a flag (`true`); a name with
/// one value is that value, so a label must be a string. A list of strings is a list of bare
/// names. Use it as `#[serde(deserialize_with = "...::labeled_names_of_block")]`; the node
/// checks the names and labels themselves.
///
/// # Errors
/// serde's, when the value is neither a map nor a list of strings, or a name is followed by
/// something other than one string.
pub fn labeled_names_of_block<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Vec<LabeledName>, D::Error> {
    match ConfigValue::deserialize(d)? {
        ConfigValue::Object(map) => map
            .into_iter()
            .map(|(name, value)| {
                let label = match value {
                    ConfigValue::Bool(true) => None,
                    ConfigValue::String(label) => Some(label),
                    other => {
                        return Err(serde::de::Error::custom(format!(
                            "'{name}' may be followed by one label string, as in {name} \"Shown name\"; got {other}"
                        )))
                    }
                };
                Ok(LabeledName { name, label })
            })
            .collect(),
        other => Ok(Vec::<String>::deserialize(other)
            .map_err(serde::de::Error::custom)?
            .into_iter()
            .map(|name| LabeledName { name, label: None })
            .collect()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_name_starts_with_a_letter_or_underscore() {
        for name in ["movie", "_x", "A1", "a_b_2"] {
            assert!(is_port_name(name), "{name}");
        }
        for name in ["", "1a", "a-b", "a b", "a.b", "é", "a/b"] {
            assert!(!is_port_name(name), "{name}");
        }
    }

    #[test]
    fn a_block_gives_its_names_in_the_order_written() {
        #[derive(Deserialize)]
        struct S {
            #[serde(deserialize_with = "names_of_block")]
            names: Vec<String>,
        }
        let block: S = serde_json::from_value(serde_json::json!({
            "names": {"movie": true, "ambient": true, "a": true}
        }))
        .unwrap();
        assert_eq!(block.names, ["movie", "ambient", "a"]);
        let list: S = serde_json::from_value(serde_json::json!({"names": ["b", "a"]})).unwrap();
        assert_eq!(list.names, ["b", "a"]);
        assert!(serde_json::from_value::<S>(serde_json::json!({"names": 3})).is_err());
    }

    #[test]
    fn a_labeled_block_gives_each_name_and_its_label_in_the_order_written() {
        #[derive(Deserialize)]
        struct S {
            #[serde(deserialize_with = "labeled_names_of_block")]
            names: Vec<LabeledName>,
        }
        let read = |v| serde_json::from_value::<S>(v).map(|s| s.names);
        let named = |name: &str, label: Option<&str>| LabeledName {
            name: name.into(),
            label: label.map(Into::into),
        };
        assert_eq!(
            read(serde_json::json!({"names": {"movie": "Movie night", "ambient": true}})).unwrap(),
            [named("movie", Some("Movie night")), named("ambient", None)]
        );
        assert_eq!(
            read(serde_json::json!({"names": ["b", "a"]})).unwrap(),
            [named("b", None), named("a", None)]
        );
        for bad in [
            serde_json::json!({"names": {"a": false}}),
            serde_json::json!({"names": {"a": 3}}),
            serde_json::json!({"names": {"a": ["x", "y"]}}),
            serde_json::json!({"names": 3}),
        ] {
            let e = read(bad.clone()).err().unwrap_or_else(|| panic!("{bad}"));
            if bad["names"].is_object() {
                assert!(e.to_string().contains("one label string"), "{e}");
            }
        }
    }
}
