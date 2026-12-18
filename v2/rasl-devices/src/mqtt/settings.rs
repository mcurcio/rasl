//! Broker settings: the ones every MQTT node takes, and the connection they describe. A port
//! of `rasl/devices/mqtt/settings.py` (mcurcio/rasl PR 26).
//!
//! [`MqttBrokerSettings`] is read from a node's settings beside its own, so every MQTT node
//! is set up the same way. [`BrokerConfig`] is what those settings describe: one client
//! connection, and the key a session is shared under. The password never appears in a config
//! file: `password_env` names the environment variable that holds it, read when the session
//! opens.

use std::fmt;

use rasl_graph::{NodeConfigError, PlanWarning};
use serde::Deserialize;

use crate::common::{check_range, value_error};

/// The broker port when `tls` is off and `port` is unset.
pub const MQTT_PORT: u16 = 1883;

/// The broker port when `tls` is on and `port` is unset.
pub const MQTTS_PORT: u16 = 8883;

/// The default `client_id`.
pub const DEFAULT_CLIENT_ID: &str = "rasl";

/// What one topic level rasl names from a setting may hold: letters, digits, `_` and `-`
/// (no `/`, `+`, `#` or spaces). [`is_topic_segment`] checks it.
pub const TOPIC_SEGMENT_PATTERN: &str = "^[A-Za-z0-9_-]+$";

/// Whether `s` is one topic level rasl may name ([`TOPIC_SEGMENT_PATTERN`]).
pub fn is_topic_segment(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Whether `s` is an environment variable name `password_env` may give.
fn is_env_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The broker settings cannot be used as written: the password's environment variable is
/// not set, or the CA file cannot be read. A node's `start` fails with it; it is a config
/// error, not a broker outage.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct MqttConfigError(pub String);

/// One client connection to one broker. Nodes with equal configs share a session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BrokerConfig {
    /// The broker's host name or IP address.
    pub host: String,
    /// Its TCP port.
    pub port: u16,
    /// Connect over TLS, checking the broker's certificate.
    pub tls: bool,
    /// A CA certificate file (PEM) to check it against; `None` uses the public web roots.
    pub tls_ca: Option<String>,
    /// The user to sign in as; `None` signs in anonymously.
    pub username: Option<String>,
    /// The environment variable holding the password; `None` for none.
    pub password_env: Option<String>,
    /// The MQTT client id, and the first level of every topic rasl publishes on this broker.
    /// Unique per rasl on one broker.
    pub client_id: String,
}

impl BrokerConfig {
    /// `<client_id>/status`: `online` while the session is connected, else `offline`
    /// (retained; see [`super::session`]).
    pub fn status_topic(&self) -> String {
        format!("{}/status", self.client_id)
    }

    /// The password, read from `password_env` now; `None` when there is no `password_env`.
    ///
    /// # Errors
    /// [`MqttConfigError`] if `password_env` names a variable that is not set (or not
    /// Unicode).
    pub fn password(&self) -> Result<Option<String>, MqttConfigError> {
        let Some(name) = &self.password_env else {
            return Ok(None);
        };
        std::env::var(name).map(Some).map_err(|_| {
            MqttConfigError(format!(
                "password_env names {name}, which is not set in rasl's environment"
            ))
        })
    }

    /// Every field, as text: the session's resource key ([`super::session_key`]). The
    /// password's variable name, never the password. A field added to `BrokerConfig` fails
    /// to compile here until it is part of the key.
    pub fn key_params(&self) -> Vec<String> {
        let Self {
            host,
            port,
            tls,
            tls_ca,
            username,
            password_env,
            client_id,
        } = self;
        vec![
            host.clone(),
            port.to_string(),
            tls.to_string(),
            format!("{tls_ca:?}"),
            format!("{username:?}"),
            format!("{password_env:?}"),
            client_id.clone(),
        ]
    }

    /// For log lines: host, port, tls, username and client id. Never the password.
    pub fn describe(&self) -> Described<'_> {
        Described(self)
    }
}

/// [`BrokerConfig::describe`]: `client 'rasl' at mqtt.lan:1883 (tls off, user 'rasl')`.
#[derive(Debug, Clone, Copy)]
pub struct Described<'a>(&'a BrokerConfig);

