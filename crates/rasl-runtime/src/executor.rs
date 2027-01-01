//! Pulling: running a sink and everything upstream of it for one tick. A port of
//! `runtime/executor.py`.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ndarray::ArrayView2;
use rasl_graph::{Acquired, Edge, FrameHeader, NodeError, PortIo, ShowTime, TickContext};
use rasl_signal::{Frame, PayloadType};

use crate::clocks::ShowClocks;
use crate::diagnostics::{push_sample, TickTrace, TimingStats};
use crate::fade::FadeSet;
use crate::ledger::NodeEventKind;
use crate::lifecycle::{NodeMap, NodePorts, OutSlot};
use crate::measure::FailureCause;
use crate::monitor::NodeMonitor;
use crate::panic::catch;
use crate::plan::{InputProgram, PortKey, RunPlan};
use crate::push::PushIntake;
use crate::timing::{is_pushed, NodeSet};
use crate::trash::Trash;

/// The error a node's panic counts as.
pub(crate) fn panicked(message: &str) -> NodeError {
    NodeError::new(format!("panicked: {message}"))
}

/// How long one pull of a node took.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PullTime {
    /// Filling its inputs and running it.
    whole: Duration,
    /// Filling its inputs.
    inputs: Duration,
}

impl PullTime {
    fn whole_ms(self) -> f64 {
        self.whole.as_secs_f64() * 1000.0
    }
}

/// A node's pull failed. Already recorded against that node; it only ends the pull of the
/// sink being served.
#[derive(Debug)]
struct NodeFailed(#[allow(dead_code)] Arc<str>);

/// A node's input programs, by port.
type Programs = Vec<(Arc<str>, Box<dyn InputProgram>)>;

/// A node's ports during one pull.
struct NodeIo<'a> {
    ports: &'a mut NodePorts,
}

impl NodeIo<'_> {
    fn output(&mut self, port: &str) -> Result<&mut OutSlot, NodeError> {
        self.ports
            .output_mut(port)
            .ok_or_else(|| NodeError::new(format!("no output port {port:?}")))
    }
}

impl PortIo for NodeIo<'_> {
    fn read(&self, port: &str) -> Result<Option<&Frame>, NodeError> {
        self.ports
            .inputs
            .iter()
            .find(|s| &*s.name == port)
            .map(|s| s.frame.as_ref())
            .ok_or_else(|| NodeError::new(format!("no input port {port:?}")))
    }

    fn updated(&self, port: &str) -> Result<bool, NodeError> {
        self.ports
            .inputs
            .iter()
            .find(|s| &*s.name == port)
            .map(|s| s.updated)
            .ok_or_else(|| NodeError::new(format!("no input port {port:?}")))
    }

    fn write(&mut self, port: &str, frame: Frame) -> Result<(), NodeError> {
        self.output(port)?.buffers.write(frame);
        Ok(())
    }

    fn acquire_with(
        &mut self,
        port: &str,
        rows: usize,
        components: Option<usize>,
    ) -> Result<Acquired<'_>, NodeError> {
        let slot = self.output(port)?;
        let width = components.or_else(|| slot.width()).ok_or_else(|| {
            NodeError::new(format!(
                "output {port:?} cannot acquire a buffer: its payload type is not known"
            ))
        })?;
        Ok(slot.buffers.acquire((rows, width)))
    }

    fn commit(&mut self, port: &str, header: &FrameHeader) -> Result<(), NodeError> {
        let slot = self.output(port)?;
        if !slot.accepts(header.payload_type) {
            return Err(NodeError::new(format!(
                "OutputPort '{port}' does not accept payload type {}",
                header.payload_type.class_name
            )));
        }
        slot.buffers.commit(header)
    }

    fn previous(&self, port: &str) -> Option<ArrayView2<'_, f32>> {
        self.ports
            .outputs
            .iter()
            .find(|s| &*s.name == port)
            .and_then(|s| s.buffers.previous())
    }

    fn connected(&self, port: &str) -> bool {
        self.ports
            .inputs
            .iter()
            .any(|s| &*s.name == port && s.connected)
    }

    fn carries(&self, port: &str) -> Option<&'static PayloadType> {
        self.ports
            .outputs
            .iter()
            .find(|s| &*s.name == port)
            .and_then(|s| s.carries)
    }
}

