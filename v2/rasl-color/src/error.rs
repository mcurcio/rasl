//! The one error type of rasl-color.

use std::fmt;

/// What went wrong, with Python's message text (config diagnostics show it).
///
/// `Value` is where Python raises `ValueError`, `Type` where it raises `TypeError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColorError {
    /// A bad value or shape (Python's `ValueError`).
    Value(String),
    /// A model or type that cannot be used here (Python's `TypeError`).
    Type(String),
}

impl ColorError {
    pub(crate) fn value(message: impl Into<String>) -> Self {
        Self::Value(message.into())
    }

    pub(crate) fn type_error(message: impl Into<String>) -> Self {
        Self::Type(message.into())
    }

    /// The message, as Python's exception would print it.
    pub fn message(&self) -> &str {
        match self {
            Self::Value(m) | Self::Type(m) => m,
        }
    }
}

impl fmt::Display for ColorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for ColorError {}

/// A shape as Python's `repr` of a tuple writes it: `(2, 4)`, `(3,)`.
pub(crate) fn shape_repr(shape: &[usize]) -> String {
    match shape {
        [one] => format!("({one},)"),
        _ => format!(
            "({})",
            shape
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}
