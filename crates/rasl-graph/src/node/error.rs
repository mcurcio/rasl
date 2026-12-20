//! [`NodeError`]: a node's failure to start, pull or stop.

use std::borrow::Cow;

/// A node's failure to start, pull or stop. The runtime logs it on the node's line and
/// counts failed pulls toward disabling the node.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct NodeError {
    /// What went wrong, as the log shows it. A `&'static str` costs nothing, so a pull that
    /// fails the same way every tick need not allocate (the show thread's overload path).
    pub message: Cow<'static, str>,
    /// The underlying error, if any.
    #[source]
    pub source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl NodeError {
    /// An error with a message.
    pub fn new(message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            message: message.into(),
            source: None,
        }
    }

    /// An error wrapping another.
    pub fn wrap(
        message: impl Into<Cow<'static, str>>,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            message: message.into(),
            source: Some(Box::new(source)),
        }
    }
}

impl NodeError {
    /// An error wrapping `source`, with its message: `.map_err(NodeError::from_error)?` for
    /// an error type of another crate (a `ColorError`), which the runtime can downcast from
    /// [`NodeError::source`].
    pub fn from_error(source: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::wrap(source.to_string(), source)
    }
}

impl From<rasl_signal::PayloadError> for NodeError {
    fn from(e: rasl_signal::PayloadError) -> Self {
        Self::new(e.0)
    }
}

impl From<rasl_signal::PayloadCoercionError> for NodeError {
    fn from(e: rasl_signal::PayloadCoercionError) -> Self {
        Self::new(e.message)
    }
}

impl From<std::io::Error> for NodeError {
    fn from(e: std::io::Error) -> Self {
        Self::wrap(e.to_string(), e)
    }
}