impl fmt::Display for Described<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let c = self.0;
        write!(
            f,
            "client '{}' at {}:{} (tls {}, ",
            c.client_id,
            c.host,
            c.port,
            if c.tls { "on" } else { "off" }
        )?;
        match &c.username {
            Some(user) => write!(f, "user '{user}')"),
            None => f.write_str("anonymous)"),
        }
    }
}

fn default_client_id() -> String {
    DEFAULT_CLIENT_ID.into()
}

/// The broker settings every MQTT node takes, read beside its own settings (Python's
/// `MqttBrokerSettings` mixin). The schema's descriptions are Python's.
///
/// ```text
/// node HassLight tv {
///     broker mqtt.example.lan;
///     username rasl;
///     password_env RASL_MQTT_PASSWORD;
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MqttBrokerSettings {
    /// The broker's host name or IP address.
    #[schemars(length(min = 1), description = "The broker's host name or IP address")]
    pub broker: String,
    /// Its TCP port; `None` is [`MQTT_PORT`], or [`MQTTS_PORT`] with `tls`.
    #[serde(default)]
    #[schemars(
        range(min = 1, max = 65535),
        description = "The broker's TCP port; unset is 1883, or 8883 with tls"
    )]
    pub port: Option<i64>,
    /// Connect over TLS.
    #[serde(default)]
    #[schemars(description = "Connect over TLS, checking the broker's certificate")]
    pub tls: bool,
    /// A CA certificate file (PEM); `None` uses the public web roots.
    #[serde(default)]
    #[schemars(
        description = "A CA certificate file (PEM) to check the broker against; unset uses the public web roots"
    )]
    pub tls_ca: Option<String>,
    /// The user to sign in as.
    #[serde(default)]
    #[schemars(
        length(min = 1),
        description = "The user to sign in as; unset is anonymous"
    )]
    pub username: Option<String>,
    /// The environment variable holding the password.
    #[serde(default)]
    #[schemars(
        regex(pattern = r"^[A-Za-z_][A-Za-z0-9_]*$"),
        description = "The environment variable holding the password (never the password itself)"
    )]
    pub password_env: Option<String>,
    /// The client id and first topic level.
    #[serde(default = "default_client_id")]
    #[schemars(
        regex(pattern = "^[A-Za-z0-9_-]+$"),
        description = "MQTT client id and first topic level; give each rasl on one broker its own"
    )]
    pub client_id: String,
}

impl MqttBrokerSettings {
    /// Check the settings as Python's model does, and give the connection they describe,
    /// with `port` resolved. Reads no environment variable.
    ///
    /// # Errors
    /// [`NodeConfigError`] naming the setting: an empty `broker` or `username`, a `port`
    /// outside 1..65535, a `password_env` that is not a variable name or comes without
    /// `username` (MQTT sends no password without a user), a `tls_ca` without `tls` (it
    /// would be unused and the connection plain), or a `client_id` that is not one topic
    /// level.
    pub fn broker_config(&self) -> Result<BrokerConfig, NodeConfigError> {
        if self.broker.is_empty() {
            return Err(NodeConfigError::field(
                "broker",
                "String should have at least 1 character",
            ));
        }
        if let Some(port) = self.port {
            check_range("port", port, 1, 65535)?;
        }
        if self.username.as_deref() == Some("") {
            return Err(NodeConfigError::field(
                "username",
                "String should have at least 1 character",
            ));
        }
        if let Some(name) = &self.password_env {
            if !is_env_name(name) {
                return Err(NodeConfigError::field(
                    "password_env",
                    "String should match pattern '^[A-Za-z_][A-Za-z0-9_]*$'",
                ));
            }
        }
        if !is_topic_segment(&self.client_id) {
            return Err(NodeConfigError::field(
                "client_id",
                format!("String should match pattern '{TOPIC_SEGMENT_PATTERN}'"),
            ));
        }
        if self.password_env.is_some() && self.username.is_none() {
            return Err(value_error(
                "password_env",
                "password_env needs username: MQTT sends no password without a user",
            ));
        }
        if self.tls_ca.is_some() && !self.tls {
            return Err(value_error(
                "tls_ca",
                "tls_ca needs tls on: without it the connection is plain and the CA unused",
            ));
        }
        let default_port = if self.tls { MQTTS_PORT } else { MQTT_PORT };
        Ok(BrokerConfig {
            host: self.broker.clone(),
            port: self.port.map_or(default_port, |p| p as u16),
            tls: self.tls,
            tls_ca: self.tls_ca.clone(),
            username: self.username.clone(),
            password_env: self.password_env.clone(),
            client_id: self.client_id.clone(),
        })
    }
}

