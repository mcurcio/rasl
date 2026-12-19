//! The broker connection: rasl has one, set by its environment. A port of
//! `rasl/devices/mqtt/settings.py` (mcurcio/rasl PR 26), with the per-node broker settings
//! replaced by environment variables (design call 2026-12-18, bead rasl-5fe).
//!
//! The deployment hands rasl these variables; no config file names a broker or a password.
//!
//! | Variable | Default | What |
//! |---|---|---|
//! | `MQTT_HOST` | required | The broker's host name or IP address. |
//! | `MQTT_PORT` | `8883` with TLS, else `1883` | Its TCP port, 1 to 65535. |
//! | `MQTT_TLS` | `false` | `true` or `false`: connect over TLS, checking the broker's certificate. |
//! | `MQTT_TLS_CA` | unset | A CA certificate file (PEM) to check it against, in place of the public web roots. Needs `MQTT_TLS=true`. |
//! | `MQTT_USERNAME`, `MQTT_PASSWORD` | unset | The login; both or neither. |
//! | `MQTT_CLIENT_ID` | `rasl` | The client id, and the first level of every topic rasl publishes: one topic level. |
//!
//! A variable set to the empty string counts as unset. [`BrokerConfig::from_env`] reads them
//! when a config with an MQTT node loads, and the session opens with what that read; the
//! session's key is the whole config, so a reload never changes it (a changed variable
//! needs a restart of rasl).

use std::fmt;

use rasl_graph::PlanWarning;

/// The broker's host name or IP address. Required.
pub const MQTT_HOST: &str = "MQTT_HOST";
/// The broker's TCP port.
pub const MQTT_PORT: &str = "MQTT_PORT";
/// `true` or `false`: connect over TLS.
pub const MQTT_TLS: &str = "MQTT_TLS";
/// A CA certificate file (PEM) for TLS.
pub const MQTT_TLS_CA: &str = "MQTT_TLS_CA";
/// The user to sign in as.
pub const MQTT_USERNAME: &str = "MQTT_USERNAME";
/// The user's password.
pub const MQTT_PASSWORD: &str = "MQTT_PASSWORD";
/// The client id and first topic level.
pub const MQTT_CLIENT_ID: &str = "MQTT_CLIENT_ID";

/// The broker port when TLS is off and `MQTT_PORT` is unset.
pub const PLAIN_PORT: u16 = 1883;

/// The broker port when TLS is on and `MQTT_PORT` is unset.
pub const TLS_PORT: u16 = 8883;

/// The client id when `MQTT_CLIENT_ID` is unset.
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

/// The broker connection cannot be set up as the environment gives it: a variable is
/// missing or holds a value it cannot (named in the message), or the CA file cannot be
/// read. A config error, not a broker outage.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct MqttConfigError(pub String);

/// A password, never shown: its `Debug` prints `***`.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Password(String);

impl Password {
    /// The password, to hand to the MQTT client.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// The user rasl signs in as, with its password (MQTT sends no password without a user).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Login {
    /// `MQTT_USERNAME`.
    pub username: String,
    /// `MQTT_PASSWORD`.
    pub password: Password,
}

/// TLS: the broker's certificate is checked against `ca`, or the public web roots.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Tls {
    /// `MQTT_TLS_CA`: a CA certificate file (PEM); `None` uses the public web roots.
    pub ca: Option<String>,
}

/// rasl's one broker connection, as the environment sets it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BrokerConfig {
    /// The broker's host name or IP address (TLS checks the certificate against it).
    pub host: String,
    /// Its TCP port.
    pub port: u16,
    /// TLS, or `None` for a plain connection.
    pub tls: Option<Tls>,
    /// The login, or `None` to sign in anonymously.
    pub login: Option<Login>,
    /// The MQTT client id, and the first level of every topic rasl publishes.
    pub client_id: String,
}

