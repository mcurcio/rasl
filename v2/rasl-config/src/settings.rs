//! The config's top-level settings blocks, beside `graph`: `ui` and `runtime`. A port of
//! Python's `rasl.config.settings`.
//!
//! Each block is optional, and only its first occurrence counts. A bad value is a
//! [`ConfigError`] placed on its line (`rasl/settings`).

use crate::document::{arg_texts, children};
use crate::error::{config_error, ConfigError};
use crate::py::repr;
use crate::tree::{Directive, Rendered};
use rasl_units::Duration;

/// Where the web UI and API listen by default.
pub const DEFAULT_UI_HOST: &str = "127.0.0.1";
/// The web UI and API's default TCP port.
pub const DEFAULT_UI_PORT: u16 = 8080;
/// The longest `transition`, in seconds (an hour): the runtime's own bound,
/// `rasl_runtime::MAX_TRANSITION_S`, which a test checks this matches.
pub const MAX_TRANSITION_S: f64 = 3600.0;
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

/// How the runtime treats failing nodes and reloads, from the `runtime` block.
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeSettings {
    /// A node whose pull fails this many times in a row is disabled; 0 means never.
    pub max_consecutive_errors: u64,
    /// Check frame lifetimes (slower; for debugging nodes).
    pub debug_frames: bool,
    /// How long a reload is shown over, written with a unit (`transition 500ms;`), for
    /// `rasl_runtime::PlanUpdate::transition`: a sink the reload keeps, whose input it
    /// changes, fades from its last frame to the new graph's output. 0s (the default)
    /// switches at once; at most [`MAX_TRANSITION_S`]. Python reads and checks it the same
    /// way, warns when it is not 0s, and applies every reload at once.
    pub transition: Duration,
}

impl Default for RuntimeSettings {
    fn default() -> Self {
        Self {
            max_consecutive_errors: DEFAULT_MAX_CONSECUTIVE_ERRORS,
            debug_frames: false,
            transition: Duration::from_seconds(0.0).expect("0 s"),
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

fn duration(
    child: &Directive<'_>,
    tree: &Rendered,
    at_most_seconds: f64,
) -> Result<Duration, ConfigError> {
    let text = single_value(child, tree)?;
    let fail = |message: String| config_error(child, &message, "rasl/settings", tree);
    let value =
        Duration::parse(text.as_str()).map_err(|e| fail(format!("'{}': {e}", child.name())))?;
    if value.seconds() > at_most_seconds {
        let at_most = Duration::from_seconds(at_most_seconds).expect("a bound is a duration");
        return Err(fail(format!(
            "'{}' must be at most {at_most}, got {}",
            child.name(),
            repr(&text)
        )));
    }
    Ok(value)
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
            "transition" => settings.transition = duration(&child, tree, MAX_TRANSITION_S)?,
            other => {
                return Err(config_error(
                    &child,
                    &format!(
                        "Unknown runtime setting '{other}' (known: max_consecutive_errors, debug_frames, transition)"
                    ),
                    "rasl/settings",
                    tree,
                ))
            }
        }
    }
    Ok(settings)
}

/// The changes between two loads that apply only when rasl next starts, each as
/// `changed <block> <setting>` (Python's `PlanUpdate.ignored`): every `ui` setting, and every
/// `runtime` setting but `transition`, which a reload applies. Pure.
pub fn needs_restart(
    (old_ui, old_runtime): (&UiSettings, &RuntimeSettings),
    (new_ui, new_runtime): (&UiSettings, &RuntimeSettings),
) -> Vec<String> {
    let mut ignored = Vec::new();
    let mut note = |changed: bool, what: &str| {
        if changed {
            ignored.push(format!("changed {what}"));
        }
    };
    note(old_ui.enabled != new_ui.enabled, "ui");
    note(old_ui.host != new_ui.host, "ui host");
    note(old_ui.port != new_ui.port, "ui port");
    note(
        old_runtime.max_consecutive_errors != new_runtime.max_consecutive_errors,
        "runtime max_consecutive_errors",
    );
    note(
        old_runtime.debug_frames != new_runtime.debug_frames,
        "runtime debug_frames",
    );
    ignored
}
