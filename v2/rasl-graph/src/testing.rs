//! Helpers for testing a node without a runtime: a [`TestIo`] that holds input frames and
//! records output frames, and a [`NodeContext`] whose background tasks and resources do
//! nothing.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ndarray::ArrayView2;
use rasl_signal::{Frame, PayloadType};

use crate::buffers::OutputBuffers;
use crate::node::context::{
    CloseFn, EndOfTick, NodeContext, OpenFn, ResourceError, ResourceKey, Resources, SharedResource,
};
use crate::node::error::NodeError;
use crate::node::io::{Acquired, FrameHeader, PortIo};
use crate::node::tick::TickContext;
use crate::node::wiring::Wiring;
use crate::node::Node;
use crate::ports::group::PortSpecs;
use crate::ports::spec::{InputPortSpec, OutputPortSpec};

/// Ports for test pulls, published as the runtime publishes them: set inputs with
/// [`TestIo::set`], run a pull with [`pull`] (which publishes its outputs, or drops them if
/// the pull failed), and read what was published with [`TestIo::written`].
#[derive(Debug, Default)]
pub struct TestIo {
    inputs: BTreeMap<String, Option<Frame>>,
    outputs: BTreeMap<String, Vec<Frame>>,
    specs: BTreeMap<String, OutputPortSpec>,
    widths: BTreeMap<String, usize>,
    buffers: BTreeMap<String, OutputBuffers>,
    carries: BTreeMap<String, &'static PayloadType>,
}

impl TestIo {
    /// Ports shaped like `node`'s: every input empty and connected, every output known.
    pub fn for_node(node: &dyn Node) -> Self {
        Self::for_ports(node.inputs(), node.outputs())
    }

