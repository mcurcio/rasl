//! The plan diff: the node key rule (which nodes stay, update in place or restart). Moved
//! from `rasl-app/src/reload.rs`; pure.
//!
//! The update is worked out from the two plans, node by node, by plan id:
//!
//! - a node only in the new plan is **added**, one only in the old is **removed**;
//! - a node whose type changed is **restarted** (a new object is started);
//! - a node whose type restarts when its wiring changes (`restart_on_wiring_change`) is
//!   **restarted** when the ports it has connected changed, inputs or outputs, whoever's
//!   `connect` line changed them (as Python). What a listener (`Node::listens`) reads counts
//!   only while nothing else reads the node's outputs, so connecting a recorder to a node
//!   whose outputs are in use leaves it running;
//! - a node whose settings changed is **updated**: the runtime gives them to the running
//!   node in place where its type can take them, else builds and starts a new one;
//! - a node whose incoming connections alone changed is **rerouted**, but an input of a node
//!   of a graph type (`tint/a`, the one plan node without settings) is **restarted**: it
//!   only passes frames on, and must not go on passing its old feed's last one;
//! - every other node keeps running untouched.
//!
//! A node's clock is its graph's, named by the graph's path, so a node keeps its clock for
//! as long as it keeps its id: moving a node into or out of a nested graph renames it, and
//! it is removed and added. Working the update out is linear in the nodes and edges.
//!
//! A change to the show clocks (a nested graph added or removed, a `clock` block's rate or
//! live input changed) goes to the runtime with the update, which applies the time model's
//! reload rules (`rasl_runtime::clocks`): a new clock starts at its parent's time, a kept
//! clock keeps its time, and a config rate edit eases over the transition and ends any
//! clock command's hold on that clock. A change outside the graphs that only applies at the
//! next start (the `ui` block, `runtime`'s `max_consecutive_errors` and `debug_frames`) is
//! applied to nothing and logged once by the reload task as `config_change_needs_restart`
//! ([`crate::settings::needs_restart`]), as in Python.
//!
//! Difference from Python, which compares each node's lines as printed: a node's
//! positional values are settings here, so changing one updates the node (in place when it
//! can) where Python restarts it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rasl_graph::Edge;
use rasl_runtime::{NamedNode, NewSettings, PlanUpdate, RunPlan};

/// A freshly built plan, ready to diff against the running one.
pub struct NextPlan {
    /// The plan.
    pub plan: RunPlan,
    /// Its node objects, none started.
    pub nodes: Vec<NamedNode>,
    /// Its `runtime { transition }`, in seconds.
    pub transition: f64,
}

/// The update that turns `running` into `next`, with `next`'s transition, or `None` when
/// neither a node nor a show clock changes (`next`'s node objects are then dropped,
/// unstarted). The update carries only the node objects it starts. Linear in the nodes,
/// edges and clocks of the two plans.
pub fn plan_update(running: &RunPlan, next: NextPlan) -> Option<PlanUpdate> {
    let NextPlan {
        plan,
        nodes: next_nodes,
        transition,
    } = next;
    let new = &plan;
    let clocks_changed = new.clocks != running.clocks || new.clock_inputs != running.clock_inputs;
    let (old_edges, new_edges) = (Edges::of(running), Edges::of(new));
    let old_nodes: HashSet<&str> = running.node_order().iter().map(|id| &**id).collect();
    let new_nodes: HashSet<&str> = new.node_order().iter().map(|id| &**id).collect();
    let restarts_on_wiring: HashSet<&str> = next_nodes
        .iter()
        .filter(|(_, node)| node.restart_on_wiring_change())
        .map(|(id, _)| &**id)
        .collect();
    let mut added = Vec::new();
    let mut restarted = Vec::new();
    let mut updated = Vec::new();
    let mut rerouted = Vec::new();
    for id in new.node_order() {
        if !old_nodes.contains(&**id) {
            added.push(Arc::clone(id));
            continue;
        }
        let (old_settings, new_settings) = (running.settings.get(id), new.settings.get(id));
        let new_config = match (old_settings, new_settings) {
            (Some(old_s), Some(new_s)) if std::ptr::eq(old_s.node_type, new_s.node_type) => {
                (old_s.config != new_s.config).then_some(new_s)
            }
            // A graph input in both plans: the one plan node without settings, all alike. Fed
            // by something else it restarts, so its old feed's last frame goes with it
            (None, None) if old_edges.incoming(id) == new_edges.incoming(id) => None,
            _ => {
                restarted.push(Arc::clone(id));
                continue;
            }
        };
        // Its inputs or outputs, whoever's connect line changed them (Python's reload)
        if restarts_on_wiring.contains(&**id) && old_edges.wiring(id) != new_edges.wiring(id) {
            restarted.push(Arc::clone(id));
        } else if let Some(new_s) = new_config {
            updated.push(NewSettings {
                id: Arc::clone(id),
                node_type: new_s.node_type,
                config: new_s.config.clone(),
            });
        } else if old_edges.incoming(id) != new_edges.incoming(id) {
            rerouted.push(Arc::clone(id));
        }
    }
    let removed: Vec<Arc<str>> = running
        .node_order()
        .iter()
        .filter(|id| !new_nodes.contains(&***id))
        .cloned()
        .collect();
    if !clocks_changed
        && added.is_empty()
        && removed.is_empty()
        && restarted.is_empty()
        && updated.is_empty()
        && rerouted.is_empty()
    {
        return None;
    }
    let fresh: HashSet<&str> = added.iter().chain(&restarted).map(|id| &**id).collect();
    let nodes = next_nodes
        .into_iter()
        .filter(|(id, _)| fresh.contains(&**id))
        .collect();
    let mut changes = Vec::new();
    for (kind, ids) in [
        ("added", &added),
        ("removed", &removed),
        ("restarted", &restarted),
        ("rerouted", &rerouted),
    ] {
        changes.extend(ids.iter().map(|id| format!("{kind} node \"{id}\"")));
    }
    if clocks_changed {
        changes.extend(clock_changes(running, new));
    }
    // The runtime decides whether a node takes them in place or is rebuilt
    changes.extend(
        updated
            .iter()
            .map(|u| format!("changed settings of node \"{}\"", u.id)),
    );
    Some(PlanUpdate {
        plan: new.clone(),
        nodes,
        added,
        removed,
        restarted,
        updated,
        rerouted,
        changes,
        ignored: Vec::new(),
        transition,
    })
}

