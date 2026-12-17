//! Node lifecycle: each node's ports and context, starting it, stopping it, and telling its
//! ports how the plan connects them. A port of `runtime/lifecycle.py`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rasl_graph::{Node, NodeContext, NodeError, Pusher};
use rasl_signal::{Frame, PayloadType};
use tokio::task::AbortHandle;

use crate::plan::{PortKey, RunPlan};
use crate::resources::{ResourceHolder, ResourceRegistry};
use crate::timing::NodeSet;

/// One output port's state.
#[derive(Debug)]
pub(crate) struct OutSlot {
    pub(crate) name: Arc<str>,
    pub(crate) key: PortKey,
    /// Published at the start of each tick, not at the end of its node's pull.
    pub(crate) pushed: bool,
    /// What the node wrote in this pull (a pulled output).
    pub(crate) pending: Option<Frame>,
    /// What was written outside a pull, or to a pushed output (published next tick).
    pub(crate) push: Arc<Mutex<Option<Frame>>>,
    /// The type the running plan gives this output.
    pub(crate) carries: Option<&'static PayloadType>,
    /// A published frame the node took back with `take_previous` this pull.
    pub(crate) taken: Option<Frame>,
}

/// One input port's state.
#[derive(Debug)]
pub(crate) struct InSlot {
    pub(crate) name: Arc<str>,
    pub(crate) frame: Option<Frame>,
    pub(crate) connected: bool,
}

/// A node's ports, as the runtime keeps them.
#[derive(Debug, Default)]
pub(crate) struct NodePorts {
    pub(crate) inputs: Vec<InSlot>,
    pub(crate) outputs: Vec<OutSlot>,
}

impl NodePorts {
    fn for_node(id: &Arc<str>, node: &dyn Node) -> Self {
        let pull_less = !node.has_pull();
        Self {
            inputs: node
                .inputs()
                .names()
                .map(|name| InSlot {
                    name: name.into(),
                    frame: None,
                    connected: false,
                })
                .collect(),
            outputs: node
                .outputs()
                .iter()
                .map(|(name, spec)| OutSlot {
                    name: name.into(),
                    key: (Arc::clone(id), name.into()),
                    pushed: pull_less || spec.pushed,
                    pending: None,
                    push: Arc::default(),
                    carries: spec.produces.resolve(),
                    taken: None,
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
    /// Its holds on shared resources, since it last started.
    pub(crate) holder: Option<Arc<ResourceHolder>>,
    /// The tick time the node last ran at (its start time before its first run).
    pub last_invoke_time: f64,
    /// Its background tasks; aborted when it stops.
    background: Arc<Mutex<Vec<AbortHandle>>>,
    /// Set once the node is stopped, so stopping it again does nothing.
    pub stopped: bool,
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

impl NodeRuntime {
    pub(crate) fn new(id: &Arc<str>, node: Box<dyn Node>) -> Self {
        let ports = NodePorts::for_node(id, node.as_ref());
        Self {
            node,
            ports,
            ctx: None,
            holder: None,
            last_invoke_time: 0.0,
            background: Arc::default(),
            stopped: false,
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

/// Tell every node's ports how the plan connects them, and which type each output carries.
/// Run at start and after every plan update: a node that keeps running may have gained or
/// lost connections. A port that lost its last connection stops handing out its frame.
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

/// Give a node its context and start it. The node counts as started before its `start`
/// runs, so one whose start fails is still stopped.
pub(crate) async fn start_node(
    plan: &RunPlan,
    nodes: &mut NodeMap,
    id: &Arc<str>,
    resources: &Arc<ResourceRegistry>,
    now: f64,
) -> Result<(), NodeError> {
    let runtime = nodes
        .get_mut(id)
        .ok_or_else(|| NodeError::new(format!("no node {id:?}")))?;
    let background = Arc::clone(&runtime.background);
    let node_id = Arc::clone(id);
    let pushers: HashMap<Arc<str>, Arc<Mutex<Option<Frame>>>> = runtime
        .ports
        .outputs
        .iter()
        .filter(|o| o.pushed)
        .map(|o| (Arc::clone(&o.name), Arc::clone(&o.push)))
        .collect();
    // Each start holds its resources through its own holder, so the node can never release
    // a hold it did not take
    let holder = Arc::new(ResourceHolder::new(Arc::clone(resources)));
    runtime.holder = Some(Arc::clone(&holder));
    let ctx = NodeContext::new(
        Arc::clone(id),
        holder,
        plan.wiring(id),
        move |task| {
            // A panicking background task is logged; it ends only that task
            let node_id = Arc::clone(&node_id);
            let task = async move {
                if let Err(message) = crate::panic::catch_async(task).await {
                    tracing::error!(node_id = %node_id, error = %message, "node_task_panicked");
                }
            };
            let handle = tokio::spawn(task).abort_handle();
            background.lock().expect("background lock").push(handle);
        },
        move |port| {
            pushers.get(port).map(|slot| {
                let slot = Arc::clone(slot);
                Pusher::new(move |frame| *slot.lock().expect("push lock") = Some(frame))
            })
        },
    );
    runtime.ctx = Some(ctx.clone());
    runtime.stopped = false;
    runtime.last_invoke_time = now;
    crate::panic::catch_async(runtime.node.start(&ctx))
        .await
        .unwrap_or_else(|m| Err(crate::executor::panicked(&m)))?;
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
    match stopped {
        Ok(()) => tracing::debug!(node_id = %id, "node_stopped"),
        Err(e) => tracing::warn!(node_id = %id, error = %e, "node_stop_failed"),
    }
    if let Some(holder) = &runtime.holder {
        let held = holder.held();
        if !held.is_empty() {
            let held: Vec<String> = held.iter().map(|(k, n)| format!("{k} x{n}")).collect();
            tracing::warn!(node_id = %id, resources = ?held, "node_stopped_holding_resources");
        }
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