    /// Ports shaped like these specs: every input empty and connected, every output known,
    /// with the width its spec or its type fixes, else 1 (as Python's `acquire`).
    pub fn for_ports(
        inputs: &PortSpecs<InputPortSpec>,
        outputs: &PortSpecs<OutputPortSpec>,
    ) -> Self {
        Self {
            inputs: inputs.names().map(|n| (n.to_string(), None)).collect(),
            outputs: BTreeMap::new(),
            specs: outputs
                .iter()
                .map(|(name, spec)| (name.to_string(), spec.clone()))
                .collect(),
            widths: outputs
                .iter()
                .map(|(name, spec)| {
                    let width = spec
                        .components
                        .or_else(|| spec.produces.resolve().and_then(|ty| ty.components))
                        .unwrap_or(1);
                    (name.to_string(), width)
                })
                .collect(),
            buffers: BTreeMap::new(),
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

    /// Set an output's width (components per element) for [`PortIo::acquire`], when its spec
    /// does not fix it.
    pub fn set_width(&mut self, port: &str, components: usize) -> &mut Self {
        self.widths.insert(port.to_string(), components);
        self
    }

    /// Set the type the plan carries on an output ([`PortIo::carries`]).
    pub fn set_carries(&mut self, port: &str, ty: &'static PayloadType) -> &mut Self {
        self.carries.insert(port.to_string(), ty);
        self
    }

    /// Publish every output's pending frame, as the runtime does after a pull ([`pull`]
    /// calls it).
    pub fn publish(&mut self) {
        for (port, buffers) in &mut self.buffers {
            if let Some(frame) = buffers.publish() {
                self.outputs.entry(port.clone()).or_default().push(frame);
            }
        }
    }

    /// Drop every output's unpublished frame, as the runtime does after a failed pull.
    pub fn discard(&mut self) {
        self.buffers.values_mut().for_each(OutputBuffers::clear);
    }

    /// Every frame published on an output, oldest first.
    pub fn written(&self, port: &str) -> &[Frame] {
        self.outputs.get(port).map_or(&[], Vec::as_slice)
    }

    /// The last frame published on an output.
    pub fn last(&self, port: &str) -> Option<&Frame> {
        self.written(port).last()
    }

    /// An output's buffers (to check [`OutputBuffers::fallbacks`]).
    pub fn buffers(&self, port: &str) -> Option<&OutputBuffers> {
        self.buffers.get(port)
    }

    /// An output's buffers, to publish by hand (as a runtime does, keeping no history).
    pub fn buffers_mut(&mut self, port: &str) -> Option<&mut OutputBuffers> {
        self.buffers.get_mut(port)
    }

    fn output(&mut self, port: &str) -> Result<&mut OutputBuffers, NodeError> {
        if !self.specs.contains_key(port) {
            return Err(NodeError::new(format!("no output port {port:?}")));
        }
        if !self.buffers.contains_key(port) {
            self.buffers
                .insert(port.to_string(), OutputBuffers::default());
        }
        Ok(self.buffers.get_mut(port).expect("inserted above"))
    }
}

/// Run one pull as the runtime does: pull, then publish the outputs, or drop what the pull
/// committed if it failed.
///
/// # Errors
/// The pull's error.
pub fn pull(node: &mut dyn Node, tick: &TickContext, io: &mut TestIo) -> Result<(), NodeError> {
    match node.pull(tick, io) {
        Ok(()) => {
            io.publish();
            Ok(())
        }
        Err(e) => {
            io.discard();
            Err(e)
        }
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
        self.output(port)?.write(frame);
        Ok(())
    }

    fn acquire_with(
        &mut self,
        port: &str,
        rows: usize,
        components: Option<usize>,
    ) -> Result<Acquired<'_>, NodeError> {
        let width = components
            .or_else(|| self.widths.get(port).copied())
            .unwrap_or(1);
        Ok(self.output(port)?.acquire((rows, width)))
    }

    fn commit(&mut self, port: &str, header: &FrameHeader) -> Result<(), NodeError> {
        let accepts = self
            .specs
            .get(port)
            .is_some_and(|spec| spec.accepts_payload_type(header.payload_type));
        let buffers = self.output(port)?;
        if !accepts {
            return Err(NodeError::new(format!(
                "OutputPort '{port}' does not accept payload type {}",
                header.payload_type.class_name
            )));
        }
        buffers.commit(header)
    }

    fn previous(&self, port: &str) -> Option<ArrayView2<'_, f32>> {
        self.buffers.get(port).and_then(OutputBuffers::previous)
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

/// Counting the allocator calls a piece of code makes on its thread, to check that a pull
/// (or anything else on the show thread) allocates and frees nothing in the steady state.
///
/// Install the allocator in the test binary, then count:
///
/// ```ignore
/// use rasl_graph::testing::alloc::{allocations, CountingAllocator};
///
/// #[global_allocator]
/// static ALLOCATOR: CountingAllocator = CountingAllocator;
///
/// #[test]
/// fn a_steady_pull_allocates_nothing() {
///     // ... warm up: the first pulls allocate the buffers
///     assert_eq!(allocations(|| rasl_graph::testing::pull(&mut node, &tick, &mut io).unwrap()), 0);
/// }
/// ```
pub mod alloc {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static CALLS: Cell<u64> = const { Cell::new(0) };
    }

    /// The system allocator, counting this thread's allocations, reallocations and frees.
    #[derive(Debug, Clone, Copy, Default)]
    pub struct CountingAllocator;

    fn count() {
        // try_with: the thread's locals may already be gone while it exits
        let _ = CALLS.try_with(|calls| calls.set(calls.get() + 1));
    }

    #[allow(unsafe_code)]
    // SAFETY: every call is passed to the system allocator unchanged.
    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            count();
            // SAFETY: the caller's contract, passed on
            unsafe { System.alloc(layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            count();
            // SAFETY: the caller's contract, passed on
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            count();
            // SAFETY: the caller's contract, passed on
            unsafe { System.dealloc(ptr, layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            count();
            // SAFETY: the caller's contract, passed on
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }

    /// How many allocator calls (allocations, reallocations and frees) `f` made on this
    /// thread. Counts only when [`CountingAllocator`] is the global allocator; else 0.
    pub fn allocations(f: impl FnOnce()) -> u64 {
        let before = CALLS.with(Cell::get);
        f();
        CALLS.with(Cell::get) - before
    }
}