/// The routing tables of one plan: what feeds each node, and which outputs are pushed.
#[derive(Default)]
pub(crate) struct Routing {
    incoming: HashMap<Arc<str>, Vec<(Edge, bool, bool)>>,
    back_sources: HashMap<Arc<str>, Vec<Arc<str>>>,
    back_ports: Vec<PortKey>,
    back_edges: usize,
    programs: HashMap<Arc<str>, Programs>,
    pushed_nodes: Vec<Arc<str>>,
    listeners: Vec<Listener>,
    heard: Heard,
}

/// A node that listens ([`rasl_graph::Node::listens`]) and, for each of its connected input
/// ports, the outputs that feed it.
struct Listener {
    id: Arc<str>,
    inputs: Vec<(Arc<str>, Vec<PortKey>)>,
}

/// The outputs some listener reads, each with whether it has published in this tick. Its keys
/// are fixed when the routing is built, so marking one allocates nothing, and with no listener
/// it costs one check per publication.
#[derive(Default)]
struct Heard(HashMap<PortKey, bool>);

impl Heard {
    fn published(&mut self, key: &PortKey) {
        if self.0.is_empty() {
            return;
        }
        if let Some(heard) = self.0.get_mut(key) {
            *heard = true;
        }
    }

    fn has(&self, key: &PortKey) -> bool {
        self.0.get(key).copied().unwrap_or(false)
    }

    fn clear(&mut self) {
        self.0.values_mut().for_each(|heard| *heard = false);
    }
}

impl Routing {
    /// Fallback allocations of its input programs.
    fn fallbacks(&self) -> u64 {
        self.programs
            .values()
            .flat_map(|programs| programs.iter())
            .map(|(_, program)| program.fallbacks())
            .sum()
    }

    /// The tables for `plan`, whose node objects are all in `nodes`.
    pub(crate) fn new(plan: &RunPlan, nodes: &dyn NodeSet) -> Self {
        let mut incoming: HashMap<Arc<str>, Vec<(Edge, bool, bool)>> = HashMap::new();
        let mut back_sources: HashMap<Arc<str>, Vec<Arc<str>>> = HashMap::new();
        for edge in plan.edges() {
            let pushed = is_pushed(nodes, edge);
            let back = plan.is_back_edge(edge);
            incoming.entry(Arc::clone(&edge.target)).or_default().push((
                edge.clone(),
                back,
                pushed,
            ));
            // A pushed output is read as last written: its node is not pulled for it
            if !pushed && back {
                let sources = back_sources.entry(Arc::clone(&edge.target)).or_default();
                if !sources.contains(&edge.source) {
                    sources.push(Arc::clone(&edge.source));
                }
            }
        }
        let ports: BTreeSet<PortKey> = plan
            .back_edges
            .iter()
            .map(|(s, p, _, _)| (Arc::clone(s), Arc::clone(p)))
            .collect();
        let mut programs: HashMap<Arc<str>, Programs> = HashMap::new();
        for ((node, port), program) in &plan.input_programs {
            programs
                .entry(Arc::clone(node))
                .or_default()
                .push((Arc::clone(port), program.clone()));
        }
        let pushed_nodes = plan
            .topological_order
            .iter()
            .filter(|id| {
                nodes.node(id).is_some_and(|node| {
                    !node.has_pull() || node.outputs().iter().any(|(_, spec)| spec.pushed)
                })
            })
            .cloned()
            .collect();
        let mut listeners = Vec::new();
        for id in plan.node_order() {
            if !plan.listeners.contains(id) {
                continue;
            }
            let mut inputs: Vec<(Arc<str>, Vec<PortKey>)> = Vec::new();
            for (edge, _, _) in incoming.get(id).into_iter().flatten() {
                let key = (Arc::clone(&edge.source), Arc::clone(&edge.source_port));
                match inputs
                    .iter_mut()
                    .find(|(port, _)| *port == edge.target_port)
                {
                    Some((_, sources)) => sources.push(key),
                    None => inputs.push((Arc::clone(&edge.target_port), vec![key])),
                }
            }
            listeners.push(Listener {
                id: Arc::clone(id),
                inputs,
            });
        }
        let heard = Heard(
            listeners
                .iter()
                .flat_map(|l| l.inputs.iter().flat_map(|(_, sources)| sources))
                .map(|key| (key.clone(), false))
                .collect(),
        );
        Self {
            listeners,
            heard,
            incoming,
            back_sources,
            back_ports: ports.into_iter().collect(),
            back_edges: plan.back_edges.len(),
            programs,
            pushed_nodes,
        }
    }
}

