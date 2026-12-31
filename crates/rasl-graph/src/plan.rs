//! [`ExecutionPlan`]: the compiled graph a runtime executes. A port of `graph/plan.py`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use rasl_signal::PayloadType;

use crate::counts::PortKey;
use crate::edge::Edge;
use crate::node::config::ConfigValue;
use crate::node::registry::PlanView;
use crate::node::time::{Seekability, TimeModel};
use crate::node::wiring::Wiring;
use crate::node_map::NodeMap;
use crate::order::EdgeKey;
use crate::ports::group::PortSpecs;
use crate::ports::spec::{InputPortSpec, OutputPortSpec};
use crate::routing::InputPortProgram;

/// What a plan keeps of a node after the runtime takes it: its class name and its ports.
#[derive(Debug, Clone)]
pub struct NodeShape {
    /// The node's class name ([`Node::type_name`](crate::Node::type_name)), as Python's
    /// `type(node).__name__`.
    pub class_name: &'static str,
    /// Its input ports.
    pub inputs: PortSpecs<InputPortSpec>,
    /// Its output ports.
    pub outputs: PortSpecs<OutputPortSpec>,
    /// How its payloads depend on time ([`Node::time_model`](crate::Node::time_model)), as
    /// it said at build.
    pub time_model: TimeModel,
}

/// The compiled graph: nodes, edges, the order to run them in, and how each input port's
/// frame is built. Made by [`GraphBuilder::build`](crate::GraphBuilder::build).
#[derive(Debug)]
pub struct ExecutionPlan {
    /// The nodes, in the order they were added. The runtime takes them with
    /// [`ExecutionPlan::take_nodes`].
    pub nodes: NodeMap,
    /// Each node's outgoing edges, in node order (every node listed).
    pub adjacency: Vec<(Arc<str>, Vec<Edge>)>,
    /// Node ids in execution order (sources first, sinks last).
    pub topological_order: Vec<Arc<str>>,
    /// Each connected input port's program, by `(node, port)`.
    pub input_programs: BTreeMap<PortKey, InputPortProgram>,
    /// The edges that close a cycle or enter a feedback port: read from the previous tick.
    pub back_edges: BTreeSet<EdgeKey>,
    /// Each connected input port's element count; ports with no elements are absent.
    pub input_counts: BTreeMap<PortKey, usize>,
    /// Each output port's element count, where it is known.
    pub output_counts: BTreeMap<PortKey, usize>,
    /// Each output port's payload type, where it resolves.
    pub output_types: BTreeMap<PortKey, &'static PayloadType>,
    /// The cycle warning (Python's `CycleWarning`), if the graph has cycles.
    pub cycle_warning: Option<String>,
    /// Every graph's show clock, parents before the clocks they hold: the show's first
    /// (named `""`, in the root clock), then each nested graph's (named by its path id).
    /// The `n`-th (from 0) is `ClockId(n + 1)`.
    pub clocks: Vec<crate::ClockSpec>,
    /// The clock of each node not on the show's clock ([`crate::ClockId::SHOW`]).
    pub node_clocks: BTreeMap<Arc<str>, crate::ClockId>,
    /// The clocks whose rate follows a node's output live.
    pub clock_inputs: Vec<crate::ClockInput>,
    /// The graph type each nested graph is made from, by the graph's path (its clock's name).
    /// The show's graph (`""`) and a plan built without a config have none.
    pub graph_types: BTreeMap<Arc<str>, Arc<str>>,
    node_info: BTreeMap<Arc<str>, (String, ConfigValue)>,
    shapes: BTreeMap<Arc<str>, NodeShape>,
    seekability: BTreeMap<PortKey, Seekability>,
    /// Each node's connected ports, worked out once from the edges; a node with none is
    /// absent.
    wirings: BTreeMap<Arc<str>, Wiring>,
    all_edges: Vec<Edge>,
}

