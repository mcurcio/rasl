//! The config's top-level settings blocks, beside `graph`: `ui` and `runtime`. A port of
//! Python's `rasl.config.settings`.
//!
//! Each block is optional, and only its first occurrence counts. A bad value is a
//! [`ConfigError`] placed on its line (`rasl/settings`).

use crate::document::{arg_texts, children};
use crate::error::{config_error, ConfigError};
use crate::py::repr;
use crate::tree::{Directive, Rendered};

/// Where the web UI and API listen by default.
pub const DEFAULT_UI_HOST: &str = "127.0.0.1";
/// The web UI and API's default TCP port.
pub const DEFAULT_UI_PORT: u16 = 8080;
/// Failed pulls in a row after which a node is disabled, by default.
pub const DEFAULT_MAX_CONSECUTIVE_ERRORS: u64 = 10;

/// Where the web UI and API listen, from the `ui` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiSettings {
    /// Whether the config has a `ui` block (the server then starts even without `--api-port`).
    pub enabled: bool,
    /// The address to listen on.
    pub host: String,
    /// The TCP port, 1 to 65535.
    pub port: u16,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            host: DEFAULT_UI_HOST.into(),
            port: DEFAULT_UI_PORT,
        }
    }
}

/// How the runtime treats failing nodes, from the `runtime` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeSettings {
    /// A node whose pull fails this many times in a row is disabled; 0 means never.
    pub max_consecutive_errors: u64,
    /// Check frame lifetimes (slower; for debugging nodes).
    pub debug_frames: bool,
}

impl Default for RuntimeSettings {
    fn default() -> Self {
        Self {
            max_consecutive_errors: DEFAULT_MAX_CONSECUTIVE_ERRORS,
            debug_frames: false,
        }
    }
}

fn single_value(child: &Directive<'_>, tree: &Rendered) -> Result<String, ConfigError> {
    let mut values = arg_texts(child);
    if values.len() != 1 || child.block().is_some() {
        return Err(config_error(
            child,
            &format!("'{}' takes exactly one value", child.name()),
            "rasl/settings",
            tree,
        ));
    }
    Ok(values.remove(0))
}

fn integer(
    child: &Directive<'_>,
    tree: &Rendered,
    low: u64,
    high: Option<u64>,
) -> Result<u64, ConfigError> {
    let text = single_value(child, tree)?;
    let digits = text.trim();
    let value = digits
        .strip_prefix('+')
        .unwrap_or(digits)
        .replace('_', "")
        .parse::<u64>()
        .ok()
        .filter(|v| *v >= low && high.is_none_or(|h| *v <= h));
    value.ok_or_else(|| {
        let bound = match high {
            Some(high) => format!("from {low} to {high}"),
            None => format!("{low} or more"),
        };
        config_error(
            child,
            &format!(
                "'{}' must be a whole number {bound}, got {}",
                child.name(),
                repr(&text)
            ),
            "rasl/settings",
            tree,
        )
    })
}

fn boolean(child: &Directive<'_>, tree: &Rendered) -> Result<bool, ConfigError> {
    let text = single_value(child, tree)?;
    match text.as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(config_error(
            child,
            &format!(
                "'{}' must be true or false, got {}",
                child.name(),
                repr(&text)
            ),
            "rasl/settings",
            tree,
        )),
    }
}

/// Read the `ui` block. Settings other than `host` and `port` are ignored.
///
/// # Errors
/// If `host` or `port` does not have exactly one valid value.
pub fn ui_settings(tree: &Rendered) -> Result<UiSettings, ConfigError> {
    let Some(block) = tree.block().directives("ui").next() else {
        return Ok(UiSettings::default());
    };
    let mut settings = UiSettings {
        enabled: true,
        ..UiSettings::default()
    };
    for child in children(&block, None) {
        match child.name() {
            "host" => settings.host = single_value(&child, tree)?,
            "port" => settings.port = integer(&child, tree, 1, Some(65535))? as u16,
            _ => {}
        }
    }
    Ok(settings)
}

/// Read the `runtime` block.
///
/// # Errors
/// If a setting is unknown or its value is not valid.
pub fn runtime_settings(tree: &Rendered) -> Result<RuntimeSettings, ConfigError> {
    let Some(block) = tree.block().directives("runtime").next() else {
        return Ok(RuntimeSettings::default());
    };
    let mut settings = RuntimeSettings::default();
    for child in children(&block, None) {
        match child.name() {
            "max_consecutive_errors" => settings.max_consecutive_errors = integer(&child, tree, 0, None)?,
            "debug_frames" => settings.debug_frames = boolean(&child, tree)?,
            other => {
                return Err(config_error(
                    &child,
                    &format!(
                        "Unknown runtime setting '{other}' (known: max_consecutive_errors, debug_frames)"
                    ),
                    "rasl/settings",
                    tree,
                ))
            }
        }
    }
    Ok(settings)
}
