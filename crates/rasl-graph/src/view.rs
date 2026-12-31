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
    /// The path of the graph it is in: `""` for the show, a nested graph's path id (`left`,
    /// `left/inner`) otherwise.
    pub graph: String,
    /// The graph type that graph is made from; `None` in the show.
    pub graph_type: Option<String>,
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

/// The path of the graph node `id` is in. Every graph owns one clock, named by its path, and
/// a node runs on its own graph's.
fn graph_of<'a>(plan: &'a ExecutionPlan, id: &str) -> &'a str {
    plan.node_clocks
        .get(id)
        .and_then(|clock| plan.clocks.get(clock.index().checked_sub(1)?))
        .map_or("", |clock| &clock.name)
}

impl GraphView {
    /// The structure of `plan`. Reads only the shapes kept at build, so it works after the
    /// nodes are taken.
    pub fn of(plan: &ExecutionPlan) -> Self {
        let nodes = plan
            .topological_order
            .iter()
            .filter_map(|id| plan.shape(id).map(|shape| (id, shape)))
            .map(|(id, shape)| {
                let graph = graph_of(plan, id);
                GraphNode {
                    id: id.to_string(),
                    type_name: shape.class_name.to_owned(),
                    graph: graph.to_owned(),
                    graph_type: plan.graph_types.get(graph).map(ToString::to_string),
                    inputs: shape.inputs.names().map(str::to_owned).collect(),
                    outputs: shape.outputs.names().map(str::to_owned).collect(),
                }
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
