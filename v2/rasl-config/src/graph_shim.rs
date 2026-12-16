//! The connect errors of `rasl_graph::errors` (stream S4), as S4 described them, until S4's
//! branch lands; then this module becomes a re-export of `rasl_graph::errors` and nothing
//! else in the crate changes.

use rasl_graph::Slice;

/// What is wrong with a connection (Python's `ConnectProblem`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConnectProblem {
    /// A node the line names does not exist.
    UnknownNode,
    /// A port the line names does not exist.
    UnknownPort,
    /// The line's reference does not read.
    BadReference,
    /// A slice runs past the port.
    SliceRange,
}

/// Which Python exception family an error is (`ConnectKeyError`, `ConnectValueError`,
/// `ConnectTypeError`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorClass {
    /// `ValueError`.
    Value,
    /// `TypeError`.
    Type,
    /// `KeyError`.
    Key,
}

/// One end of a connection.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Endpoint {
    /// The node.
    pub node: String,
    /// The port, when known.
    pub port: Option<String>,
    /// The rows, when the line gives a slice.
    pub slice: Option<Slice>,
}

impl Endpoint {
    /// An endpoint naming a node only.
    pub fn node(node: impl Into<String>) -> Self {
        Self {
            node: node.into(),
            ..Self::default()
        }
    }

    /// An endpoint naming a node, a port and rows.
    pub fn new(node: impl Into<String>, port: Option<String>, slice: Option<Slice>) -> Self {
        Self {
            node: node.into(),
            port,
            slice,
        }
    }
}

/// A connection refused (Python's `ConnectError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectError {
    /// What is wrong.
    pub problem: ConnectProblem,
    /// The Python exception family.
    pub class: ErrorClass,
    /// For people.
    pub message: String,
    /// The source end.
    pub source: Endpoint,
    /// The target end.
    pub target: Endpoint,
}

impl ConnectError {
    /// An error from its parts.
    pub fn new(
        problem: ConnectProblem,
        class: ErrorClass,
        message: impl Into<String>,
        source: Endpoint,
        target: Endpoint,
    ) -> Self {
        Self {
            problem,
            class,
            message: message.into(),
            source,
            target,
        }
    }
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConnectError {}
