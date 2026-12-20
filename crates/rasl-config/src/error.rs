//! Config errors placed where they are written. The error half of Python's `rasl.config.document`
//! (`ConfigError`, `config_error`, `config_warning`) and knobly's `format_diagnostic`.

use std::fmt;

use rasl_graph::errors::ConnectError;

use crate::tree::{Diagnostic, Directive, Origin, Place, Rendered, Severity, Value};

/// A problem in a config, placed where it was written (Python's `ConfigError`).
///
/// Its `Display` is Python's `str(error)`: every diagnostic with its source line and carets,
/// or `Line <n>: <message>` / `<message>` for an error made without diagnostics. Its fields
/// are a [`ConfigErrorDetails`], read through `Deref`; boxed, so a `Result` carrying one
/// stays small.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigError(Box<ConfigErrorDetails>);

/// What a [`ConfigError`] says.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigErrorDetails {
    /// Description of the first problem.
    pub message: String,
    /// Line of the first problem (1-based), or 0 when it has no place.
    pub line: usize,
    /// Column of the first problem (0-based), or `None`.
    pub column: Option<usize>,
    /// Every problem. Empty when the error was made without a place.
    pub diagnostics: Vec<Diagnostic>,
    /// Every file the load read, the broken ones included (what a watcher must watch to see
    /// the fix). Empty when the error was made without a place.
    pub documents: Vec<String>,
    /// For a connection the graph refuses (code `rasl/connect`), the graph's error: the
    /// problem and both ends, ports and slices included. `None` for every other error.
    pub connection: Option<ConnectError>,
    formatted: String,
}

impl ConfigError {
    /// An error with no diagnostics: `Line <line>: <message>`, or the message alone for line 0.
    pub fn new(message: impl Into<String>, line: usize, column: Option<usize>) -> Self {
        let message = message.into();
        let formatted = if line > 0 {
            format!("Line {line}: {message}")
        } else {
            message.clone()
        };
        Self(Box::new(ConfigErrorDetails {
            message,
            line,
            column,
            diagnostics: Vec::new(),
            documents: Vec::new(),
            connection: None,
            formatted,
        }))
    }

    /// One error for all of `diagnostics` (never empty), printed with source lines and carets.
    ///
    /// # Panics
    /// If `diagnostics` is empty.
    pub fn from_diagnostics(diagnostics: Vec<Diagnostic>, tree: &Rendered) -> Self {
        let first = diagnostics.first().expect("at least one diagnostic");
        let (line, column) = match first.place.span() {
            Some(span) => (span.start.line + 1, Some(span.start.column)),
            None => (0, None),
        };
        let formatted = diagnostics
            .iter()
            .map(|d| format_diagnostic(d, Some(tree)))
            .collect::<Vec<_>>()
            .join("\n");
        Self(Box::new(ConfigErrorDetails {
            message: first.message.clone(),
            line,
            column,
            documents: tree.documents().iter().map(|d| d.path.clone()).collect(),
            diagnostics,
            connection: None,
            formatted,
        }))
    }

    /// Several errors as one, their diagnostics in order (Python's pattern of collecting
    /// problems and raising them together).
    ///
    /// # Panics
    /// If no error has a diagnostic.
    pub fn merged(errors: impl IntoIterator<Item = ConfigError>, tree: &Rendered) -> Self {
        let diagnostics = errors.into_iter().flat_map(|e| e.0.diagnostics).collect();
        Self::from_diagnostics(diagnostics, tree)
    }

    /// The error, carrying the graph's refusal of a connection.
    pub fn with_connection(mut self, connection: ConnectError) -> Self {
        self.0.connection = Some(connection);
        self
    }

    /// The error as Python's `str(error)` prints it.
    pub fn formatted(&self) -> &str {
        &self.formatted
    }

    /// The rasl or knobly code of the first problem, if it has one.
    pub fn code(&self) -> Option<&str> {
        self.diagnostics.first().map(|d| d.code.as_str())
    }
}

impl std::ops::Deref for ConfigError {
    type Target = ConfigErrorDetails;

    fn deref(&self) -> &ConfigErrorDetails {
        &self.0
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.formatted)
    }
}

impl std::error::Error for ConfigError {}

