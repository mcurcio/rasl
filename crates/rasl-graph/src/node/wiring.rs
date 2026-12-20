//! [`Wiring`]: which of a node's ports the plan connects. A port of `graph/node/wiring.py`.

use std::collections::BTreeSet;
use std::sync::Arc;

/// The names of a node's ports with at least one edge in the plan (a back edge counts).
/// It comes from the plan, never from port state, so it is the same at load, at start and
/// after a plan update.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wiring {
    /// Input ports with an incoming edge.
    pub inputs: BTreeSet<Arc<str>>,
    /// Output ports with an outgoing edge.
    pub outputs: BTreeSet<Arc<str>>,
}

impl Wiring {
    /// Whether the input is wired.
    pub fn has_input(&self, port: &str) -> bool {
        self.inputs.contains(port)
    }

    /// Whether the output is wired.
    pub fn has_output(&self, port: &str) -> bool {
        self.outputs.contains(port)
    }
}
