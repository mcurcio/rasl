//! Helpers for testing a node without a runtime: a [`TestIo`] that holds input frames and
//! records output frames, and a [`NodeContext`] whose background tasks and resources do
//! nothing.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use rasl_signal::{Frame, PayloadType};

use crate::node::context::{
    CloseFn, EndOfTick, NodeContext, OpenFn, ResourceError, ResourceKey, Resources, SharedResource,
};
use crate::node::error::NodeError;
use crate::node::io::PortIo;
use crate::node::tick::TickContext;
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

/// Resources that open every resource each time and never share or close one. They count
/// holds per key and keep end-of-tick hooks as the runtime does (the first per key), so a
/// test can check a node releases what it acquires and can run its hooks.
#[derive(Default)]
pub struct UnsharedResources {
    held: Mutex<BTreeMap<ResourceKey, usize>>,
    hooks: Mutex<Vec<(ResourceKey, Arc<dyn EndOfTick>)>>,
}

impl UnsharedResources {
    /// Holds not yet released on `key`.
    pub fn held(&self, key: &ResourceKey) -> usize {
        self.held.lock().unwrap().get(key).copied().unwrap_or(0)
    }

    /// Run every registered end-of-tick hook once, in registration order.
    ///
    /// # Errors
    /// The first hook's error.
    pub fn end_tick(&self, tick: &TickContext) -> Result<(), ResourceError> {
        let hooks: Vec<_> = self
            .hooks
            .lock()
            .unwrap()
            .iter()
            .map(|(_, h)| Arc::clone(h))
            .collect();
        hooks.iter().try_for_each(|hook| hook.end_tick(tick))
    }
}

impl std::fmt::Debug for UnsharedResources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnsharedResources")
            .field("held", &self.held)
            .finish()
    }
}

#[async_trait::async_trait]
impl Resources for UnsharedResources {
    async fn acquire(
        &self,
        key: ResourceKey,
        open: OpenFn,
        _close: CloseFn,
    ) -> Result<SharedResource, ResourceError> {
        let resource = open().await?;
        *self.held.lock().unwrap().entry(key).or_default() += 1;
        Ok(resource)
    }

    async fn release(&self, key: &ResourceKey) {
        let mut held = self.held.lock().unwrap();
        let count = held.get_mut(key).expect("released a key never acquired");
        *count -= 1;
        if *count == 0 {
            held.remove(key);
            self.hooks.lock().unwrap().retain(|(k, _)| k != key);
        }
    }

    fn on_end_tick(&self, key: &ResourceKey, hook: Arc<dyn EndOfTick>) {
        let mut hooks = self.hooks.lock().unwrap();
        if !hooks.iter().any(|(k, _)| k == key) {
            hooks.push((key.clone(), hook));
        }
    }
}

/// A context for `node_id` whose background tasks are dropped unrun and which has no pushers.
pub fn test_context(node_id: &str, wiring: Wiring) -> NodeContext {
    test_context_with(node_id, wiring, Arc::new(UnsharedResources::default()))
}

/// [`test_context`] over `resources`, which the test keeps to check holds and run hooks.
pub fn test_context_with(
    node_id: &str,
    wiring: Wiring,
    resources: Arc<UnsharedResources>,
) -> NodeContext {
    NodeContext::new(node_id, resources, wiring, |_| {}, |_| None)
}
