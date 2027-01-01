//! Helpers for testing a node without a runtime: a [`TestIo`] that holds input frames and
//! records output frames, and a [`NodeContext`] whose background tasks and resources do
//! nothing.

use std::collections::{BTreeMap, BTreeSet};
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
    disconnected: BTreeSet<String>,
    earlier: BTreeSet<String>,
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
            disconnected: BTreeSet::new(),
            earlier: BTreeSet::new(),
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
        self.disconnected.remove(port);
        self.earlier.remove(port);
        self.inputs.insert(port.to_string(), Some(frame));
        self
    }

    /// Make the frame an input holds one published in an earlier tick, as a listener sees it
    /// ([`PortIo::updated`]), until the next [`TestIo::set`].
    pub fn set_earlier(&mut self, port: &str) -> &mut Self {
        self.earlier.insert(port.to_string());
        self
    }

    /// Give every input frame waiting `timestamp`, payload, topic and metadata kept
    /// (`assert_pure` varies headers per pass).
    fn stamp_inputs(&mut self, timestamp: f64) {
        for frame in self.inputs.values_mut().flatten() {
            *frame = Frame::with_all(
                Arc::clone(frame.topic_arc()),
                timestamp,
                frame.payload().clone(),
                Arc::clone(frame.metadata_arc()),
            );
        }
    }

    /// Mark an input as having no frame (connected, nothing this tick).
    pub fn clear(&mut self, port: &str) -> &mut Self {
        self.disconnected.remove(port);
        self.inputs.insert(port.to_string(), None);
        self
    }

    /// Leave an input unconnected: it reads no frame, and [`PortIo::connected`] is false.
    /// [`TestIo::set`] and [`TestIo::clear`] connect it again.
    pub fn disconnect(&mut self, port: &str) -> &mut Self {
        self.inputs.insert(port.to_string(), None);
        self.disconnected.insert(port.to_string());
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

    fn updated(&self, port: &str) -> Result<bool, NodeError> {
        Ok(self.read(port)?.is_some() && !self.earlier.contains(port))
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
        // As the runtime: the spec's type, or the type the plan carries on the port
        let accepts = self
            .specs
            .get(port)
            .is_some_and(|spec| spec.accepts_payload_type(header.payload_type))
            || self
                .carries
                .get(port)
                .is_some_and(|carried| std::ptr::eq(*carried, header.payload_type));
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
        self.inputs.contains_key(port) && !self.disconnected.contains(port)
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

    /// This thread's allocator calls so far (allocations, reallocations and frees).
    /// Counts only when [`CountingAllocator`] is the global allocator; else 0.
    pub fn calls() -> u64 {
        CALLS.with(Cell::get)
    }

    /// Run `f` without counting its allocator calls on this thread: for work that stands in,
    /// on the thread that ticks, for work a real run does on another thread (an offline
    /// device's send, made in the pull so a trace keeps packet order, where a running
    /// runtime hands the frame to the device's sending task).
    pub fn uncounted<R>(f: impl FnOnce() -> R) -> R {
        let before = CALLS.with(Cell::get);
        let result = f();
        CALLS.with(|calls| calls.set(before));
        result
    }

    /// How many allocator calls (allocations, reallocations and frees) `f` made on this
    /// thread. Counts only when [`CountingAllocator`] is the global allocator; else 0.
    pub fn allocations(f: impl FnOnce()) -> u64 {
        let before = CALLS.with(Cell::get);
        f();
        CALLS.with(Cell::get) - before
    }
}

/// Run a future to completion on this thread, without a runtime: for starting a node in a
/// test whose `start` does not wait on I/O or a timer (a pure node's).
pub fn block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::task::{Context, Poll, Wake, Waker};

    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::park(),
        }
    }
}

/// The payloads one pull published, by output port (`None`: nothing published on it).
type Published = BTreeMap<String, Option<rasl_signal::Payload>>;

/// Whether two payloads are the same: same type, tags and shape, and the same bits in every
/// element (so a NaN equals itself and `-0.0` does not equal `0.0`).
fn same_payload(a: &rasl_signal::Payload, b: &rasl_signal::Payload) -> bool {
    match (a.as_matrix(), b.as_matrix()) {
        (Some(a), Some(b)) => {
            std::ptr::eq(a.payload_type(), b.payload_type())
                && a.tags() == b.tags()
                && a.data().dim() == b.data().dim()
                && a.data()
                    .iter()
                    .zip(b.data())
                    .all(|(x, y)| x.to_bits() == y.to_bits())
        }
        _ => a == b,
    }
}