/// Every load-time warning about broker settings, for a node type's plan check:
/// [`client_id_conflicts`], and `rasl/mqtt-cleartext-password` on a node that sends a
/// password with `tls` off, where anyone on the path can read it.
///
/// `configs` is every broker-using node of the plan, whatever its type, with its connection;
/// warnings are made only on `node_ids`.
pub fn broker_warnings(configs: &[(&str, BrokerConfig)], node_ids: &[&str]) -> Vec<PlanWarning> {
    let mut warnings = client_id_conflicts(configs, node_ids);
    for (node_id, config) in configs {
        if !node_ids.contains(node_id) {
            continue;
        }
        if let (Some(variable), false) = (&config.password_env, config.tls) {
            warnings.push(PlanWarning {
                node_id: (*node_id).to_string(),
                code: "rasl/mqtt-cleartext-password".into(),
                message: format!(
                    "'{node_id}' sends the password from {variable} to {}:{} without tls, so anyone on the network path can read it; turn tls on",
                    config.host, config.port
                ),
            });
        }
    }
    warnings
}

/// Warnings for nodes that would fight over one client id: two connections with one
/// `client_id` on one broker (host and port) push each other off in turn, so two nodes whose
/// configs share host, port and client id but differ otherwise (a user, TLS) each get a
/// `rasl/mqtt-client-id` warning on their line.
pub fn client_id_conflicts(
    configs: &[(&str, BrokerConfig)],
    node_ids: &[&str],
) -> Vec<PlanWarning> {
    let mut warnings = Vec::new();
    for (node_id, mine) in configs {
        if !node_ids.contains(node_id) {
            continue;
        }
        let others: Vec<String> = configs
            .iter()
            .filter(|(other_id, other)| {
                other_id != node_id
                    && (&other.host, other.port, &other.client_id)
                        == (&mine.host, mine.port, &mine.client_id)
                    && other != mine
            })
            .map(|(other_id, _)| format!("'{other_id}'"))
            .collect();
        if !others.is_empty() {
            warnings.push(PlanWarning {
                node_id: (*node_id).to_string(),
                code: "rasl/mqtt-client-id".into(),
                message: format!(
                    "'{node_id}' and {} use client id '{}' on {}:{} with different broker settings, so their connections push each other off; give them the same settings or each its own client_id",
                    others.join(", "),
                    mine.client_id,
                    mine.host,
                    mine.port
                ),
            });
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(value: serde_json::Value) -> Result<BrokerConfig, NodeConfigError> {
        let s: MqttBrokerSettings =
            serde_json::from_value(value).map_err(|e| NodeConfigError::node(e.to_string()))?;
        s.broker_config()
    }

    pub(crate) fn config(host: &str) -> BrokerConfig {
        settings(serde_json::json!({"broker": host})).unwrap()
    }

    #[test]
    fn test_the_port_follows_tls_when_unset() {
        assert_eq!(config("b").port, MQTT_PORT);
        let tls = settings(serde_json::json!({"broker": "b", "tls": true})).unwrap();
        assert_eq!(tls.port, MQTTS_PORT);
        let set = settings(serde_json::json!({"broker": "b", "tls": true, "port": 1})).unwrap();
        assert_eq!(set.port, 1);
        assert_eq!(config("b").client_id, "rasl");
    }

    #[test]
    fn test_a_password_needs_a_user() {
        let e = settings(serde_json::json!({"broker": "b", "password_env": "P"})).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("password_env"));
        assert!(e.message.contains("needs username"), "{e}");
    }

    #[test]
    fn test_password_env_takes_a_variable_name_only() {
        let e = settings(
            serde_json::json!({"broker": "b", "username": "u", "password_env": "not a name"}),
        )
        .unwrap_err();
        assert_eq!(e.field.as_deref(), Some("password_env"));
    }

    #[test]
    fn test_settings_out_of_range_are_refused() {
        for (value, field) in [
            (serde_json::json!({"broker": ""}), "broker"),
            (serde_json::json!({"broker": "b", "port": 0}), "port"),
            (serde_json::json!({"broker": "b", "port": 65536}), "port"),
            (
                serde_json::json!({"broker": "b", "username": ""}),
                "username",
            ),
            (
                serde_json::json!({"broker": "b", "client_id": "a/b"}),
                "client_id",
            ),
            (
                serde_json::json!({"broker": "b", "client_id": "a+"}),
                "client_id",
            ),
        ] {
            let e = settings(value.clone()).unwrap_err();
            assert_eq!(e.field.as_deref(), Some(field), "{value}: {e}");
        }
    }

    #[test]
    fn test_the_password_is_read_from_the_environment_when_asked() {
        let variable = "RASL_TEST_MQTT_PASSWORD_SETTINGS";
        let c =
            settings(serde_json::json!({"broker": "b", "username": "u", "password_env": variable}))
                .unwrap();
        // Building the config reads nothing; asking does
        let e = c.password().unwrap_err();
        assert!(e.0.contains(variable), "{e}");
        assert_eq!(config("b").password(), Ok(None));
        // The variable is this test's own: no other test reads or writes it.
        std::env::set_var(variable, "secret");
        assert_eq!(c.password(), Ok(Some("secret".into())));
        std::env::remove_var(variable);
        assert!(!format!("{} {:?}", c.describe(), c.key_params()).contains("secret"));
    }

    #[test]
    fn test_a_ca_file_without_tls_is_refused() {
        let e = settings(serde_json::json!({"broker": "b", "tls_ca": "/ca.pem"})).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("tls_ca"));
        assert!(
            settings(serde_json::json!({"broker": "b", "tls": true, "tls_ca": "/ca.pem"})).is_ok()
        );
    }

    #[test]
    fn test_status_topic_is_under_the_client_id() {
        assert_eq!(config("b").status_topic(), "rasl/status");
    }

    #[test]
    fn test_every_broker_setting_is_part_of_the_key() {
        let base = settings(serde_json::json!({"broker": "b", "username": "u"})).unwrap();
        let variants = [
            BrokerConfig {
                host: "c".into(),
                ..base.clone()
            },
            BrokerConfig {
                port: 2,
                ..base.clone()
            },
            BrokerConfig {
                tls: true,
                ..base.clone()
            },
            BrokerConfig {
                tls_ca: Some("x".into()),
                ..base.clone()
            },
            BrokerConfig {
                username: None,
                ..base.clone()
            },
            BrokerConfig {
                password_env: Some("P".into()),
                ..base.clone()
            },
            BrokerConfig {
                client_id: "other".into(),
                ..base.clone()
            },
        ];
        for variant in variants {
            assert_ne!(variant.key_params(), base.key_params(), "{variant:?}");
        }
        assert_eq!(base.clone().key_params(), base.key_params());
    }

    #[test]
    fn test_a_password_sent_without_tls_is_warned() {
        let plain =
            settings(serde_json::json!({"broker": "b", "username": "u", "password_env": "P"}))
                .unwrap();
        let tls = BrokerConfig {
            tls: true,
            ..plain.clone()
        };
        let configs = [("a", plain), ("t", tls)];
        let warnings = broker_warnings(&configs, &["a", "t"]);
        let codes: Vec<(&str, &str)> = warnings
            .iter()
            .map(|w| (w.node_id.as_str(), w.code.as_str()))
            .collect();
        assert!(
            codes.contains(&("a", "rasl/mqtt-cleartext-password")),
            "{warnings:?}"
        );
        assert!(!codes.contains(&("t", "rasl/mqtt-cleartext-password")));
        assert!(warnings.iter().all(|w| !w.message.contains("secret")));
    }

    #[test]
    fn test_nodes_with_one_client_id_and_different_settings_are_warned() {
        let a = config("b");
        let same = config("b");
        let user = BrokerConfig {
            username: Some("u".into()),
            ..config("b")
        };
        let elsewhere = config("other");
        let configs = [
            ("a", a),
            ("same", same),
            ("user", user),
            ("elsewhere", elsewhere),
        ];
        let warnings = client_id_conflicts(&configs, &["a", "same", "user", "elsewhere"]);
        let warned: Vec<&str> = warnings.iter().map(|w| w.node_id.as_str()).collect();
        assert_eq!(warned, ["a", "same", "user"]);
        assert!(warnings.iter().all(|w| w.code == "rasl/mqtt-client-id"));
        assert!(
            warnings[2].message.contains("'a', 'same'"),
            "{}",
            warnings[2].message
        );
        // Only the nodes asked about are warned
        assert_eq!(client_id_conflicts(&configs, &["user"]).len(), 1);
    }
}