impl BrokerConfig {
    /// The connection the process environment sets ([`BrokerConfig::from_vars`]).
    ///
    /// # Errors
    /// As [`BrokerConfig::from_vars`].
    pub fn from_env() -> Result<Self, MqttConfigError> {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    /// The connection the variables `var` gives set (see the module for each). An empty
    /// value counts as unset.
    ///
    /// # Errors
    /// [`MqttConfigError`] naming the variable: `MQTT_HOST` unset, an `MQTT_PORT` that is not
    /// 1 to 65535, an `MQTT_TLS` other than `true` or `false`, `MQTT_TLS_CA` without TLS, only
    /// one of `MQTT_USERNAME` and `MQTT_PASSWORD`, or an `MQTT_CLIENT_ID` that is not one topic
    /// level.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, MqttConfigError> {
        let get = |name: &str| var(name).filter(|v| !v.is_empty());
        let host = get(MQTT_HOST).ok_or_else(|| {
            MqttConfigError(format!(
                "{MQTT_HOST} is not set: HassLight and HassBinarySensor connect to the MQTT broker it names"
            ))
        })?;
        let tls = match get(MQTT_TLS).as_deref() {
            None | Some("false") => false,
            Some("true") => true,
            Some(other) => {
                return Err(MqttConfigError(format!(
                    "{MQTT_TLS} is '{other}': it must be true or false"
                )))
            }
        };
        let port = match get(MQTT_PORT) {
            None if tls => TLS_PORT,
            None => PLAIN_PORT,
            Some(port) => port.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(|| {
                MqttConfigError(format!("{MQTT_PORT} is '{port}': it must be 1 to 65535"))
            })?,
        };
        let ca = get(MQTT_TLS_CA);
        if ca.is_some() && !tls {
            return Err(MqttConfigError(format!(
                "{MQTT_TLS_CA} needs {MQTT_TLS}=true: without it the connection is plain and the CA unused"
            )));
        }
        let login = match (get(MQTT_USERNAME), get(MQTT_PASSWORD)) {
            (Some(username), Some(password)) => Some(Login {
                username,
                password: Password(password),
            }),
            (None, None) => None,
            (Some(_), None) => {
                return Err(MqttConfigError(format!(
                    "{MQTT_USERNAME} is set but {MQTT_PASSWORD} is not: set both or neither"
                )))
            }
            (None, Some(_)) => {
                return Err(MqttConfigError(format!(
                    "{MQTT_PASSWORD} is set but {MQTT_USERNAME} is not: MQTT sends no password without a user"
                )))
            }
        };
        let client_id = get(MQTT_CLIENT_ID).unwrap_or_else(|| DEFAULT_CLIENT_ID.into());
        if !is_topic_segment(&client_id) {
            return Err(MqttConfigError(format!(
                "{MQTT_CLIENT_ID} is '{client_id}': it must be one topic level (letters, digits, _ and -)"
            )));
        }
        Ok(Self {
            host,
            port,
            tls: tls.then_some(Tls { ca }),
            login,
            client_id,
        })
    }

    /// `<client_id>/status`: `online` while the session is connected, else `offline`
    /// (retained; see [`super::session`]).
    pub fn status_topic(&self) -> String {
        format!("{}/status", self.client_id)
    }

    /// Every field, as text: the session's resource key ([`super::session_key`]). Whether
    /// there is a password, never the password. A field added to `BrokerConfig` fails to
    /// compile here until it is part of the key.
    pub fn key_params(&self) -> Vec<String> {
        let Self {
            host,
            port,
            tls,
            login,
            client_id,
        } = self;
        vec![
            host.clone(),
            port.to_string(),
            format!("{tls:?}"),
            format!("{:?}", login.as_ref().map(|l| &l.username)),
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
            if c.tls.is_some() { "on" } else { "off" }
        )?;
        match &c.login {
            Some(login) => write!(f, "user '{}')", login.username),
            None => f.write_str("anonymous)"),
        }
    }
}