/// A plan's edges indexed once by node: each node's incoming edges in a fixed order, and the
/// ports each node has connected.
struct Edges<'p> {
    incoming: HashMap<&'p str, Vec<&'p Edge>>,
    /// Each node's connected (input, output) port names, a back edge included. The outputs
    /// are those other nodes than listeners read, or, when there are none, those listeners
    /// read.
    wiring: HashMap<&'p str, (Vec<&'p str>, Vec<&'p str>)>,
}

impl<'p> Edges<'p> {
    fn of(plan: &'p RunPlan) -> Self {
        let mut incoming: HashMap<&str, Vec<&Edge>> = HashMap::new();
        let mut wiring: HashMap<&str, (Vec<&str>, Vec<&str>)> = HashMap::new();
        let mut read: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut heard: HashMap<&str, Vec<&str>> = HashMap::new();
        for edge in plan.edges() {
            incoming.entry(&edge.target).or_default().push(edge);
            wiring
                .entry(&edge.target)
                .or_default()
                .0
                .push(&edge.target_port);
            let outputs = if plan.listeners.contains(&edge.target) {
                &mut heard
            } else {
                &mut read
            };
            outputs
                .entry(&edge.source)
                .or_default()
                .push(&edge.source_port);
        }
        for (source, ports) in heard {
            read.entry(source).or_insert(ports);
        }
        for (source, ports) in read {
            wiring.entry(source).or_default().1 = ports;
        }
        for edges in incoming.values_mut() {
            edges.sort_by(|a, b| {
                (&a.target_port, &a.source, &a.source_port).cmp(&(
                    &b.target_port,
                    &b.source,
                    &b.source_port,
                ))
            });
        }
        for (inputs, outputs) in wiring.values_mut() {
            for ports in [inputs, outputs] {
                ports.sort_unstable();
                ports.dedup();
            }
        }
        Self { incoming, wiring }
    }

    /// `id`'s incoming edges, sorted by port, then source.
    fn incoming(&self, id: &str) -> &[&'p Edge] {
        self.incoming.get(id).map_or(&[], Vec::as_slice)
    }

    /// `id`'s connected input and output ports.
    fn wiring(&self, id: &str) -> Option<&(Vec<&'p str>, Vec<&'p str>)> {
        self.wiring.get(id)
    }
}

/// What changed between two plans' show clocks, each as `clock <name> <what>`. Clocks are
/// matched by name and their parents compared by name, since an update renumbers them.
/// Linear in the clocks.
fn clock_changes(running: &RunPlan, new: &RunPlan) -> Vec<String> {
    /// Each clock by name, with its parent's name (`None` for the show's).
    fn by_name(plan: &RunPlan) -> HashMap<&str, (Option<&str>, f64)> {
        let name = |id: rasl_graph::ClockId| {
            id.index()
                .checked_sub(1)
                .and_then(|i| plan.clocks.get(i))
                .map(|c| &*c.name)
        };
        plan.clocks
            .iter()
            .map(|c| (&*c.name, (name(c.parent), c.rate)))
            .collect()
    }
    let (before, after) = (by_name(running), by_name(new));
    let mut changes = Vec::new();
    for clock in &running.clocks {
        let (parent, rate) = before[&*clock.name];
        match after.get(&*clock.name) {
            None => changes.push(format!("clock {} removed", clock.name)),
            Some(&(_, r)) if r != rate => {
                changes.push(format!("clock {} rate {} to {}", clock.name, rate, r));
            }
            Some(&(p, _)) if p != parent => changes.push(format!("clock {} moved", clock.name)),
            Some(_) => {}
        }
    }
    for clock in &new.clocks {
        if !before.contains_key(&*clock.name) {
            changes.push(format!("clock {} added", clock.name));
        }
    }
    if changes.is_empty() {
        changes.push("changed a clock's live rate input".to_owned());
    }
    changes
}
