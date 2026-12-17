//! [`ExecutionPlan`]: the compiled graph a runtime executes. A port of `graph/plan.py`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use rasl_signal::PayloadType;

use crate::counts::PortKey;
use crate::edge::Edge;
use crate::node::config::ConfigValue;
use crate::node::registry::PlanView;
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
    /// The show clocks the plan declares, parents first; empty when every node runs on the
    /// root clock. The `n`-th (from 0) is `ClockId(n + 1)`.
    pub clocks: Vec<crate::ClockSpec>,
    /// The clock of each node not on the root clock.
    pub node_clocks: BTreeMap<Arc<str>, crate::ClockId>,
    node_info: BTreeMap<Arc<str>, (String, ConfigValue)>,
    shapes: BTreeMap<Arc<str>, NodeShape>,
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
        let shapes = nodes
            .iter()
            .map(|(id, node)| {
                let shape = NodeShape {
                    class_name: node.type_name(),
                    inputs: node.inputs().clone(),
                    outputs: node.outputs().clone(),
                };
                (Arc::clone(id), shape)
            })
            .collect();
        Self {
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
            clocks: Vec::new(),
            node_clocks: BTreeMap::new(),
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
    /// node (Python's `KeyError`).
    pub fn wiring(&self, node_id: &str) -> Option<Wiring> {
        if !self.adjacency.iter().any(|(id, _)| &**id == node_id) {
            return None;
        }
        let mut wiring = Wiring::default();
        for (source, edges) in &self.adjacency {
            for edge in edges {
                if &*edge.target == node_id {
                    wiring.inputs.insert(Arc::clone(&edge.target_port));
                }
                if &**source == node_id {
                    wiring.outputs.insert(Arc::clone(&edge.source_port));
                }
            }
        }
        Some(wiring)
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
        })
    }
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
