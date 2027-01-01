//! Node lifecycle: each node's ports and context, starting it, stopping it, and telling its
//! ports how the plan connects them. A port of `runtime/lifecycle.py`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Instant;

use rasl_graph::{Node, NodeContext, NodeCount, NodeError, OutputBuffers, Pusher};
use rasl_signal::{Frame, PayloadType};
use tokio::task::AbortHandle;

use crate::clock::Clock;
use crate::ledger::{Ledger, NodeCell, NodeEventKind};
use crate::plan::{PortKey, RunPlan};
use crate::push::PushHub;
use crate::resources::ResourceRegistry;
use crate::timing::NodeSet;
use rasl_graph::mailbox::Bell;

/// One output port's state.
#[derive(Debug)]
pub(crate) struct OutSlot {
    pub(crate) name: Arc<str>,
    pub(crate) key: PortKey,
    /// Published at the start of each tick, not at the end of its node's pull.
    pub(crate) pushed: bool,
    /// The push slot of a pushed output.
    pub(crate) push_slot: Option<usize>,
    /// The type the running plan gives this output.
    pub(crate) carries: Option<&'static PayloadType>,
    /// The type its spec produces, resolved once (`None`: not registered, takes any).
    pub(crate) produces: Option<&'static PayloadType>,
    /// The output's buffers, and what the node wrote or committed in this pull (published
    /// at the end of the pull, or at the start of the next tick for a pushed output).
    pub(crate) buffers: OutputBuffers,
}

impl OutSlot {
    /// Columns per element of a buffer acquired on this output: its type's, else 1 (as
    /// Python's `OutputPort.acquire`); `None` when its type is not known. The type is the
    /// one the plan carries (Python reads the spec's and takes `components=` per call;
    /// the Rust `acquire` has no such argument, so an output whose type follows an input
    /// gets that input's width).
    pub(crate) fn width(&self) -> Option<usize> {
        self.carries.map(|t| t.components.unwrap_or(1))
    }

    /// Whether a frame of `ty` may be committed here (`OutputPortSpec::accepts_payload_type`,
    /// with the produced type resolved beforehand), or `ty` is the type the plan carries
    /// here (an output that keeps its input's model, such as a twinkle's, carries a type
    /// its spec does not name).
    pub(crate) fn accepts(&self, ty: &'static PayloadType) -> bool {
        self.produces
            .is_none_or(|produced| produced.is_compatible_with(ty))
            || self
                .carries
                .is_some_and(|carried| std::ptr::eq(carried, ty))
    }
}

/// One input port's state.
#[derive(Debug)]
pub(crate) struct InSlot {
    pub(crate) name: Arc<str>,
    pub(crate) frame: Option<Frame>,
    /// Whether a source published this tick, for a listener; whether it was filled, for any
    /// other node ([`rasl_graph::PortIo::updated`]).
    pub(crate) updated: bool,
    pub(crate) connected: bool,
}

/// A node's ports, as the runtime keeps them.
#[derive(Debug, Default)]
pub(crate) struct NodePorts {
    pub(crate) inputs: Vec<InSlot>,
    pub(crate) outputs: Vec<OutSlot>,
}

