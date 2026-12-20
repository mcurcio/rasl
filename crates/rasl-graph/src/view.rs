//! A plan's structure as the web server and `--describe` show it: nodes, edges, run order.
//! The config reload's STATUS carries it (`rasl_config::reload::RunningGraph`).

use crate::plan::ExecutionPlan;

/// One node as the graph lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphNode {
    /// Its id.
    pub id: String,
    /// The name of the type that implements it (Python's `type(node).__name__`).
    pub type_name: String,
    /// Its input ports' names.
    pub inputs: Vec<String>,
    /// Its output ports' names.
    pub outputs: Vec<String>,
}

/// One connection, from an output port to an input port (slices and repeats left out).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphEdge {
    /// The node that emits frames.
    pub source: String,
    /// Its output port.
    pub source_port: String,
    /// The node that receives them.
    pub target: String,
    /// Its input port.
    pub target_port: String,
}

/// A plan's structure, as `--describe` prints it (Python's `ExecutionPlan.describe()`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphView {
    /// Every node, in execution order.
    pub nodes: Vec<GraphNode>,
    /// Every edge, by source in node order (each node's outgoing edges together).
    pub edges: Vec<GraphEdge>,
    /// Node ids in execution order: sources first, sinks last.
    pub topological_order: Vec<String>,
}

impl GraphView {
    /// The structure of `plan`. Reads only the shapes kept at build, so it works after the
    /// nodes are taken.
    pub fn of(plan: &ExecutionPlan) -> Self {
        let nodes = plan
            .topological_order
            .iter()
            .filter_map(|id| plan.shape(id).map(|shape| (id, shape)))
            .map(|(id, shape)| GraphNode {
                id: id.to_string(),
                type_name: shape.class_name.to_owned(),
                inputs: shape.inputs.names().map(str::to_owned).collect(),
                outputs: shape.outputs.names().map(str::to_owned).collect(),
            })
            .collect();
        let edges = plan
            .edges()
            .map(|e| GraphEdge {
                source: e.source.to_string(),
                source_port: e.source_port.to_string(),
                target: e.target.to_string(),
                target_port: e.target_port.to_string(),
            })
            .collect();
        Self {
            nodes,
            edges,
            topological_order: plan
                .topological_order
                .iter()
                .map(ToString::to_string)
                .collect(),
        }
    }

    /// The node with this id, if the graph has one.
    pub fn node(&self, id: &str) -> Option<&GraphNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// The edges that leave node `id`, in order.
    pub fn edges_from<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a GraphEdge> + 'a {
        self.edges.iter().filter(move |e| e.source == id)
    }
}