/// A tick at wall-clock time `wall` for a node on a nested graph's show clock that reads
/// `show` seconds: what [`assert_pure`] pulls with, so a node that reads `tick.t` where it
/// should read `tick.show.t` fails.
fn on_show_clock(tick: u64, wall: f64, show: f64, dt: f64, wall_time: f64) -> TickContext {
    TickContext::new(tick, wall, dt, wall_time).for_node(
        dt,
        crate::ShowTime {
            t: show,
            dt,
            rate: 1.0,
            clock: crate::ClockId(2),
        },
    )
}

/// Check that a node keeps the [`TimeModel::Pure`](crate::TimeModel::Pure) promise: that
/// its payloads at show time `t` (`tick.show.t`, on a nested graph's clock, while
/// `tick.t` runs elsewhere) depend only on `t`, its settings and that tick's inputs.
///
/// `make` builds a node and the ports to pull it on (as [`TestIo::for_node`], with any
/// widths or carried types the node needs); `inputs` sets the input frames for time `t`
/// (the same frames for the same `t`). The check starts every node it makes with a
/// [`test_context`] in which every port is wired, then:
///
/// 1. for each of `times`, pulls a fresh node once at that `t`: the reference;
/// 2. pulls one node at every time in ascending order, then again in a shuffled order
///    (fixed, so a failure repeats), and the reverse order;
///
/// and asserts that every pull published, on every output, the same payload as the
/// reference at its `t` (bit for bit), or nothing where the reference published nothing.
/// Headers are not compared, and they vary: each pass stamps a different `wall_time` (a
/// different base plus `t`) on the tick and as every input frame's timestamp, and `tick`
/// and `dt` follow the pass's own order, so a node that reads any of them for its payloads
/// fails.
///
/// # Panics
/// If a node does not declare `Pure`, a start or a pull fails, or a payload differs; the
/// message names the pass, `t` and the port.
pub fn assert_pure(
    make: impl FnMut() -> (Box<dyn Node>, TestIo),
    inputs: impl FnMut(f64, &mut TestIo),
    times: &[f64],
) {
    assert_pure_unwired(make, inputs, times, &[]);
}

/// [`assert_pure`] for a node whose input ports `unwired` the plan does not connect: its
/// time model is asked with them unwired, and it starts with them unwired.
///
/// # Panics
/// As [`assert_pure`].
pub fn assert_pure_unwired(
    mut make: impl FnMut() -> (Box<dyn Node>, TestIo),
    mut inputs: impl FnMut(f64, &mut TestIo),
    times: &[f64],
    unwired: &[&str],
) {
    assert!(!times.is_empty(), "assert_pure needs at least one time");
    let mut started = || {
        let (mut node, io) = make();
        let wiring = Wiring {
            inputs: node
                .inputs()
                .names()
                .filter(|p| !unwired.contains(p))
                .map(Arc::from)
                .collect(),
            outputs: node.outputs().names().map(Arc::from).collect(),
        };
        assert_eq!(
            node.time_model(&wiring),
            crate::TimeModel::Pure,
            "node {:?} ({}) does not declare TimeModel::Pure with every port wired",
            node.id(),
            node.type_name()
        );
        let ctx = test_context(node.id(), wiring);
        if let Err(e) = block_on(node.start(&ctx)) {
            panic!("node {:?} failed to start: {e}", node.id());
        }
        (node, io)
    };
    let mut pull_at =
        |node: &mut dyn Node, io: &mut TestIo, tick: TickContext, pass: &str| -> Published {
            inputs(tick.show.t, io);
            io.stamp_inputs(tick.wall_time);
            let before: BTreeMap<String, usize> = node
                .outputs()
                .names()
                .map(|p| (p.to_string(), io.written(p).len()))
                .collect();
            if let Err(e) = pull(node, &tick, io) {
                panic!("{pass}: pull at show time {} failed: {e}", tick.show.t);
            }
            before
                .into_iter()
                .map(|(port, n)| {
                    let payload = io.written(&port).get(n).map(|f| f.payload().clone());
                    (port, payload)
                })
                .collect()
        };

    // 1. the reference: a fresh node per time, pulled once
    let reference: Vec<Published> = times
        .iter()
        .map(|&t| {
            let (mut node, mut io) = started();
            let tick = on_show_clock(0, 7.0 + 3.0 * t, t, 0.0, 1000.0 + t);
            pull_at(node.as_mut(), &mut io, tick, "fresh")
        })
        .collect();

    // 2. one used node: ascending, shuffled, then reversed
    let mut ascending: Vec<usize> = (0..times.len()).collect();
    ascending.sort_by(|&a, &b| times[a].total_cmp(&times[b]));
    let mut shuffled = ascending.clone();
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    for i in (1..shuffled.len()).rev() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        #[allow(clippy::cast_possible_truncation)]
        let j = (state % (i as u64 + 1)) as usize;
        shuffled.swap(i, j);
    }
    let reversed: Vec<usize> = ascending.iter().rev().copied().collect();
    let (mut node, mut io) = started();
    let mut tick = 0;
    let mut last_t = 0.0;
    for (pass, order, base) in [
        ("ascending", &ascending, 5000.0),
        ("shuffled", &shuffled, 9000.0),
        ("reversed", &reversed, 13000.0),
    ] {
        for &i in order {
            let t = times[i];
            let dt = (t - last_t).abs();
            let ctx = on_show_clock(tick, base + 0.5 * t, t, dt, base + t);
            tick += 1;
            last_t = t;
            let got = pull_at(node.as_mut(), &mut io, ctx, pass);
            for (port, expected) in &reference[i] {
                let actual = got.get(port).and_then(Option::as_ref);
                let same = match (expected, actual) {
                    (Some(e), Some(a)) => same_payload(e, a),
                    (None, None) => true,
                    _ => false,
                };
                assert!(
                    same,
                    "node {:?} is not pure: {pass} pull at t = {t} on {port:?} made\n  {:?}\nwhere a fresh node made\n  {:?}",
                    node.id(),
                    actual,
                    expected
                );
            }
        }
    }
}