impl ExecutionPlan {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        nodes: NodeMap,
        adjacency: Vec<(Arc<str>, Vec<Edge>)>,
        topological_order: Vec<Arc<str>>,
        input_programs: BTreeMap<PortKey, InputPortProgram>,
        back_edges: BTreeSet<EdgeKey>,
        input_counts: BTreeMap<PortKey, usize>,
        output_counts: BTreeMap<PortKey, usize>,
        output_types: BTreeMap<PortKey, &'static PayloadType>,
        cycle_warning: Option<String>,
        all_edges: Vec<Edge>,
    ) -> Self {
        // Each node's connected ports, for its time model
        let mut wirings: BTreeMap<Arc<str>, Wiring> = BTreeMap::new();
        for (source, edges) in &adjacency {
            for edge in edges {
                wirings
                    .entry(Arc::clone(&edge.target))
                    .or_default()
                    .inputs
                    .insert(Arc::clone(&edge.target_port));
                wirings
                    .entry(Arc::clone(source))
                    .or_default()
                    .outputs
                    .insert(Arc::clone(&edge.source_port));
            }
        }
        let unwired = Wiring::default();
        let shapes = nodes
            .iter()
            .map(|(id, node)| {
                let shape = NodeShape {
                    class_name: node.type_name(),
                    inputs: node.inputs().clone(),
                    outputs: node.outputs().clone(),
                    time_model: node.time_model(wirings.get(id).unwrap_or(&unwired)),
                };
                (Arc::clone(id), shape)
            })
            .collect();
        let seekability = seekability(&shapes, &adjacency, &back_edges);
        Self {
            seekability,
            wirings,
            shapes,
            all_edges,
            nodes,
            adjacency,
            topological_order,
            input_programs,
            back_edges,
            input_counts,
            output_counts,
            output_types,
            cycle_warning,
            clocks: vec![crate::ClockSpec::show(crate::ClockSpec::DEFAULT_RATE)],
            node_clocks: BTreeMap::new(),
            clock_inputs: Vec::new(),
            graph_types: BTreeMap::new(),
            node_info: BTreeMap::new(),
        }
    }

    /// The nodes.
    pub fn nodes(&self) -> &NodeMap {
        &self.nodes
    }

    /// A node's class name and ports, kept when the nodes are taken.
    pub fn shape(&self, node_id: &str) -> Option<&NodeShape> {
        self.shapes.get(node_id)
    }

    /// What the plan can promise about each output's frames over time, by `(node, port)`:
    /// every output of every node. Worked out at build from each node's
    /// [`TimeModel`] and the edges: an output is as little seekable as its node's own model
    /// allows, as anything that feeds its node over any edge, and [`Seekability::ForwardOnly`]
    /// at best when its node reads a back edge; a pushed output is [`Seekability::Live`].
    /// For a show that starts with this plan: a running show keeps a clock that has had a
    /// live input forward-only after an update removes it ([`Self::forward_only_clocks`]).
    pub fn seekability(&self) -> &BTreeMap<PortKey, Seekability> {
        &self.seekability
    }

    /// Make `nodes` [`TimeModel::Stateful`] at best (a node on a clock at or below one that
    /// follows a live input runs only forward, [`Self::forward_only_clocks`]), and work every
    /// output's seekability out again.
    pub fn set_forward_only<'a>(&mut self, nodes: impl IntoIterator<Item = &'a str>) {
        for id in nodes {
            if let Some(shape) = self.shapes.get_mut(id) {
                if shape.time_model == TimeModel::Pure {
                    shape.time_model = TimeModel::Stateful;
                }
            }
        }
        self.seekability = seekability(&self.shapes, &self.adjacency, &self.back_edges);
    }

    /// Per clock, by [`crate::ClockId`] index (0 is the root): whether it is at or below a
    /// clock that follows a live rate input ([`crate::integrated_clocks`]), for a show that
    /// starts with this plan. Such a clock's time is integrated on the show, so it and every
    /// node on it run only forward. A running show that has had a live input keeps that
    /// clock integrated after an update removes the input; the runtime's clocks answer for
    /// it (`rasl_runtime::ClockSet::is_seekable`). Linear in the clocks.
    pub fn forward_only_clocks(&self) -> Vec<bool> {
        crate::integrated_clocks(&self.clocks, &self.clock_inputs, |_| false)
    }

    /// Hand the nodes to the runtime, in insertion order. Everything else the plan answers
    /// ([`is_pushed`](Self::is_pushed), [`describe`](Self::describe), [`shape`](Self::shape))
    /// keeps working: it reads the shapes kept at build.
    pub fn take_nodes(&mut self) -> Vec<(Arc<str>, Box<dyn crate::Node>)> {
        std::mem::take(&mut self.nodes).into_vec()
    }

    /// Every edge, by source in node order.
    pub fn edges(&self) -> impl Iterator<Item = &Edge> {
        self.adjacency.iter().flat_map(|(_, edges)| edges)
    }

    /// Whether `edge` starts at a pushed output: its frames are read as last written,
    /// without pulling the source node.
    ///
    /// # Panics
    /// If the edge's source node or port is not in this plan (Python's `KeyError`).
    pub fn is_pushed(&self, edge: &Edge) -> bool {
        let shape = self
            .shapes
            .get(&edge.source)
            .unwrap_or_else(|| panic!("plan has no node {:?}", &*edge.source));
        shape
            .outputs
            .get(&edge.source_port)
            .unwrap_or_else(|| {
                panic!(
                    "node {:?} has no output {:?}",
                    &*edge.source, &*edge.source_port
                )
            })
            .pushed
    }

    /// Which of a node's ports have an edge in this plan; `None` if the plan has no such
    /// node (Python's `KeyError`). A lookup: the plan indexed every node's ports once.
    pub fn wiring(&self, node_id: &str) -> Option<Wiring> {
        if !self.shapes.contains_key(node_id) {
            return None;
        }
        Some(self.wirings.get(node_id).cloned().unwrap_or_default())
    }

    /// Record a node's registered type name and settings, for [`PlanView`] (the config
    /// layer knows them; the graph does not).
    pub fn set_node_info(
        &mut self,
        node_id: &str,
        type_name: impl Into<String>,
        config: ConfigValue,
    ) {
        self.node_info
            .insert(Arc::from(node_id), (type_name.into(), config));
    }

    /// The plan as JSON: nodes in execution order with their ports, edges, and the order
    /// (Python's `describe`; `type` is the class name, as Python's `type(node).__name__`).
    pub fn describe(&self) -> serde_json::Value {
        let nodes: Vec<serde_json::Value> = self
            .topological_order
            .iter()
            .filter_map(|id| self.shapes.get(id).map(|s| (id, s)))
            .map(|(id, shape)| {
                serde_json::json!({
                    "id": &**id,
                    "type": shape.class_name,
                    "inputs": shape.inputs.names().collect::<Vec<_>>(),
                    "outputs": shape.outputs.names().collect::<Vec<_>>(),
                })
            })
            .collect();
        let edges: Vec<serde_json::Value> = self
            .edges()
            .map(|e| serde_json::json!([&*e.source, &*e.source_port, &*e.target, &*e.target_port]))
            .collect();
        serde_json::json!({
            "nodes": nodes,
            "edges": edges,
            "topological_order": self.topological_order.iter().map(|id| &**id).collect::<Vec<_>>(),
            "time": self.describe_time(),
            "clocks": self.describe_clocks(),
        })
    }

    /// `describe`'s `clocks`: one per graph, the show's first, each with its path, its
    /// parent's path (`null` for the show's), its config rate, whether it follows a live
    /// rate input, and whether it is seekable (not at or below a live input),
    /// `[{"path": "", "parent": null, "rate": 1.0, "live": false, "seekable": true}, ...]`.
    /// Rust only, like `time`.
    fn describe_clocks(&self) -> serde_json::Value {
        let live = crate::followed_clocks(self.clocks.len(), &self.clock_inputs);
        let forward = self.forward_only_clocks();
        let path = |id: crate::ClockId| {
            id.index()
                .checked_sub(1)
                .and_then(|i| self.clocks.get(i))
                .map(|c| &*c.name)
        };
        self.clocks
            .iter()
            .enumerate()
            .map(|(i, clock)| {
                serde_json::json!({
                    "path": &*clock.name,
                    "parent": path(clock.parent),
                    "rate": clock.rate,
                    "live": live[i + 1],
                    "seekable": !forward[i + 1],
                })
            })
            .collect()
    }

    /// `describe`'s `time`: each node's time model and each of its outputs' seekability,
    /// `{"node": {"model": "pure", "outputs": {"out": "seekable"}}}`. Rust only: Python's
    /// `describe` has no `time` (see [`crate::plan_dump::python_comparable`]).
    fn describe_time(&self) -> serde_json::Value {
        let mut time = serde_json::Map::new();
        for id in &self.topological_order {
            let Some(shape) = self.shapes.get(id) else {
                continue;
            };
            let outputs: serde_json::Map<String, serde_json::Value> = shape
                .outputs
                .names()
                .map(|port| {
                    let level = self
                        .seekability
                        .get(&(Arc::clone(id), Arc::from(port)))
                        .map_or("live", |s| s.as_str());
                    (port.to_string(), serde_json::json!(level))
                })
                .collect();
            time.insert(
                id.to_string(),
                serde_json::json!({"model": shape.time_model.as_str(), "outputs": outputs}),
            );
        }
        serde_json::Value::Object(time)
    }
}

