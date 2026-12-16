//! Why the graph refuses a connection or a plan, with the ports it is about. A port of
//! `graph/errors.py` and the error classes of `graph/builder.py` and `graph/counts.py`.
//!
//! [`GraphBuilder::connect`](crate::GraphBuilder::connect) and
//! [`GraphBuilder::build`](crate::GraphBuilder::build) return a [`ConnectError`] naming the
//! problem and both ends of the connection, so a caller such as the graph editor can mark the
//! edge and its ports, not only print the message. Messages are Python's text, because config
//! diagnostics show them.

use std::fmt;

use crate::edge::{Edge, Slice};

/// What is wrong with a connection (Python's `ConnectProblem`; the value is its string).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConnectProblem {
    /// A node it names does not exist.
    UnknownNode,
    /// A port it names does not exist on its node.
    UnknownPort,
    /// Its text is not a port reference, or not one the graph can build.
    BadReference,
    /// A port names a payload type nothing is registered under.
    UnregisteredType,
    /// A slice reaches past the end of its port.
    SliceRange,
    /// The target port does not accept what the source emits.
    Type,
    /// Fixed source rows and fixed target rows differ, or a count is unknown.
    Count,
    /// The same connection is already there.
    Duplicate,
    /// It writes rows of the target port an earlier connection writes.
    Overlap,
    /// A known width differs from what the target takes.
    Components,
    /// It slices, repeats or joins a source whose payload is not a matrix.
    NotSliceable,
    /// The values a port is supplied are not a multiple of what it declares.
    Multiple,
}

impl ConnectProblem {
    /// Python's value (`unknown-node`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnknownNode => "unknown-node",
            Self::UnknownPort => "unknown-port",
            Self::BadReference => "bad-reference",
            Self::UnregisteredType => "unregistered-type",
            Self::SliceRange => "slice-range",
            Self::Type => "type",
            Self::Count => "count",
            Self::Duplicate => "duplicate",
            Self::Overlap => "overlap",
            Self::Components => "components",
            Self::NotSliceable => "not-sliceable",
            Self::Multiple => "multiple",
        }
    }
}

impl fmt::Display for ConnectProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which Python built-in exception an error also is, so callers that branched on it can.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorClass {
    /// `ValueError`: a port, a slice, a count or an overlap.
    Value,
    /// `TypeError`: payload types that do not match.
    Type,
    /// `KeyError`: a node that does not exist.
    Key,
}

/// One end of a connection (Python's `Endpoint`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Endpoint {
    /// The node's id.
    pub node: String,
    /// The port's name; `None` when it was not resolved.
    pub port: Option<String>,
    /// The slice of the port the connection reads or writes; `None` for all of it.
    pub slice: Option<Slice>,
}

impl Endpoint {
    /// An end at a node's port.
    pub fn new(node: impl Into<String>, port: impl Into<String>, slice: Option<Slice>) -> Self {
        Self {
            node: node.into(),
            port: Some(port.into()),
            slice,
        }
    }

    /// The source end of an edge.
    pub fn source_of(edge: &Edge) -> Self {
        Self::new(&*edge.source, &*edge.source_port, edge.source_slice)
    }

    /// The target end of an edge.
    pub fn target_of(edge: &Edge) -> Self {
        Self::new(&*edge.target, &*edge.target_port, edge.target_slice)
    }
}

/// A connection the graph refuses (Python's `ConnectError` and its subclasses
/// `ConnectValueError`, `ConnectTypeError`, `ConnectKeyError`, `PortTypeError`,
/// `PortValuesError` and `PortCountError`). Its fields are a [`ConnectDetails`], read and
/// written through `Deref`; boxed, so a `Result` carrying one stays small.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectError(Box<ConnectDetails>);

/// What a [`ConnectError`] says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectDetails {
    /// What is wrong.
    pub problem: ConnectProblem,
    /// The Python exception class it also is.
    pub class: ErrorClass,
    /// Python's message.
    pub message: String,
    /// The end that is read.
    pub source: Endpoint,
    /// The end that is written.
    pub target: Endpoint,
    /// For `Duplicate` and `Overlap`, the source of the earlier connection into the port.
    pub other: Option<Endpoint>,
    /// For `Overlap`, the target rows this connection writes, `(start, end)`.
    pub rows: Option<(usize, Option<usize>)>,
    /// For `Overlap`, the rows the earlier connection writes.
    pub other_rows: Option<(usize, Option<usize>)>,
    /// For `Count`, the rows supplied; for `Components`, the columns; for `Multiple`, the
    /// total values.
    pub supplied: Option<usize>,
    /// For `Count`, the rows taken; for `Components`, the components taken; for `Multiple`,
    /// the number the total must be a multiple of.
    pub takes: Option<usize>,
    /// For an error found when the plan is built (Python's `PortTypeError`,
    /// `PortCountError`), the connection, so the config places it on its connect line.
    pub edge: Option<Edge>,
}