/// How a node type takes a change to one of its continuous settings
/// ([`crate::NodeType::continuous`]) in place, as [`assert_fades`] checks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingEase {
    /// Eased over the update's transition: the node reports [`Node::fading`] until done.
    Eased,
    /// Taken at once; the output stays continuous because the setting acts only through
    /// time (a smoothing period). Never [`Node::fading`].
    AtOnce,
}

/// The step between the pulls [`assert_fades`] makes, in seconds: a power of two, so the
/// pulls' times, the ease's start and its end are exact.
const FADES_STEP: f64 = 0.25;

/// Check that a node type keeps the [`Node::fading`] contract when exactly one continuous
/// setting, `setting`, changes from its value in `base` to `to`, over `seconds` (> 0; a
/// multiple of 0.25, so the ease's end falls exactly on a pull). The new settings are
/// `base` with `setting` replaced, so no other setting can change.
///
/// The change goes through the type's own reload check ([`crate::prepare_update`]), which
/// must take it in place, and must not step ([`crate::NodeType::steps`]). `ports` sets up the
/// ports as [`TestIo::for_node`] leaves them; `inputs` sets the input frames for a tick at
/// `t`. The check builds a node from `base`, starts it with every port wired, pulls it once
/// at `t = 1`, then:
///
/// - [`SettingEase::Eased`]: commits the change with `seconds`; `fading()` is true at once,
///   and after pulls at `1 + dt` (the ease starts there) and just before
///   `1 + dt + seconds`; false after the pull at `1 + dt + seconds`, and stays false. A
///   second node committed at 0 s is not `fading()` at once.
/// - [`SettingEase::AtOnce`]: commits it with `seconds` on one node and at 0 s on another;
///   neither is ever `fading()`, and both publish the same payloads, bit for bit, at every
///   later pull (so an easing node cannot pass as `AtOnce`).
///
/// `dt` is 0.25 s.
///
/// # Panics
/// If `setting` is not in `node_type.continuous`, `base` is not an object or does not set
/// `setting`, `to` equals `base[setting]`, the reload check restarts the node or the change
/// steps, a start or a pull fails, or the node breaks the contract; the message names the
/// setting, the pull's `t` and what was expected.
#[allow(clippy::too_many_arguments)]
pub fn assert_fades(
    node_type: &'static crate::NodeType,
    base: &crate::ConfigValue,
    setting: &'static str,
    to: crate::ConfigValue,
    expect: SettingEase,
    seconds: f64,
    ports: impl Fn(&mut TestIo),
    mut inputs: impl FnMut(f64, &mut TestIo),
) {
    let name = node_type.name;
    assert!(
        node_type.continuous.contains(&setting),
        "{name}: {setting:?} is not one of its continuous settings {:?}",
        node_type.continuous
    );
    assert!(
        seconds > 0.0 && (seconds / FADES_STEP).fract() == 0.0,
        "{name} {setting}: the transition must be a positive multiple of {FADES_STEP} s, got {seconds}"
    );
    let object = base
        .as_object()
        .unwrap_or_else(|| panic!("{name} {setting}: the base settings are not an object"));
    let from = object
        .get(setting)
        .unwrap_or_else(|| panic!("{name}: the base settings do not set {setting:?}"));
    assert!(
        *from != to,
        "{name} {setting}: the new value {to} is the base's: nothing changes"
    );
    let mut new = object.clone();
    new.insert(setting.to_owned(), to);
    let new = crate::ConfigValue::Object(new);
    assert!(
        !node_type.steps(base, &new),
        "{name} {setting}: the change steps (another setting differs, or it is not continuous)"
    );

    let started = || {
        let mut node = (node_type.build)(base)
            .unwrap_or_else(|e| panic!("{name} {setting}: the base settings do not build: {e}"));
        let wiring = Wiring {
            inputs: node.inputs().names().map(Arc::from).collect(),
            outputs: node.outputs().names().map(Arc::from).collect(),
        };
        let ctx = test_context(node.id(), wiring);
        if let Err(e) = block_on(node.start(&ctx)) {
            panic!("{name} {setting}: the node failed to start: {e}");
        }
        let mut io = TestIo::for_node(node.as_ref());
        ports(&mut io);
        (node, io)
    };
    let commit = |node: &mut dyn Node, seconds: f64| {
        let prepared = crate::prepare_update(node_type, base, node_type, &new)
            .unwrap_or_else(|e| panic!("{name} {setting}: the reload check refuses it: {e}"));
        let crate::PreparedUpdate::InPlace { base, own } = prepared else {
            panic!("{name} {setting}: the reload check restarts the node instead of taking the change in place");
        };
        crate::commit_update(node, &base, own, seconds);
    };
    let mut tick = 0;
    let mut pull_at = |node: &mut dyn Node, io: &mut TestIo, t: f64| -> Published {
        inputs(t, io);
        let before: BTreeMap<String, usize> = node
            .outputs()
            .names()
            .map(|p| (p.to_string(), io.written(p).len()))
            .collect();
        let ctx = TickContext::new(tick, t, FADES_STEP, 1000.0 + t);
        tick += 1;
        if let Err(e) = pull(node, &ctx, io) {
            panic!("{name} {setting}: the pull at t = {t} failed: {e}");
        }
        before
            .into_iter()
            .map(|(port, n)| {
                let payload = io.written(&port).get(n).map(|f| f.payload().clone());
                (port, payload)
            })
            .collect()
    };
    // The pulls after the change: from 1 + dt until well past the ease's end
    let start = 1.0 + FADES_STEP;
    let end = start + seconds;
    let after: Vec<f64> = (0..)
        .map(|k| start + f64::from(k) * FADES_STEP)
        .take_while(|&t| t <= end + 4.0 * FADES_STEP)
        .collect();

    match expect {
        SettingEase::Eased => {
            let (mut node, mut io) = started();
            pull_at(node.as_mut(), &mut io, 1.0);
            commit(node.as_mut(), seconds);
            assert!(
                node.fading(),
                "{name} {setting}: not fading() right after an eased update of {seconds} s"
            );
            for &t in &after {
                pull_at(node.as_mut(), &mut io, t);
                let expected = t < end;
                assert_eq!(
                    node.fading(),
                    expected,
                    "{name} {setting}: after the pull at t = {t} (ease from {start} to {end}), fading() should be {expected}"
                );
            }
            let (mut stepped, mut io) = started();
            pull_at(stepped.as_mut(), &mut io, 1.0);
            commit(stepped.as_mut(), 0.0);
            assert!(
                !stepped.fading(),
                "{name} {setting}: fading() after an update at 0 s"
            );
        }
        SettingEase::AtOnce => {
            let (mut eased, mut eased_io) = started();
            let (mut stepped, mut stepped_io) = started();
            pull_at(eased.as_mut(), &mut eased_io, 1.0);
            pull_at(stepped.as_mut(), &mut stepped_io, 1.0);
            commit(eased.as_mut(), seconds);
            commit(stepped.as_mut(), 0.0);
            for &t in std::iter::once(&1.0).chain(&after) {
                if t > 1.0 {
                    let a = pull_at(eased.as_mut(), &mut eased_io, t);
                    let b = pull_at(stepped.as_mut(), &mut stepped_io, t);
                    for (port, x) in &a {
                        let y = b.get(port).and_then(Option::as_ref);
                        let same = match (x, y) {
                            (Some(x), Some(y)) => same_payload(x, y),
                            (None, None) => true,
                            _ => false,
                        };
                        assert!(
                            same,
                            "{name} {setting}: listed as taken at once, but at t = {t} on {port:?} the node updated over {seconds} s made\n  {x:?}\nwhere one updated at 0 s made\n  {y:?}"
                        );
                    }
                }
                assert!(
                    !eased.fading() && !stepped.fading(),
                    "{name} {setting}: listed as taken at once, but fading() at t = {t}"
                );
            }
        }
    }
}