/// `rasl/mqtt-cleartext-password` on `node_id` when `config` sends a password without TLS,
/// where anyone on the network path can read it.
pub fn cleartext_password_warning(config: &BrokerConfig, node_id: &str) -> Option<PlanWarning> {
    (config.login.is_some() && config.tls.is_none()).then(|| PlanWarning {
        node_id: node_id.to_string(),
        code: "rasl/mqtt-cleartext-password".into(),
        message: format!(
            "rasl sends {MQTT_PASSWORD} to {}:{} without TLS, so anyone on the network path can read it; set {MQTT_TLS}=true",
            config.host, config.port
        ),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;

    use super::*;

    fn from(vars: &[(&str, &str)]) -> Result<BrokerConfig, MqttConfigError> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        BrokerConfig::from_vars(|name| vars.get(name).cloned())
    }

    /// The broker every node test runs with: `MQTT_HOST` set, nothing else. Sets the
    /// process environment once; every test in this binary that loads an MQTT node calls it
    /// first, and none sets anything else.
    pub(crate) fn test_env() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| std::env::set_var(MQTT_HOST, "mqtt.example.lan"));
    }

    #[test]
    fn test_only_the_host_is_required() {
        let c = from(&[(MQTT_HOST, "mqtt.lan")]).unwrap();
        assert_eq!(
            c,
            BrokerConfig {
                host: "mqtt.lan".into(),
                port: PLAIN_PORT,
                tls: None,
                login: None,
                client_id: "rasl".into(),
            }
        );
        let e = from(&[]).unwrap_err();
        assert!(e.0.starts_with("MQTT_HOST is not set"), "{e}");
        // Empty counts as unset
        assert_eq!(from(&[(MQTT_HOST, "")]).unwrap_err(), e);
        assert_eq!(
            from(&[(MQTT_HOST, "h"), (MQTT_PORT, "")]).unwrap().port,
            1883
        );
    }

    #[test]
    fn test_the_port_follows_tls_when_unset() {
        let tls = from(&[(MQTT_HOST, "h"), (MQTT_TLS, "true")]).unwrap();
        assert_eq!((tls.port, tls.tls), (TLS_PORT, Some(Tls { ca: None })));
        let set = from(&[(MQTT_HOST, "h"), (MQTT_TLS, "true"), (MQTT_PORT, "1")]).unwrap();
        assert_eq!(set.port, 1);
        let plain = from(&[(MQTT_HOST, "h"), (MQTT_TLS, "false")]).unwrap();
        assert_eq!((plain.port, plain.tls), (PLAIN_PORT, None));
    }

    #[test]
    fn test_values_out_of_range_are_refused_naming_the_variable() {
        for (vars, variable) in [
            (vec![(MQTT_PORT, "0")], MQTT_PORT),
            (vec![(MQTT_PORT, "65536")], MQTT_PORT),
            (vec![(MQTT_PORT, "x")], MQTT_PORT),
            (vec![(MQTT_TLS, "yes")], MQTT_TLS),
            (vec![(MQTT_TLS, "TRUE")], MQTT_TLS),
            (vec![(MQTT_TLS_CA, "/ca.pem")], MQTT_TLS_CA),
            (vec![(MQTT_USERNAME, "u")], MQTT_USERNAME),
            (vec![(MQTT_PASSWORD, "p")], MQTT_PASSWORD),
            (vec![(MQTT_CLIENT_ID, "a/b")], MQTT_CLIENT_ID),
            (vec![(MQTT_CLIENT_ID, "a+")], MQTT_CLIENT_ID),
        ] {
            let mut vars = vars.clone();
            vars.push((MQTT_HOST, "h"));
            let e = from(&vars).unwrap_err();
            assert!(e.0.starts_with(variable), "{vars:?}: {e}");
        }
    }

    #[test]
    fn test_a_login_and_a_ca_are_read() {
        let c = from(&[
            (MQTT_HOST, "h"),
            (MQTT_TLS, "true"),
            (MQTT_TLS_CA, "/ca.pem"),
            (MQTT_USERNAME, "u"),
            (MQTT_PASSWORD, "secret"),
            (MQTT_CLIENT_ID, "rasl-2"),
        ])
        .unwrap();
        assert_eq!(
            c.tls,
            Some(Tls {
                ca: Some("/ca.pem".into())
            })
        );
        let login = c.login.as_ref().unwrap();
        assert_eq!(
            (login.username.as_str(), login.password.expose()),
            ("u", "secret")
        );
        assert_eq!(c.status_topic(), "rasl-2/status");
        // The password is never shown
        let shown = format!("{} {:?} {c:?}", c.describe(), c.key_params());
        assert!(!shown.contains("secret"), "{shown}");
    }

    #[test]
    fn test_every_setting_is_part_of_the_key() {
        let base = from(&[(MQTT_HOST, "h"), (MQTT_USERNAME, "u"), (MQTT_PASSWORD, "p")]).unwrap();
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
                tls: Some(Tls { ca: None }),
                ..base.clone()
            },
            BrokerConfig {
                tls: Some(Tls {
                    ca: Some("x".into()),
                }),
                ..base.clone()
            },
            BrokerConfig {
                login: None,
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
        let plain = from(&[
            (MQTT_HOST, "h"),
            (MQTT_USERNAME, "u"),
            (MQTT_PASSWORD, "secret"),
        ])
        .unwrap();
        let warning = cleartext_password_warning(&plain, "a").unwrap();
        assert_eq!(
            (warning.node_id.as_str(), warning.code.as_str()),
            ("a", "rasl/mqtt-cleartext-password")
        );
        assert!(!warning.message.contains("secret"));
        let tls = BrokerConfig {
            tls: Some(Tls { ca: None }),
            ..plain.clone()
        };
        assert_eq!(cleartext_password_warning(&tls, "a"), None);
        let anonymous = BrokerConfig {
            login: None,
            ..plain
        };
        assert_eq!(cleartext_password_warning(&anonymous, "a"), None);
    }
}