/// A diagnostic as knobly prints it: `<place>: <code>: <message>`, then the source line and a
/// caret line under the span when the file is known, then one `  via <step>` line per step.
pub fn format_diagnostic(diagnostic: &Diagnostic, tree: Option<&Rendered>) -> String {
    let mut lines = vec![diagnostic.to_string()];
    if let (Place::File { path, span }, Some(tree)) = (&diagnostic.place, tree) {
        if let Some(text) = tree.document_text(path) {
            let (start, end) = (span.start, span.end);
            // A line ends at "\n" only ("\r\n" loses its "\r"), never at a lone "\r".
            let source_lines: Vec<&str> = text.split('\n').collect();
            if start.line < source_lines.len() {
                let mut line = source_lines[start.line];
                // Only a "\r" that a "\n" follows is part of the line end.
                if start.line < source_lines.len() - 1 {
                    line = line.strip_suffix('\r').unwrap_or(line);
                }
                let chars = line.chars().count();
                let width = if end.line == start.line {
                    end.column as isize - start.column as isize
                } else {
                    chars as isize - start.column as isize
                };
                // Tabs stay tabs so the caret lines up; every other character becomes a space.
                let pad: String = line
                    .chars()
                    .take(start.column)
                    .map(|c| if c == '\t' { '\t' } else { ' ' })
                    .collect();
                lines.push(line.to_string());
                lines.push(format!("{pad}{}", "^".repeat(width.max(1) as usize)));
            }
        }
    }
    lines.extend(diagnostic.via.iter().map(|step| format!("  via {step}")));
    lines.join("\n")
}

/// What a config error can be placed on: the whole config, a directive or a value.
pub trait Placed {
    /// The diagnostic for `message` placed here (knobly's `.error(message, code=...)`).
    fn diagnostic(&self, message: &str, code: &str) -> Diagnostic;
}

fn placed(origin: &Origin, message: &str, code: &str) -> Diagnostic {
    Diagnostic {
        code: code.to_string(),
        severity: Severity::Error,
        message: message.to_string(),
        place: origin.place.clone(),
        via: origin.via.clone(),
    }
}

impl Placed for Rendered {
    fn diagnostic(&self, message: &str, code: &str) -> Diagnostic {
        placed(self.origin(), message, code)
    }
}

impl Placed for Directive<'_> {
    fn diagnostic(&self, message: &str, code: &str) -> Diagnostic {
        placed(self.origin(), message, code)
    }
}

impl Placed for Value {
    /// A value given as an override is written in no file: the problem is placed on the
    /// `$name` that used it (`via[0]`) and the message names the variable.
    fn diagnostic(&self, message: &str, code: &str) -> Diagnostic {
        match (&self.origin.place, self.origin.via.split_first()) {
            (Place::Override { variable }, Some((first, rest))) => Diagnostic {
                code: code.to_string(),
                severity: Severity::Error,
                message: format!("{message} (override ${variable})"),
                place: first.place.clone(),
                via: rest.to_vec(),
            },
            _ => placed(&self.origin, message, code),
        }
    }
}

impl<T: Placed + ?Sized> Placed for &T {
    fn diagnostic(&self, message: &str, code: &str) -> Diagnostic {
        (**self).diagnostic(message, code)
    }
}

/// A [`ConfigError`] placed on `at`: a directive, a value or the whole config.
///
/// `code` is rasl's code for the problem, `rasl/<name>`.
pub fn config_error(at: &impl Placed, message: &str, code: &str, tree: &Rendered) -> ConfigError {
    ConfigError::from_diagnostics(vec![at.diagnostic(message, code)], tree)
}

/// Log a warning placed on `at`, in the form of the config's own warnings (`config.warning`);
/// loading goes on. Returns the text logged.
pub fn config_warning(at: &impl Placed, message: &str, code: &str, tree: &Rendered) -> String {
    let mut diagnostic = at.diagnostic(message, code);
    diagnostic.severity = Severity::Warning;
    let detail = format_diagnostic(&diagnostic, Some(tree));
    tracing::warn!(target: "config.warning", detail = %detail, "config.warning");
    detail
}

/// Raise knobly's errors in a freshly loaded tree as one [`ConfigError`], and log its warnings
/// (Python's `_render`).
///
/// # Errors
/// Every error diagnostic, as one [`ConfigError`].
pub fn check_rendered(tree: Rendered) -> Result<Rendered, ConfigError> {
    let errors: Vec<Diagnostic> = tree
        .diagnostics()
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .cloned()
        .collect();
    if !errors.is_empty() {
        return Err(ConfigError::from_diagnostics(errors, &tree));
    }
    for warning in tree.diagnostics() {
        let detail = format_diagnostic(warning, Some(&tree));
        tracing::warn!(target: "config.warning", detail = %detail, "config.warning");
    }
    Ok(tree)
}
