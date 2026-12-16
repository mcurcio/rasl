//! What every node in this crate shares: its id, metadata and ports ([`NodeCore`]), the
//! [`Node`](rasl_graph::Node) methods that only read them ([`node_core_methods!`]), and
//! Python's field checks with pydantic's messages.

use std::sync::Arc;

use rasl_graph::{BaseNodeConfig, InputPortSpec, NodeConfigError, OutputPortSpec, PortSpecs};
use rasl_signal::{MetaValue, Metadata};

/// A node's id, metadata and ports (Python's `BaseNode` attributes).
#[derive(Debug, Clone)]
pub struct NodeCore {
    /// The node's id, unique in its graph.
    pub id: String,
    /// Metadata the node attaches to the frames it makes.
    pub metadata: Metadata,
    /// Failed pulls in a row after which the node is disabled, or `None` for the default.
    pub max_consecutive_errors: Option<u32>,
    /// Input ports.
    pub inputs: PortSpecs<InputPortSpec>,
    /// Output ports.
    pub outputs: PortSpecs<OutputPortSpec>,
}

impl NodeCore {
    /// A node's core from its base settings and ports.
    pub fn new(
        base: &BaseNodeConfig,
        inputs: PortSpecs<InputPortSpec>,
        outputs: PortSpecs<OutputPortSpec>,
    ) -> Self {
        Self {
            id: base.id.clone(),
            metadata: metadata_of(base),
            max_consecutive_errors: base.max_consecutive_errors,
            inputs,
            outputs,
        }
    }

    /// Take new base settings on a reload (Python's `_apply_base_config`): metadata and the
    /// error limit; the id never changes.
    pub fn apply_base_config(&mut self, base: &BaseNodeConfig) {
        self.metadata = metadata_of(base);
        self.max_consecutive_errors = base.max_consecutive_errors;
    }
}

/// The config's string metadata as frame metadata.
pub fn metadata_of(base: &BaseNodeConfig) -> Metadata {
    base.metadata
        .iter()
        .map(|(k, v)| (Arc::from(k.as_str()), MetaValue::Str(Arc::from(v.as_str()))))
        .collect()
}

/// The [`Node`](rasl_graph::Node) methods that read a `core: NodeCore` field: `id`,
/// `inputs`, `outputs`, `metadata`, `max_consecutive_errors` and `as_any`.
macro_rules! node_core_methods {
    () => {
        fn id(&self) -> &str {
            &self.core.id
        }
        fn inputs(&self) -> &rasl_graph::PortSpecs<rasl_graph::InputPortSpec> {
            &self.core.inputs
        }
        fn outputs(&self) -> &rasl_graph::PortSpecs<rasl_graph::OutputPortSpec> {
            &self.core.outputs
        }
        fn metadata(&self) -> &rasl_signal::Metadata {
            &self.core.metadata
        }
        fn max_consecutive_errors(&self) -> Option<u32> {
            self.core.max_consecutive_errors
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    };
}
pub(crate) use node_core_methods;

/// Python's `Field(ge=..)`: `value >= min`, else pydantic's message on `field`.
///
/// # Errors
/// [`NodeConfigError`] on `field` when the value is below `min` (or NaN).
pub fn at_least<T: PartialOrd + std::fmt::Display>(
    field: &str,
    value: T,
    min: T,
) -> Result<(), NodeConfigError> {
    if value >= min {
        Ok(())
    } else {
        Err(NodeConfigError::field(
            field,
            format!("Input should be greater than or equal to {min}"),
        ))
    }
}

/// Python's `Field(le=..)`: `value <= max`, else pydantic's message on `field`.
///
/// # Errors
/// [`NodeConfigError`] on `field` when the value is above `max` (or NaN).
pub fn at_most<T: PartialOrd + std::fmt::Display>(
    field: &str,
    value: T,
    max: T,
) -> Result<(), NodeConfigError> {
    if value <= max {
        Ok(())
    } else {
        Err(NodeConfigError::field(
            field,
            format!("Input should be less than or equal to {max}"),
        ))
    }
}

/// Python's `Field(ge=min, le=max)`.
///
/// # Errors
/// As [`at_least`] and [`at_most`].
pub fn within<T: PartialOrd + std::fmt::Display + Copy>(
    field: &str,
    value: T,
    min: T,
    max: T,
) -> Result<(), NodeConfigError> {
    at_least(field, value, min)?;
    at_most(field, value, max)
}

/// The settings of a node type whose `Config` adds nothing (Python's `TransformNodeConfig`
/// subclass with no fields).
#[derive(Debug, Clone, serde::Deserialize)]
pub struct PlainConfig {
    /// The settings every node has.
    #[serde(flatten)]
    pub base: BaseNodeConfig,
}

/// A node's settings schema placeholder: an object (the editor's schema export is S9's).
pub fn object_schema() -> serde_json::Value {
    serde_json::json!({"type": "object"})
}

/// Seconds on a monotonic clock, for frames a background task makes between ticks (Python's
/// `time.monotonic()`). Counted from the first call in the process: the runtime's tick
/// clock (S7) is the reference for parity, and only background sources read this.
pub fn monotonic() -> f64 {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    EPOCH
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f64()
}