impl ConnectError {
    /// An error with no numbers, found at `connect`.
    pub fn new(
        problem: ConnectProblem,
        class: ErrorClass,
        message: impl Into<String>,
        source: Endpoint,
        target: Endpoint,
    ) -> Self {
        Self(Box::new(ConnectDetails {
            problem,
            class,
            message: message.into(),
            source,
            target,
            other: None,
            rows: None,
            other_rows: None,
            supplied: None,
            takes: None,
            edge: None,
        }))
    }

    /// An error found when the plan is built, on `edge` (a `TypeError`, as Python's
    /// `PortTypeError` is).
    pub fn on_edge(edge: &Edge, problem: ConnectProblem, message: impl Into<String>) -> Self {
        let mut error = Self::new(
            problem,
            ErrorClass::Type,
            message,
            Endpoint::source_of(edge),
            Endpoint::target_of(edge),
        );
        error.edge = Some(edge.clone());
        error
    }

    /// Set the numbers.
    pub fn with_numbers(mut self, supplied: Option<usize>, takes: Option<usize>) -> Self {
        self.supplied = supplied;
        self.takes = takes;
        self
    }

    /// The id of the node the connection feeds (Python's `PortTypeError.node`).
    pub fn node(&self) -> &str {
        &self.target.node
    }
}

impl std::ops::Deref for ConnectError {
    type Target = ConnectDetails;

    fn deref(&self) -> &ConnectDetails {
        &self.0
    }
}

impl std::ops::DerefMut for ConnectError {
    fn deref_mut(&mut self) -> &mut ConnectDetails {
        &mut self.0
    }
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConnectError {}

/// A frame a port could not retype as the more specific type it takes (Python's
/// `CoercionError`), raised on the frame that shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoercionError {
    /// The port the frame was for.
    pub target: Endpoint,
    /// The output the frame came from.
    pub source: Endpoint,
    /// Why.
    pub reason: String,
    /// For a width mismatch, the columns the frame has.
    pub supplied: Option<usize>,
    /// For a width mismatch, the components the port's type takes.
    pub takes: Option<usize>,
}

impl CoercionError {
    /// An error with no widths.
    pub fn new(target: Endpoint, source: Endpoint, reason: impl Into<String>) -> Self {
        Self {
            target,
            source,
            reason: reason.into(),
            supplied: None,
            takes: None,
        }
    }
}

fn port_text(end: &Endpoint) -> String {
    format!("{}.{}", end.node, end.port.as_deref().unwrap_or("None"))
}

impl fmt::Display for CoercionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} into {}: {}",
            port_text(&self.source),
            port_text(&self.target),
            self.reason
        )
    }
}

impl std::error::Error for CoercionError {}

/// Why a graph cannot be assembled or built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphError {
    /// A node id added twice (`ValueError`).
    DuplicateNode(String),
    /// A node id `connect_default` does not know (`KeyError`); the message is Python's.
    UnknownNode(String),
    /// A connection refused.
    Connect(ConnectError),
    /// A cycle, when the build does not allow them (`ValueError`); the message is Python's.
    Cycle(String),
    /// A node refused its connections, or its `output_counts` hook refused its inputs with
    /// no connection to place the error on (`ValueError`).
    Node {
        /// The node.
        node: String,
        /// Its message.
        message: String,
    },
}

impl GraphError {
    /// The connection error, if this is one.
    pub fn as_connect(&self) -> Option<&ConnectError> {
        match self {
            GraphError::Connect(e) => Some(e),
            _ => None,
        }
    }

    /// The Python exception class it is.
    pub fn class(&self) -> ErrorClass {
        match self {
            GraphError::UnknownNode(_) => ErrorClass::Key,
            GraphError::Connect(e) => e.class,
            _ => ErrorClass::Value,
        }
    }
}

impl From<ConnectError> for GraphError {
    fn from(e: ConnectError) -> Self {
        GraphError::Connect(e)
    }
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GraphError::DuplicateNode(id) => write!(f, "Duplicate node id '{id}'"),
            GraphError::UnknownNode(message) | GraphError::Cycle(message) => f.write_str(message),
            GraphError::Connect(e) => f.write_str(&e.message),
            GraphError::Node { message, .. } => f.write_str(message),
        }
    }
}

impl std::error::Error for GraphError {}
