//! Helpers for testing a node without a runtime: a [`TestIo`] that holds input frames and
//! records output frames, and a [`NodeContext`] whose background tasks and resources do
//! nothing.

use std::collections::BTreeMap;
use std::sync::Arc;

use rasl_signal::{Frame, PayloadType};

use crate::node::context::{
    CloseFn, NodeContext, OpenFn, ResourceError, ResourceKey, Resources, SharedResource,
};
use crate::node::error::NodeError;
use crate::node::io::PortIo;
use crate::node::wiring::Wiring;
use crate::node::Node;

/// Ports for one test pull: set inputs with [`TestIo::set`], pull, read outputs from
/// [`TestIo::written`].
#[derive(Debug, Default)]
pub struct TestIo {
    inputs: BTreeMap<String, Option<Frame>>,
    outputs: BTreeMap<String, Vec<Frame>>,
    output_names: Vec<String>,
    carries: BTreeMap<String, &'static PayloadType>,
}

impl TestIo {
    /// Ports shaped like `node`'s: every input empty and connected, every output known.
    pub fn for_node(node: &dyn Node) -> Self {
        Self {
            inputs: node
                .inputs()
                .names()
                .map(|n| (n.to_string(), None))
                .collect(),
            outputs: BTreeMap::new(),
            output_names: node.outputs().names().map(str::to_string).collect(),
            carries: BTreeMap::new(),
        }
    }

    /// Give an input a frame for the next pull.
    pub fn set(&mut self, port: &str, frame: Frame) -> &mut Self {
        self.inputs.insert(port.to_string(), Some(frame));
        self
    }

    /// Mark an input as having no frame (connected, nothing this tick).
    pub fn clear(&mut self, port: &str) -> &mut Self {
        self.inputs.insert(port.to_string(), None);
        self
    }

    /// Set the type the plan carries on an output ([`PortIo::carries`]).
    pub fn set_carries(&mut self, port: &str, ty: &'static PayloadType) -> &mut Self {
        self.carries.insert(port.to_string(), ty);
        self
    }

    /// Every frame written to an output, oldest first.
    pub fn written(&self, port: &str) -> &[Frame] {
        self.outputs.get(port).map_or(&[], Vec::as_slice)
    }

    /// The last frame written to an output.
    pub fn last(&self, port: &str) -> Option<&Frame> {
        self.written(port).last()
    }
}

impl PortIo for TestIo {
    fn read(&self, port: &str) -> Result<Option<&Frame>, NodeError> {
        match self.inputs.get(port) {
            Some(frame) => Ok(frame.as_ref()),
            None => Err(NodeError::new(format!("no input port {port:?}"))),
        }
    }

    fn write(&mut self, port: &str, frame: Frame) -> Result<(), NodeError> {
        if !self.output_names.iter().any(|n| n == port) {
            return Err(NodeError::new(format!("no output port {port:?}")));
        }
        self.outputs
            .entry(port.to_string())
            .or_default()
            .push(frame);
        Ok(())
    }

    fn take_previous(&mut self, port: &str) -> Option<Frame> {
        self.outputs.get_mut(port).and_then(Vec::pop)
    }

    fn connected(&self, port: &str) -> bool {
        self.inputs.contains_key(port)
    }

    fn carries(&self, port: &str) -> Option<&'static PayloadType> {
        self.carries.get(port).copied()
    }
}

/// Resources that open every resource each time and never share or close one.
#[derive(Debug, Default)]
pub struct UnsharedResources;

#[async_trait::async_trait]
impl Resources for UnsharedResources {
    async fn acquire(
        &self,
        _key: ResourceKey,
        open: OpenFn,
        _close: CloseFn,
    ) -> Result<SharedResource, ResourceError> {
        open().await
    }

    async fn release(&self, _key: &ResourceKey) {}
}

/// A context for `node_id` whose background tasks are dropped unrun and which has no pushers.
pub fn test_context(node_id: &str, wiring: Wiring) -> NodeContext {
    NodeContext::new(
        node_id,
        Arc::new(UnsharedResources),
        wiring,
        |_| {},
        |_| None,
    )
}