/// Set `name`'s value, allocating its key only the first time.
fn set_by_name<V>(map: &mut std::collections::BTreeMap<String, V>, name: &str, value: V) {
    match map.get_mut(name) {
        Some(slot) => *slot = value,
        None => {
            map.insert(name.to_string(), value);
        }
    }
}

/// Told what each tick does, as it happens, for tools that record a run (the golden-trace
/// tracer). The calls run on
/// whatever thread ticks, inside the tick: an observer must be quick, and is meant for
/// runs on a simulated clock ([`crate::ShowMode::Inline`]), not for a live show.
pub trait TickObserver: Send {
    /// `node` published `frame` on output `port`: a pulled output at the end of its node's
    /// pull, a pushed output at the start of the tick.
    fn published(&mut self, node: &str, port: &str, frame: &Frame);
    /// `node`'s input `port` was filled with `frame`, before its pull.
    fn input(&mut self, node: &str, port: &str, frame: &Frame);
    /// `node`'s pull failed with `error` (or filling its inputs did).
    fn failed(&mut self, node: &str, error: &NodeError);
}

/// Pulls sinks, and holds the frames that flow between nodes.
///
/// For one tick: each due sink is pulled, which first pulls what feeds it (each node at most
/// once a tick), fills the node's input ports from the frames its sources published, and runs
/// its `pull`. A back edge (one that closes a cycle, or any edge into a feedback port) reads
/// the frame its source had published when the tick started. Its source is pulled in the same
/// tick after the node it feeds has run, even when nothing else pulls it, so its frame is
/// ready for the next tick.
///
/// Frames become visible when the executor publishes them: a pulled output at the end of its
/// node's pull, a pushed output at the start of each tick, so every reader in a tick sees the
/// same pushed frame.
///
/// A listener ([`rasl_graph::Node::listens`]) is no part of that: no sink reaches it, and it
/// pulls nothing. It runs once at the end of every tick with the frames published by then.
pub struct Executor {
    /// Per-node pull counts and errors.
    pub monitor: NodeMonitor,
    /// Tick latency, pull durations and dropped ticks.
    pub timing: TimingStats,
    max_consecutive_errors: Option<u32>,
    /// Nodes no longer pulled because they kept failing.
    pub disabled: BTreeSet<String>,
    /// Nodes a plan update added or restarted whose start failed; not pulled until a retry
    /// starts them.
    pub unstarted: BTreeSet<String>,
    /// The last frame each output published, by (node id, port).
    pub latest: HashMap<PortKey, Frame>,
    previous: HashMap<PortKey, Frame>,
    late: VecDeque<Arc<str>>,
    pulled_this_tick: HashSet<Arc<str>>,
    /// Nodes whose pull ran this tick, in the order they ran.
    pub(crate) ran_this_tick: Vec<Arc<str>>,
    routing: Routing,
    /// The show's ends of the push slots.
    pub(crate) pushes: PushIntake,
    /// The sink pull being traced, reused from pull to pull.
    trace: TickTrace,
    /// Told of every frame published or read and every failed pull ([`TickObserver`]).
    /// `None` (the default) costs nothing.
    pub observer: Option<Box<dyn TickObserver>>,
    /// Where frames go that would be freed if dropped here.
    pub(crate) trash: Trash,
    /// Buffer fallbacks of the nodes swapped out, so the count never falls.
    pub(crate) retired_fallbacks: u64,
    /// Sink inputs fading from the frame they held before a plan update ([`crate::fade`]).
    pub(crate) fades: FadeSet,
    /// Each show clock's time at this tick ([`crate::clocks`]).
    pub(crate) clocks: ShowClocks,
    /// The clocks that follow a node's output live, read at the end of every tick.
    pub(crate) clock_inputs: Vec<rasl_graph::ClockInput>,
}