impl NodePorts {
    fn for_node(id: &Arc<str>, node: &dyn Node, hub: &PushHub) -> Self {
        let pull_less = !node.has_pull();
        let pushed: Vec<PortKey> = node
            .outputs()
            .iter()
            .filter(|(_, spec)| pull_less || spec.pushed)
            .map(|(name, _)| (Arc::clone(id), name.into()))
            .collect();
        // A jitter buffer is one group over all the node's pushed outputs
        let mut group = match node.push_jitter() {
            Some(spec) if !pushed.is_empty() => hub.allocate_group(pushed, spec).into_iter(),
            _ => Vec::new().into_iter(),
        };
        let jittered = group.len() > 0;
        Self {
            inputs: node
                .inputs()
                .names()
                .map(|name| InSlot {
                    name: name.into(),
                    frame: None,
                    updated: false,
                    connected: false,
                })
                .collect(),
            outputs: node
                .outputs()
                .iter()
                .map(|(name, spec)| {
                    let key: PortKey = (Arc::clone(id), name.into());
                    let pushed = pull_less || spec.pushed;
                    OutSlot {
                        name: name.into(),
                        push_slot: pushed.then(|| {
                            if jittered {
                                group.next().expect("one group slot per pushed output")
                            } else {
                                hub.allocate(key.clone())
                            }
                        }),
                        key,
                        pushed,
                        carries: spec.produces.resolve(),
                        produces: spec.produces.resolve(),
                        buffers: OutputBuffers::default(),
                    }
                })
                .collect(),
        }
    }

    pub(crate) fn input_mut(&mut self, port: &str) -> Option<&mut InSlot> {
        self.inputs.iter_mut().find(|s| &*s.name == port)
    }

    pub(crate) fn output_mut(&mut self, port: &str) -> Option<&mut OutSlot> {
        self.outputs.iter_mut().find(|s| &*s.name == port)
    }
}

/// A node, its ports, and its runtime state (Python's `NodeRuntime`).
pub struct NodeRuntime {
    /// The node.
    pub node: Box<dyn Node>,
    pub(crate) ports: NodePorts,
    /// Its context, once started.
    pub(crate) ctx: Option<NodeContext>,
    /// The tick time the node last ran at (its start time before its first run).
    pub last_invoke_time: f64,
    /// The show time it last ran at, on [`NodeRuntime::show_clock`]; NaN before its first.
    pub(crate) last_show: f64,
    /// The clock it runs on: its graph's, the plan's [`RunPlan::clock_of`], set by
    /// [`bind_ports`] at install and at every swap (an update can renumber clocks, never
    /// move a kept node to another).
    pub(crate) show_clock: rasl_graph::ClockId,
    /// The transition of its last in-place update, while Settle may still ask it whether
    /// it is easing ([`crate::settle`]); 0 once it is done (or never updated).
    pub(crate) ease_seconds: f64,
    /// The wall time past which its ease no longer holds SETTLED: the first tick Settle saw
    /// it fading after that update, plus `ease_seconds`. NaN until then.
    pub(crate) ease_ends_by: f64,
    /// The update that started its ease.
    pub(crate) eased_by: crate::update::Generation,
    /// Its background tasks; aborted when it stops.
    background: Arc<Mutex<Vec<AbortHandle>>>,
    /// Set once the node is stopped, so stopping it again does nothing.
    pub stopped: bool,
    /// Its account in the runtime's ledger: its latest event and live background tasks.
    pub(crate) cell: Arc<NodeCell>,
}

impl std::fmt::Debug for NodeRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeRuntime")
            .field("node", &self.node.id())
            .field("started", &self.started())
            .field("stopped", &self.stopped)
            .finish()
    }
}

/// A started node dropped without [`stop_node`] is a bug in the runtime: say so, and end its
/// background tasks, which dropping their handles would not.
impl Drop for NodeRuntime {
    fn drop(&mut self) {
        if self.started() {
            tracing::error!(node_id = %self.node.id(), "node_dropped_unstopped");
        }
        if let Ok(mut handles) = self.background.lock() {
            for handle in handles.drain(..) {
                handle.abort();
            }
        }
    }
}

impl NodeRuntime {
    pub(crate) fn new(id: &Arc<str>, node: Box<dyn Node>, hub: &PushHub, ledger: &Ledger) -> Self {
        let ports = NodePorts::for_node(id, node.as_ref(), hub);
        Self {
            node,
            ports,
            ctx: None,
            last_invoke_time: 0.0,
            last_show: f64::NAN,
            show_clock: rasl_graph::ClockId::SHOW,
            ease_seconds: 0.0,
            ease_ends_by: f64::NAN,
            eased_by: crate::update::Generation::START,
            background: Arc::default(),
            stopped: false,
            cell: ledger.enter(id),
        }
    }