/// Every output's [`Seekability`]: the least seekable of its node's own model, a back edge
/// into its node (forward only), everything that feeds its node, and `Live` for a pushed
/// output. A fixed point over every edge, back edges included, so a cycle carries what is
/// upstream of any node on it; levels only rise and there are three, so it ends.
fn seekability(
    shapes: &BTreeMap<Arc<str>, NodeShape>,
    adjacency: &[(Arc<str>, Vec<Edge>)],
    back_edges: &BTreeSet<EdgeKey>,
) -> BTreeMap<PortKey, Seekability> {
    let mut node_level: BTreeMap<&str, Seekability> = shapes
        .iter()
        .map(|(id, shape)| (&**id, Seekability::of_model(shape.time_model)))
        .collect();
    let edges: Vec<&Edge> = adjacency.iter().flat_map(|(_, e)| e).collect();
    let pushed = |edge: &Edge| {
        shapes
            .get(&edge.source)
            .and_then(|s| s.outputs.get(&edge.source_port))
            .is_some_and(|spec| spec.pushed)
    };
    for edge in &edges {
        let key = (
            Arc::clone(&edge.source),
            Arc::clone(&edge.source_port),
            Arc::clone(&edge.target),
            Arc::clone(&edge.target_port),
        );
        if back_edges.contains(&key) {
            if let Some(level) = node_level.get_mut(&*edge.target) {
                *level = (*level).max(Seekability::ForwardOnly);
            }
        }
    }
    loop {
        let mut changed = false;
        for edge in &edges {
            let mut from = node_level
                .get(&*edge.source)
                .copied()
                .unwrap_or(Seekability::Live);
            if pushed(edge) {
                from = Seekability::Live;
            }
            if let Some(level) = node_level.get_mut(&*edge.target) {
                if from > *level {
                    *level = from;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    let mut out = BTreeMap::new();
    for (id, shape) in shapes {
        let level = node_level[&**id];
        for (port, spec) in shape.outputs.iter() {
            let port_level = if spec.pushed {
                Seekability::Live
            } else {
                level
            };
            out.insert((Arc::clone(id), Arc::from(port)), port_level);
        }
    }
    out
}

impl PlanView for ExecutionPlan {
    fn node_ids(&self) -> Vec<&str> {
        self.adjacency.iter().map(|(id, _)| &**id).collect()
    }

    fn node_type(&self, node_id: &str) -> Option<&str> {
        self.node_info.get(node_id).map(|(t, _)| t.as_str())
    }

    fn node_config(&self, node_id: &str) -> Option<&ConfigValue> {
        self.node_info.get(node_id).map(|(_, c)| c)
    }

    fn edges(&self) -> &[Edge] {
        &self.all_edges
    }
}