impl std::fmt::Debug for Executor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Executor")
            .field("disabled", &self.disabled)
            .field("unstarted", &self.unstarted)
            .field("latest", &self.latest.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Executor {
    /// An executor. A node whose pull fails
    /// `max_consecutive_errors` times in a row is disabled, unless it sets its own limit;
    /// `None` or 0 never disables.
    pub(crate) fn new(
        max_consecutive_errors: Option<u32>,
        pushes: PushIntake,
        trash: Trash,
    ) -> Self {
        Self {
            monitor: NodeMonitor::new(),
            timing: TimingStats::default(),
            max_consecutive_errors,
            disabled: BTreeSet::new(),
            unstarted: BTreeSet::new(),
            latest: HashMap::new(),
            previous: HashMap::new(),
            late: VecDeque::new(),
            pulled_this_tick: HashSet::new(),
            ran_this_tick: Vec::new(),
            routing: Routing::default(),
            pushes,
            trace: TickTrace::new(0, "", 0.0),
            observer: None,
            trash,
            retired_fallbacks: 0,
            fades: FadeSet::default(),
            clocks: ShowClocks::default(),
            clock_inputs: Vec::new(),
        }
    }

    /// Take routing tables worked out beforehand ([`Routing::new`]).
    /// Returns the tables it replaces, to free off the show thread.
    pub(crate) fn install(&mut self, routing: Routing) -> Routing {
        if routing.back_edges > 0 {
            tracing::info!(count = routing.back_edges, "back_edges_found");
        }
        // The old plan's back edges are not the new one's
        for (_, frame) in self.previous.drain() {
            self.trash.discard(frame);
        }
        // The new routing's input programs count afresh
        self.retired_fallbacks += self.routing.fallbacks();
        std::mem::replace(&mut self.routing, routing)
    }

    /// Fallback allocations of the current input programs.
    pub(crate) fn input_fallbacks(&self) -> u64 {
        self.routing.fallbacks()
    }

    /// Start a tick: nothing computed in an earlier tick is this tick's, and what pushed
    /// outputs produced since the last tick is published.
    ///
    /// `now` is the tick's time on the runtime's clock: jitter buffers publish what has
    /// fallen due by then.
    pub fn begin_tick(&mut self, nodes: &mut NodeMap, now: f64) {
        self.clear_tick();
        // Outputs published at this tick start, for the observer (only kept when one is set)
        let mut published: Vec<PortKey> = Vec::new();
        // Frames pushed outputs were given in a pull, then those pushed since: later wins
        let Routing {
            pushed_nodes,
            heard,
            ..
        } = &mut self.routing;
        for id in pushed_nodes.iter() {
            let Some(runtime) = nodes.get_mut(id) else {
                continue;
            };
            for slot in runtime.ports.outputs.iter_mut().filter(|o| o.pushed) {
                if let Some(frame) = slot.buffers.publish() {
                    heard.published(&slot.key);
                    if self.observer.is_some() {
                        published.push(slot.key.clone());
                    }
                    if let Some(old) = self.latest.insert(slot.key.clone(), frame) {
                        self.trash.discard(old);
                    }
                }
            }
        }
        // The frame a push replaces goes back to its slot, to be freed off this thread
        let latest = &mut self.latest;
        let trash = &mut self.trash;
        let observing = self.observer.is_some();
        self.pushes.take(
            now,
            |key, frame| {
                heard.published(key);
                if observing {
                    published.push(key.clone());
                }
                match latest.get_mut(key) {
                    Some(held) => Some(std::mem::replace(held, frame)),
                    None => latest.insert(key.clone(), frame),
                }
            },
            |frame| trash.discard(frame),
        );
        // The observer sees what each output publishes: the last frame given to it
        if let Some(observer) = self.observer.as_deref_mut() {
            let mut seen = HashSet::new();
            for key in published.iter().rev() {
                if seen.insert(key) {
                    if let Some(frame) = self.latest.get(key) {
                        observer.published(&key.0, &key.1, frame);
                    }
                }
            }
        }
        // What back edges read this tick: last tick's frames, in a map kept from tick to tick
        for key in &self.routing.back_ports {
            let old = match self.latest.get(key) {
                Some(frame) => match self.previous.get_mut(key) {
                    Some(held) => Some(std::mem::replace(held, frame.clone())),
                    None => self.previous.insert(key.clone(), frame.clone()),
                },
                None => self.previous.remove(key),
            };
            if let Some(old) = old {
                self.trash.discard(old);
            }
        }
    }

    fn clear_tick(&mut self) {
        self.pulled_this_tick.clear();
        self.late.clear();
        self.ran_this_tick.clear();
        self.routing.heard.clear();
    }

    /// After a plan update stopped these nodes: nothing computed for the old plan may leak
    /// into the new one. Kept nodes keep their frames, and nothing is published until the
    /// next tick starts.
    pub fn forget<S: AsRef<str>>(&mut self, node_ids: impl IntoIterator<Item = S> + Clone) {
        self.clear_tick();
        // No set is built: this runs on the show thread at a swap
        let gone = |id: &str| node_ids.clone().into_iter().any(|s| s.as_ref() == id);
        self.latest.retain(|(node, _), _| !gone(node));
        self.disabled.retain(|id| !gone(id));
        self.unstarted.retain(|id| !gone(id));
    }

    /// The frame `target`'s input reads from `node`'s `port`. The key is built from the
    /// edge's own ids (reference counts only); a port no edge names is looked up the slow way.
    fn resolve(&self, target: &str, node: &str, port: &str, back: bool) -> Option<Frame> {
        let edge = self.routing.incoming.get(target).and_then(|edges| {
            edges
                .iter()
                .find(|(e, _, _)| &*e.source == node && &*e.source_port == port)
        });
        let key = match edge {
            Some((e, _, _)) => (Arc::clone(&e.source), Arc::clone(&e.source_port)),
            None => (Arc::<str>::from(node), Arc::<str>::from(port)),
        };
        if back {
            self.previous.get(&key).cloned()
        } else {
            self.latest.get(&key).cloned()
        }
    }

    /// At the end of a tick: pull each live rate input's node (if this tick has not), and
    /// hand the first value of its output to its clock for the next tick (one tick of
    /// latency, which also defines loops between clocks). Allocates nothing.
    pub(crate) fn read_clock_inputs(&mut self, nodes: &mut NodeMap, tick: &TickContext) {
        for i in 0..self.clock_inputs.len() {
            let (clock, node) = (
                self.clock_inputs[i].clock,
                Arc::clone(&self.clock_inputs[i].node),
            );
            // A failure is the node's, recorded like any pull's. A node that failed, is
            // disabled or never started gives its clock no input
            let pulled = self.pull_node(nodes, &node, tick).is_ok();
            let live =
                pulled && !self.disabled.contains(&*node) && !self.unstarted.contains(&*node);
            let port = Arc::clone(&self.clock_inputs[i].port);
            let value = self
                .latest
                .get(&(node, port))
                .filter(|_| live)
                .and_then(|frame| frame.payload().as_matrix())
                .and_then(|m| m.data().iter().next().copied())
                .map(f64::from);
            self.clocks.feed(clock, value);
        }
    }

    /// At the very end of a tick: run each listener with the newest frame each of its sources
    /// has published. Runs no other node, whatever a listener reads. Allocates nothing.
    pub(crate) fn run_listeners(&mut self, nodes: &mut NodeMap, tick: &TickContext) {
        for i in 0..self.routing.listeners.len() {
            let id = Arc::clone(&self.routing.listeners[i].id);
            if self.disabled.contains(&*id) || self.unstarted.contains(&*id) {
                continue;
            }
            if let Some(runtime) = nodes.get_mut(&id) {
                for (port, sources) in &self.routing.listeners[i].inputs {
                    if let Some(slot) = runtime.ports.input_mut(port) {
                        slot.updated = sources.iter().any(|key| self.routing.heard.has(key));
                    }
                }
                // A failure is the listener's own, recorded like any pull's
                let _ = self.run_node(nodes, &id, tick, true);
            }
        }
    }

    /// Pull a sink and everything upstream of it, for `tick`.
    pub fn pull_sink(&mut self, nodes: &mut NodeMap, sink_id: &str, tick: &TickContext, now: f64) {
        self.note_interval(sink_id, tick, now);
        let started = Instant::now();
        let sink: Arc<str> = nodes
            .get_key_value(sink_id)
            .map_or_else(|| sink_id.into(), |(id, _)| Arc::clone(id));
        self.trace.restart(tick.tick, &sink, 0.0);
        let result = self.pull_node(nodes, &sink, tick);
        // Back-edge sources of the nodes that ran, even if the sink's pull failed
        self.pull_late(nodes, tick);
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        match result {
            Ok(()) => {
                let timing = &mut self.timing;
                if let Some(samples) = timing.pull_duration_samples.get_mut(sink_id) {
                    push_sample(samples, elapsed_ms);
                }
                let trace = &mut self.trace;
                trace.finalize(elapsed_ms / 1000.0);
                if trace.total_ms > timing.slow_tick_threshold_ms {
                    tracing::warn!(
                        tick = trace.tick,
                        sink = %trace.sink_id,
                        total_ms = trace.total_ms,
                        nodes = ?trace.node_timings,
                        "slow_tick_trace"
                    );
                }
            }
            Err(NodeFailed(failed)) => {
                tracing::debug!(sink = sink_id, failed_node = %failed, "pull_abandoned");
            }
        }
    }

    fn note_interval(&mut self, sink_id: &str, tick: &TickContext, now: f64) {
        let timing = &mut self.timing;
        let target_time = tick.wall_time;
        if let Some(last_pull) = timing.sink_last_pull.get(sink_id).copied() {
            let actual = now - last_pull;
            let target = timing
                .sink_target_interval
                .get(sink_id)
                .copied()
                .unwrap_or(0.0);
            if target > 0.0 {
                let error_ms = (actual - target) * 1000.0;
                let threshold_ms = target * 200.0;
                if error_ms.abs() > threshold_ms {
                    let scheduled_ms = timing
                        .sink_last_target_time
                        .get(sink_id)
                        .map(|last| (target_time - last) * 1000.0);
                    if error_ms > 0.0 {
                        tracing::warn!(sink = sink_id, actual_interval_ms = actual * 1000.0, target_interval_ms = target * 1000.0, error_ms, threshold_ms, tick = tick.tick, tick_latency_ms = (now - target_time) * 1000.0, scheduled_interval_ms = ?scheduled_ms, "frame_interval_late");
                    } else {
                        tracing::info!(sink = sink_id, actual_interval_ms = actual * 1000.0, target_interval_ms = target * 1000.0, error_ms, threshold_ms, tick = tick.tick, tick_latency_ms = (now - target_time) * 1000.0, scheduled_interval_ms = ?scheduled_ms, "frame_interval_early");
                    }
                }
            }
        }
        set_by_name(&mut timing.sink_last_pull, sink_id, now);
        set_by_name(&mut timing.sink_last_target_time, sink_id, target_time);
    }

    /// Pull the back-edge sources of every node run so far this tick that are not yet
    /// pulled, and theirs in turn. One that fails is recorded against itself and does not
    /// stop the rest: its frame is for the next tick.
    fn pull_late(&mut self, nodes: &mut NodeMap, tick: &TickContext) {
        while let Some(source) = self.late.pop_front() {
            if self.pulled_this_tick.contains(&source) {
                continue;
            }
            if let Err(NodeFailed(failed)) = self.pull_node(nodes, &source, tick) {
                tracing::debug!(node_id = %source, failed_node = %failed, "back_edge_source_failed");
            }
        }
    }

    pub(crate) fn node_failed(
        &mut self,
        nodes: &NodeMap,
        id: &Arc<str>,
        error: &NodeError,
        cause: FailureCause,
        time: PullTime,
    ) {
        if let Some(observer) = self.observer.as_deref_mut() {
            observer.failed(id, error);
        }
        let consecutive = self.monitor.record_failure(id, error, time.whole_ms());
        if consecutive == 1 {
            tracing::error!(node_id = %id, error = %error, "pull_failed");
        }
        let runtime = nodes.get(id);
        let own = runtime.and_then(|r| r.node.max_consecutive_errors());
        let limit = own.or(self.max_consecutive_errors).unwrap_or(0);
        let disabled = limit > 0 && consecutive >= limit;
        if let Some(runtime) = runtime {
            let kind = if disabled {
                NodeEventKind::Disabled
            } else {
                NodeEventKind::Failed
            };
            runtime.cell.meters.pulled(time.whole, time.inputs);
            runtime.cell.pull_failed(cause);
            runtime.record(kind, consecutive);
        }
        if disabled {
            self.disabled.insert(id.to_string());
            tracing::error!(node_id = %id, consecutive_failures = consecutive, threshold = limit, "node_disabled_due_to_errors");
        }
    }

    /// Pull a node after pulling what feeds it.
    fn pull_node(
        &mut self,
        nodes: &mut NodeMap,
        id: &Arc<str>,
        tick: &TickContext,
    ) -> Result<(), NodeFailed> {
        if !self.pulled_this_tick.insert(Arc::clone(id)) {
            return Ok(());
        }
        // A disabled node is not pulled and pulls nothing: its readers go on with the last
        // frames it wrote. Nor is one whose start failed: it has written nothing
        if self.disabled.contains(&**id) || self.unstarted.contains(&**id) {
            return Ok(());
        }
        if !nodes.contains_key(id) {
            return Ok(());
        }

        // Upstream first (not over back edges, nor pushed outputs: read as last written)
        let upstream = self.routing.incoming.get(id).map_or(0, Vec::len);
        for i in 0..upstream {
            let (edge, back, pushed) = &self.routing.incoming[id][i];
            if *back || *pushed {
                continue;
            }
            let source = Arc::clone(&edge.source);
            let pulled = self.pull_node(nodes, &source, tick);
            if pulled.is_err() {
                if let Some(runtime) = nodes.get(id) {
                    runtime.cell.meters.abandoned();
                }
            }
            pulled?;
        }
        self.run_node(nodes, id, tick, false)
    }

    /// Fill a node's inputs from what its sources have published, run its pull and publish
    /// what it wrote. `listening`: a listener's inputs are recorded as published, so no fade
    /// touches them, and which of them are new is already set.
    fn run_node(
        &mut self,
        nodes: &mut NodeMap,
        id: &Arc<str>,
        tick: &TickContext,
        listening: bool,
    ) -> Result<(), NodeFailed> {
        let started = Instant::now();
        let mut inputs = Duration::ZERO;
        // Fill each input port; a frame the port cannot take fails the node
        if let Some(mut programs) = self.routing.programs.remove(id) {
            let mut failure = None;
            {
                let runtime = nodes.get_mut(id).expect("checked");
                for (port, program) in programs.iter_mut() {
                    let populated =
                        catch(|| program.populate(&|n, p, b| self.resolve(id, n, p, b)))
                            .map_err(|m| (FailureCause::Panic, panicked(&m)))
                            .and_then(|r| r.map_err(|e| (FailureCause::Input, e)));
                    match populated {
                        Ok(mut frame) => {
                            // A sink input fading after a plan update takes the mix instead
                            if let Some(f) = frame
                                .as_ref()
                                .filter(|_| !listening && self.fades.running > 0)
                            {
                                if let Some(blended) = self.fades.apply(id, port, f, tick.t) {
                                    if let Some(raw) = frame.replace(blended) {
                                        self.trash.discard(raw);
                                    }
                                }
                            }
                            if let (Some(observer), Some(f)) =
                                (self.observer.as_deref_mut(), frame.as_ref())
                            {
                                observer.input(id, port, f);
                            }
                            if let Some(slot) = runtime.ports.input_mut(port) {
                                if !listening {
                                    slot.updated = frame.is_some();
                                }
                                if let Some(old) = std::mem::replace(&mut slot.frame, frame) {
                                    self.trash.discard(old);
                                }
                            }
                        }
                        Err(error) => {
                            failure = Some(error);
                            break;
                        }
                    }
                }
            }
            self.routing.programs.insert(Arc::clone(id), programs);
            inputs = started.elapsed();
            if let Some((cause, error)) = failure {
                let time = PullTime {
                    whole: inputs,
                    inputs,
                };
                self.node_failed(nodes, id, &error, cause, time);
                return Err(NodeFailed(Arc::clone(id)));
            }
        }

        let runtime = nodes.get_mut(id).expect("checked");
        if runtime.node.has_pull() {
            // This node's own dt: tick time since it last ran. A node shared by sinks of
            // different rates runs whenever any of them is due, so dt varies
            let dt = (tick.wall_time - runtime.last_invoke_time).max(0.0);
            runtime.last_invoke_time = tick.wall_time;
            // Its clock was resolved to a table slot at install: an index, no lookup
            let clock = runtime.show_clock;
            let entry = self.clocks.entry(clock);
            let show = if entry.root_chain {
                // A chain that inherits to the root is the wall clock, and its dt today's
                // dt, bit for bit
                ShowTime {
                    t: tick.t,
                    dt,
                    rate: 1.0,
                    clock,
                }
            } else {
                // Its first pull has no last show time: its wall dt at the clock's rate now
                let show_dt = if runtime.last_show.is_finite() {
                    (entry.time.s - runtime.last_show).max(0.0)
                } else {
                    dt * entry.time.rate
                };
                ShowTime {
                    t: entry.time.s,
                    dt: show_dt,
                    rate: entry.time.rate,
                    clock,
                }
            };
            runtime.last_show = show.t;
            let node_tick = tick.for_node(dt, show);
            let mut io = NodeIo {
                ports: &mut runtime.ports,
            };
            // A panic is the node failing, as an exception is in Python
            let result = catch(|| runtime.node.pull(&node_tick, &mut io))
                .map_err(|m| (FailureCause::Panic, panicked(&m)))
                .and_then(|r| r.map_err(|e| (FailureCause::Pull, e)));
            if let Err((cause, error)) = result {
                // What the failed pull produced is never published (rasl-v1e)
                Self::settle_outputs(
                    &mut runtime.ports,
                    &mut self.latest,
                    &mut self.routing.heard,
                    &mut self.trash,
                    false,
                    None,
                );
                let time = PullTime {
                    whole: started.elapsed(),
                    inputs,
                };
                self.node_failed(nodes, id, &error, cause, time);
                return Err(NodeFailed(Arc::clone(id)));
            }
        }

        let time = PullTime {
            whole: started.elapsed(),
            inputs,
        };
        let pull_ms = time.whole_ms();
        runtime.cell.meters.pulled(time.whole, time.inputs);
        let ended = self.monitor.record_success(id, pull_ms);
        if ended > 0 {
            if let Some(runtime) = nodes.get(id) {
                runtime.record(NodeEventKind::Recovered, ended);
            }
        }
        self.trace.add_node(id, pull_ms);
        {
            let samples = &mut self.timing.node_duration_samples;
            if !samples.contains_key(&**id) {
                samples.insert(id.to_string(), VecDeque::new());
            }
            push_sample(samples.get_mut(&**id).expect("inserted above"), pull_ms);
        }

        let runtime = nodes.get_mut(id).expect("checked");
        Self::settle_outputs(
            &mut runtime.ports,
            &mut self.latest,
            &mut self.routing.heard,
            &mut self.trash,
            true,
            self.observer.as_deref_mut(),
        );
        self.ran_this_tick.push(Arc::clone(id));
        if let Some(sources) = self.routing.back_sources.get(id) {
            self.late.extend(sources.iter().cloned());
        }
        Ok(())
    }

    /// After a pull: publish what it wrote or committed (a pushed output's at the start of
    /// the next tick), or drop it if the pull failed. What was committed before a buffer was
    /// acquired again and not committed is incomplete, and dropped too. A dropped frame is
    /// no output's previous one: the next pull's previous is the last published frame.
    fn settle_outputs(
        ports: &mut NodePorts,
        latest: &mut HashMap<PortKey, Frame>,
        heard: &mut Heard,
        trash: &mut Trash,
        publish: bool,
        mut observer: Option<&mut (dyn TickObserver + 'static)>,
    ) {
        for slot in &mut ports.outputs {
            if !publish {
                slot.buffers.clear();
            } else if !slot.pushed {
                if let Some(frame) = slot.buffers.publish() {
                    heard.published(&slot.key);
                    if let Some(observer) = observer.as_deref_mut() {
                        observer.published(&slot.key.0, &slot.key.1, &frame);
                    }
                    if let Some(old) = latest.insert(slot.key.clone(), frame) {
                        trash.discard(old);
                    }
                }
            }
            // A pushed output's pending frame waits for the next tick start
        }
    }
}