    /// Which object of its id this is: a restart makes a new object with a higher instance
    /// ([`crate::NodeEvent::instance`]).
    pub fn instance(&self) -> u64 {
        self.cell.instance()
    }

    /// Record that `kind` happened to the node, for the runtime's event subscribers.
    pub(crate) fn record(&self, kind: NodeEventKind, consecutive_failures: u32) {
        self.cell.record(kind, consecutive_failures);
    }

    /// The node's push slots.
    pub(crate) fn push_slots(&self) -> impl Iterator<Item = usize> + '_ {
        self.ports.outputs.iter().filter_map(|o| o.push_slot)
    }

    /// Free this node's push slots: pushes to them from now on go nowhere.
    pub(crate) fn free_push_slots(&self, hub: &PushHub) {
        for slot in self.push_slots() {
            hub.free(slot);
        }
    }

    /// Whether the node was started and not stopped since.
    pub fn started(&self) -> bool {
        self.ctx.is_some() && !self.stopped
    }

    /// The frame an input port holds now: what its last good fill gave it. A fill that
    /// fails (a source's payload the port cannot take) leaves it as it was.
    pub fn input(&self, port: &str) -> Option<&Frame> {
        self.ports
            .inputs
            .iter()
            .find(|s| &*s.name == port)
            .and_then(|s| s.frame.as_ref())
    }
}

/// Every node object the runtime holds, started or not, by id.
pub type NodeMap = HashMap<Arc<str>, NodeRuntime>;

impl NodeSet for NodeMap {
    fn node(&self, id: &str) -> Option<&dyn Node> {
        self.get(id).map(|r| r.node.as_ref())
    }
}

/// Tell every node's ports how the plan connects them, and which type each output carries,
/// and every node which clock slot it reads. Run at start and after every plan update: a
/// node that keeps running may have gained or lost connections, and its clock's slot may
/// have moved. A port that lost its last connection stops handing out its frame.
pub(crate) fn bind_ports(plan: &RunPlan, nodes: &mut NodeMap) {
    let mut wired: HashMap<&str, Vec<&str>> = HashMap::new();
    for edge in plan.edges() {
        wired
            .entry(&edge.target)
            .or_default()
            .push(&edge.target_port);
    }
    for id in &plan.topological_order {
        let Some(runtime) = nodes.get_mut(id) else {
            continue;
        };
        runtime.show_clock = plan.clock_of(id);
        let ports = wired.get(&**id);
        for input in &mut runtime.ports.inputs {
            let connected = ports.is_some_and(|p| p.contains(&&*input.name));
            if input.connected && !connected {
                input.frame = None;
            }
            input.connected = connected;
        }
        let outputs = runtime.node.outputs();
        for output in &mut runtime.ports.outputs {
            output.carries = plan
                .output_types
                .get(&output.key)
                .copied()
                .or_else(|| outputs.get(&output.name).and_then(|s| s.produces.resolve()));
        }
    }
}

/// A node's background task, with every poll of it timed into the node's account.
struct Metered<'a> {
    task: rasl_graph::BackgroundTask,
    cell: &'a NodeCell,
}

impl Future for Metered<'_> {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let started = Instant::now();
        let polled = self.task.as_mut().poll(cx);
        self.cell.meters.polled(started.elapsed());
        polled
    }
}

