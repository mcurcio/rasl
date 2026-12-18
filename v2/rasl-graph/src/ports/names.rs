//! Port names a node takes from its settings. A port of `graph/ports/names.py` (mcurcio/rasl
//! PR 26).
//!
//! A node may name its ports in its settings, written as a block of bare names:
//! `effects { movie; ambient; }` (`HassLight`'s `effects`), `ports { hue; lightness; }`
//! (`Compose`'s). The config hands such a block over as a map of names to `true`;
//! [`names_of_block`] reads it as the list of names, in the order written. A port name is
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
}