/// Give a node its context and start it. The node counts as started before its `start`
/// runs, so one whose start fails is still stopped.
pub(crate) async fn start_node(
    plan: &RunPlan,
    nodes: &mut NodeMap,
    id: &Arc<str>,
    resources: &Arc<ResourceRegistry>,
    clock: &Arc<dyn Clock>,
    hub: &Arc<PushHub>,
    bell: &Bell,
) -> Result<(), NodeError> {
    let runtime = nodes
        .get_mut(id)
        .ok_or_else(|| NodeError::new(format!("no node {id:?}")))?;
    let background = Arc::clone(&runtime.background);
    let cell = Arc::clone(&runtime.cell);
    let node_id = Arc::clone(id);
    let reported = Arc::clone(&cell);
    let pushers: HashMap<Arc<str>, Pusher> = runtime
        .ports
        .outputs
        .iter()
        .filter_map(|o| {
            let pusher = hub.pusher(o.push_slot?);
            let pushed = cell.meters.pushed.clone();
            Some((Arc::clone(&o.name), pusher.counted(pushed)))
        })
        .collect();
    if !pushers.is_empty() {
        cell.meters
            .report(NodeCount::FramesPushed, cell.meters.pushed.clone());
    }
    let ctx_clock = Arc::clone(clock);
    let ctx = NodeContext::new(
        Arc::clone(id),
        Arc::clone(resources) as Arc<dyn rasl_graph::Resources>,
        plan.wiring(id),
        move |task| {
            // A panicking background task is logged; it ends only that task. The task is
            // counted until its future is dropped (finished, or aborted at stop)
            let node_id = Arc::clone(&node_id);
            let counted = cell.task_started();
            let metered = Arc::clone(&cell);
            let task = async move {
                let _counted = counted;
                let task = Metered {
                    task,
                    cell: &metered,
                };
                if let Err(message) = crate::panic::catch_async(task).await {
                    metered.meters.task_panicked();
                    tracing::error!(node_id = %node_id, error = %message, "node_task_panicked");
                }
            };
            let handle = tokio::spawn(task).abort_handle();
            background.lock().expect("background lock").push(handle);
        },
        move |port| pushers.get(port).cloned(),
    )
    .with_clock(Arc::new(move || ctx_clock.now()))
    .with_bell(bell.clone())
    .with_report(move |count, counter| reported.meters.report(count, counter));
    runtime.ctx = Some(ctx.clone());
    runtime.stopped = false;
    runtime.last_invoke_time = clock.now();
    crate::panic::catch_async(runtime.node.start(&ctx))
        .await
        .unwrap_or_else(|m| Err(crate::executor::panicked(&m)))?;
    runtime.record(NodeEventKind::Started, 0);
    tracing::debug!(node_id = %id, "node_started");
    Ok(())
}

/// Stop one started node, whatever its `stop` returns, and end its background tasks.
pub(crate) async fn stop_node(nodes: &mut NodeMap, id: &str) {
    let Some(runtime) = nodes.get_mut(id) else {
        return;
    };
    let Some(ctx) = runtime.ctx.clone() else {
        return;
    };
    if runtime.stopped {
        return;
    }
    runtime.stopped = true;
    let stopped = crate::panic::catch_async(runtime.node.stop(&ctx))
        .await
        .unwrap_or_else(|m| Err(crate::executor::panicked(&m)));
    runtime.record(NodeEventKind::Stopped, 0);
    match stopped {
        Ok(()) => tracing::debug!(node_id = %id, "node_stopped"),
        Err(e) => tracing::warn!(node_id = %id, error = %e, "node_stop_failed"),
    }
    for handle in runtime
        .background
        .lock()
        .expect("background lock")
        .drain(..)
    {
        handle.abort();
    }
}

/// Stop every node, downstream first, then any started node `plan` does not name.
pub(crate) async fn stop_all(plan: &RunPlan, nodes: &mut NodeMap) {
    for id in plan.topological_order.iter().rev() {
        stop_node(nodes, id).await;
    }
    let rest: Vec<Arc<str>> = nodes
        .iter()
        .filter(|(id, r)| r.started() && !plan.contains(id))
        .map(|(id, _)| Arc::clone(id))
        .collect();
    for id in rest {
        stop_node(nodes, &id).await;
    }
}
