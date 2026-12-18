//! What the runtime runs: a plan's topology and routing ([`RunPlan`]), and a change to it
//! ([`PlanUpdate`]). A port of the parts of `graph/plan.py` the runtime reads, and of
//! `runtime/plan_update.py`.
//!
//! The runtime owns the node objects; a plan is data. The graph builder's `ExecutionPlan`
//! hands its nodes over and converts into a [`RunPlan`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use rasl_graph::{ConfigValue, Edge, Node, NodeError, NodeType, PlanView, Wiring};
use rasl_signal::{Frame, Payload, PayloadType};

pub use rasl_graph::{EdgeKey, PortKey};

/// A node object with its id.
pub type NamedNode = (Arc<str>, Box<dyn Node>);

/// A node's settings and the registered type they are for: what a reload compares new
/// settings with (`rasl_graph::prepare_update`'s `old`).
#[derive(Clone)]
pub struct NodeSettings {
    /// The node's type.
    pub node_type: &'static NodeType,
    /// Every setting, base ones included.
    pub config: ConfigValue,
}

impl fmt::Debug for NodeSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeSettings")
            .field("node_type", &self.node_type.name)
            .field("config", &self.config)
            .finish()
    }
}

/// New settings for a running node, with the type they name.
#[derive(Clone)]
pub struct NewSettings {
    /// The node.
    pub id: Arc<str>,
    /// The registered type the settings are for: it builds the node anew if the running
    /// one cannot take them in place.
    pub node_type: &'static NodeType,
    /// Every setting, base ones included.
    pub config: ConfigValue,
}

impl fmt::Debug for NewSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewSettings")
            .field("id", &self.id)
            .field("node_type", &self.node_type.name)
            .field("config", &self.config)
            .finish()
    }
}

/// The identity of `edge`.
pub fn edge_key(edge: &Edge) -> EdgeKey {
    (
        Arc::clone(&edge.source),
        Arc::clone(&edge.source_port),
        Arc::clone(&edge.target),
        Arc::clone(&edge.target_port),
    )
}

/// Finds the frame a source port holds for a reader: called with (node id, output port,
/// whether the edge is a back edge). A back edge reads what the port had published when
/// the tick started.
pub type Resolve<'a> = dyn Fn(&str, &str, bool) -> Option<Frame> + 'a;

/// The compiled steps that build one input port's frame each pull (Python's
/// `InputPortProgram`): routing, slices, repeats, merges and coercion.
pub trait InputProgram: Send + Sync {
    /// The frame the port reads this pull, built from its sources' frames; `None` when no
    /// source has one.
    ///
    /// # Errors
    /// When a source's payload is one the port cannot take (Python's `CoercionError`); the
    /// node then fails this pull.
    fn populate(&mut self, resolve: &Resolve<'_>) -> Result<Option<Frame>, NodeError>;

    /// A copy with its own buffers and caches.
    fn box_clone(&self) -> Box<dyn InputProgram>;

    /// How many pulls allocated a fresh buffer because a reader still held the program's
    /// spare ones. 0 for a program that keeps no buffers.
    fn fallbacks(&self) -> u64 {
        0
    }
}

/// rasl-graph's compiled input program. A device-model port converts with its device
/// type's own `to_model`.
#[derive(Clone)]
pub struct GraphInput {
    /// The program.
    pub program: rasl_graph::InputPortProgram,
}

impl InputProgram for GraphInput {
    fn populate(&mut self, resolve: &Resolve<'_>) -> Result<Option<Frame>, NodeError> {
        self.program
            .populate(resolve)
            .map_err(|e| NodeError::new(e.to_string()))
    }

    fn box_clone(&self) -> Box<dyn InputProgram> {
        Box::new(self.clone())
    }

    fn fallbacks(&self) -> u64 {
        self.program.fallbacks()
    }
}

impl RunPlan {
    /// The plan the graph builder made, as the runtime runs it, and its node objects in the
    /// order they were added.
    pub fn from_execution_plan(mut plan: rasl_graph::ExecutionPlan) -> (Self, Vec<NamedNode>) {
        let nodes = plan.take_nodes();
        let settings = nodes
            .iter()
            .filter_map(|(id, _)| {
                let node_type = rasl_graph::get_node_type(plan.node_type(id)?)?;
                let config = plan.node_config(id)?.clone();
                Some((Arc::clone(id), NodeSettings { node_type, config }))
            })
            .collect();
        let input_programs = std::mem::take(&mut plan.input_programs)
            .into_iter()
            .map(|(key, program)| {
                (
                    key,
                    Box::new(GraphInput { program }) as Box<dyn InputProgram>,
                )
            })
            .collect();
        let node_time = nodes
            .iter()
            .filter_map(|(id, _)| {
                let shape = plan.shape(id)?;
                Some((
                    Arc::clone(id),
                    NodeTime {
                        model: shape.time_model,
                        rebases: shape.rebases_show_time,
                    },
                ))
            })
            .collect();
        let run = Self {
            node_time,
            nodes: nodes.iter().map(|(id, _)| Arc::clone(id)).collect(),
            topological_order: std::mem::take(&mut plan.topological_order),
            adjacency: std::mem::take(&mut plan.adjacency),
            back_edges: std::mem::take(&mut plan.back_edges),
            output_types: std::mem::take(&mut plan.output_types),
            input_programs,
            settings,
            clocks: std::mem::take(&mut plan.clocks),
            node_clocks: std::mem::take(&mut plan.node_clocks),
            clock_inputs: std::mem::take(&mut plan.clock_inputs),
        };
        (run, nodes)
    }
}

impl Clone for Box<dyn InputProgram> {
    fn clone(&self) -> Self {
        self.box_clone()
    }
}

/// A plan as the runtime runs it: nodes in order, the edges, which edges close a cycle,
/// each output's type and each connected input's program. Its default has no node and the
/// show's clock alone, at rate 1.
#[derive(Clone)]
pub struct RunPlan {
    /// Node ids in the order they were added (Python's dict order); empty for
    /// `topological_order`'s.
    pub nodes: Vec<Arc<str>>,
    /// Node ids, sources first.
    pub topological_order: Vec<Arc<str>>,
    /// Each node's outgoing edges, in node insertion order (Python's dict order).
    pub adjacency: Vec<(Arc<str>, Vec<Edge>)>,
    /// The edges a node reads from the previous tick: those closing a cycle, and those into
    /// a feedback port.
    pub back_edges: BTreeSet<EdgeKey>,
    /// The type each output carries, where the builder resolved one.
    pub output_types: BTreeMap<PortKey, &'static PayloadType>,
    /// What builds each connected input's frame.
    pub input_programs: BTreeMap<PortKey, Box<dyn InputProgram>>,
    /// Each node's settings, where known (the config layer records them). A node without
    /// any cannot take new settings: an update giving it some is refused.
    pub settings: BTreeMap<Arc<str>, NodeSettings>,
    /// Every graph's show clock (time model), parents first, by [`rasl_graph::ClockId`] - 1:
    /// a clock's id is its index here plus one, the hidden root being 0. The show's is the
    /// first, named `""`.
    pub clocks: Vec<crate::clocks::ClockSpec>,
    /// The clock each node not on the show's clock runs on: its graph's.
    pub node_clocks: BTreeMap<Arc<str>, rasl_graph::ClockId>,
    /// The clocks whose rate follows a node's output live (time model T7).
    pub clock_inputs: Vec<rasl_graph::ClockInput>,
    /// How each node depends on time, as a node built fresh from its settings says (not
    /// the running object, whose phase a rebase may have moved): what a plan update that
    /// moves it to another show clock does with it. A node not listed is Stateful and is
    /// rebuilt.
    pub node_time: BTreeMap<Arc<str>, NodeTime>,
}

/// How a node depends on show time, for a plan update that moves it to another clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeTime {
    /// Its time model ([`rasl_graph::Node::time_model`]).
    pub model: rasl_graph::TimeModel,
    /// Whether it rebases its show time in place
    /// ([`rasl_graph::Node::rebases_show_time`]).
    pub rebases: bool,
}

impl Default for RunPlan {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            topological_order: Vec::new(),
            adjacency: Vec::new(),
            back_edges: BTreeSet::new(),
            output_types: BTreeMap::new(),
            input_programs: BTreeMap::new(),
            settings: BTreeMap::new(),
            clocks: vec![crate::clocks::ClockSpec::show(1.0)],
            node_clocks: BTreeMap::new(),
            clock_inputs: Vec::new(),
            node_time: BTreeMap::new(),
        }
    }
}

impl fmt::Debug for RunPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunPlan")
            .field("topological_order", &self.topological_order)
            .field("edges", &self.edges().count())
            .field("back_edges", &self.back_edges.len())
            .finish()
    }
}

impl RunPlan {
    /// A plan of `order` with no edges.
    pub fn new<S: Into<Arc<str>>>(order: impl IntoIterator<Item = S>) -> Self {
        let topological_order: Vec<Arc<str>> = order.into_iter().map(Into::into).collect();
        let adjacency = topological_order
            .iter()
            .map(|id| (Arc::clone(id), Vec::new()))
            .collect();
        Self {
            topological_order,
            adjacency,
            ..Self::default()
        }
    }

    /// Declare a nested graph's clock named `name` (its path) inside `parent` (`None` for
    /// the show's clock) at `rate`, and return the plan with its id (the clock's index plus
    /// one).
    pub fn with_clock(
        mut self,
        name: &str,
        parent: Option<rasl_graph::ClockId>,
        rate: f64,
    ) -> (Self, rasl_graph::ClockId) {
        self.clocks.push(crate::clocks::ClockSpec {
            name: Arc::from(name),
            parent: parent.unwrap_or(rasl_graph::ClockId::SHOW),
            rate,
        });
        let id = rasl_graph::ClockId::from_index(self.clocks.len());
        (self, id)
    }

    /// Put `node` on `clock`.
    pub fn on_clock(mut self, node: &str, clock: rasl_graph::ClockId) -> Self {
        if clock == rasl_graph::ClockId::SHOW {
            self.node_clocks.remove(node);
        } else {
            self.node_clocks.insert(Arc::from(node), clock);
        }
        self
    }

    /// The name (its graph's path) of the clock `node` runs on: `""` for the show's, and
    /// for a clock the plan does not declare (which [`crate::check_clocks`] refuses).
    pub fn clock_name(&self, node: &str) -> &str {
        self.clock_of(node)
            .index()
            .checked_sub(1)
            .and_then(|i| self.clocks.get(i))
            .map_or("", |c| &*c.name)
    }

    /// The clock `node` runs on: [`rasl_graph::ClockId::SHOW`] unless it is listed in
    /// [`RunPlan::node_clocks`].
    pub fn clock_of(&self, node: &str) -> rasl_graph::ClockId {
        self.node_clocks
            .get(node)
            .copied()
            .unwrap_or(rasl_graph::ClockId::SHOW)
    }

    /// Add an edge, fed by a [`SimpleInput`] program unless the port already has one, which
    /// then also reads this edge.
    pub fn connect(mut self, edge: Edge) -> Self {
        self.add_edge(edge, false);
        self
    }

    /// Add an edge that the target reads from the previous tick.
    pub fn connect_back(mut self, edge: Edge) -> Self {
        self.add_edge(edge, true);
        self
    }

    fn add_edge(&mut self, edge: Edge, back: bool) {
        if back {
            self.back_edges.insert(edge_key(&edge));
        }
        let key = (Arc::clone(&edge.target), Arc::clone(&edge.target_port));
        let source = (
            Arc::clone(&edge.source),
            Arc::clone(&edge.source_port),
            back,
            edge.source_slice,
            edge.target_slice,
        );
        let existing = self.input_programs.remove(&key);
        let program = match existing {
            None => SimpleInput {
                sources: vec![source],
            },
            Some(_) => {
                // Rebuild from every edge into the port, in edge order
                let mut sources: Vec<_> = self
                    .edges()
                    .filter(|e| e.target == key.0 && e.target_port == key.1)
                    .map(|e| {
                        let is_back = self.back_edges.contains(&edge_key(e));
                        (
                            Arc::clone(&e.source),
                            Arc::clone(&e.source_port),
                            is_back,
                            e.source_slice,
                            e.target_slice,
                        )
                    })
                    .collect();
                sources.push(source);
                SimpleInput { sources }
            }
        };
        self.input_programs.insert(key, Box::new(program));
        match self.adjacency.iter_mut().find(|(id, _)| *id == edge.source) {
            Some((_, edges)) => edges.push(edge),
            None => self.adjacency.push((Arc::clone(&edge.source), vec![edge])),
        }
    }

    /// Node ids in the order they were added.
    pub fn node_order(&self) -> &[Arc<str>] {
        if self.nodes.is_empty() {
            &self.topological_order
        } else {
            &self.nodes
        }
    }

    /// Every edge, grouped by source in adjacency order.
    pub fn edges(&self) -> impl Iterator<Item = &Edge> {
        self.adjacency.iter().flat_map(|(_, edges)| edges.iter())
    }

    /// Whether the plan has a node.
    pub fn contains(&self, node_id: &str) -> bool {
        self.topological_order.iter().any(|id| &**id == node_id)
    }

    /// Whether `edge` is read from the previous tick.
    pub fn is_back_edge(&self, edge: &Edge) -> bool {
        self.back_edges.contains(&edge_key(edge))
    }

    /// Which of a node's ports have an edge in this plan (a back edge counts).
    pub fn wiring(&self, node_id: &str) -> Wiring {
        let mut wiring = Wiring::default();
        for edge in self.edges() {
            if &*edge.target == node_id {
                wiring.inputs.insert(Arc::clone(&edge.target_port));
            }
            if &*edge.source == node_id {
                wiring.outputs.insert(Arc::clone(&edge.source_port));
            }
        }
        wiring
    }
}

/// Minimal routing: each source's rows (its `source_slice`) written into the port's rows
/// (its `target_slice`); one whole-port source is handed over as it is. No coercion and no
/// repeats. For tests, and for plans built by hand; the graph builder's programs do the rest.
#[derive(Clone, Debug)]
pub struct SimpleInput {
    #[allow(clippy::type_complexity)]
    sources: Vec<(
        Arc<str>,
        Arc<str>,
        bool,
        Option<rasl_graph::Slice>,
        Option<rasl_graph::Slice>,
    )>,
}

impl InputProgram for SimpleInput {
    fn populate(&mut self, resolve: &Resolve<'_>) -> Result<Option<Frame>, NodeError> {
        if let [(node, port, back, None, None)] = self.sources.as_slice() {
            return Ok(resolve(node, port, *back));
        }
        let mut rows: Vec<Vec<f32>> = Vec::new();
        let mut cols = 0;
        let mut first: Option<Frame> = None;
        for (node, port, back, source_slice, target_slice) in &self.sources {
            let Some(frame) = resolve(node, port, *back) else {
                continue;
            };
            let Some(matrix) = frame.payload().as_matrix() else {
                return Err(NodeError::new(format!(
                    "{node}.{port}: only matrix payloads can be sliced"
                )));
            };
            let data = matrix.data();
            cols = cols.max(data.ncols());
            let start = source_slice.map_or(0, |s| s.start);
            let end = source_slice
                .and_then(|s| s.end)
                .unwrap_or(data.nrows())
                .min(data.nrows());
            let at = target_slice.map_or(0, |s| s.start);
            for (i, r) in (start..end).enumerate() {
                let row = data.row(r).to_vec();
                if rows.len() <= at + i {
                    rows.resize(at + i + 1, Vec::new());
                }
                rows[at + i] = row;
            }
            if first.is_none() {
                first = Some(frame);
            }
        }
        let Some(first) = first else {
            return Ok(None);
        };
        let mut flat = Vec::with_capacity(rows.len() * cols);
        for row in &rows {
            flat.extend(row.iter().copied());
            flat.extend(std::iter::repeat_n(0.0, cols - row.len()));
        }
        let data = ndarray::Array2::from_shape_vec((rows.len(), cols), flat)
            .map_err(|e| NodeError::new(e.to_string()))?;
        let source = first.payload().as_matrix().expect("checked above");
        let payload = source.with_data(data).map_err(|e| NodeError::new(e.0))?;
        Ok(Some(first.with_payload(Payload::from(payload))))
    }

    fn box_clone(&self) -> Box<dyn InputProgram> {
        Box::new(self.clone())
    }
}

/// The longest transition a reload may ask for, in seconds (an hour): longer would leave a
/// node fading, and its output dependent on when the reload came, for good.
pub const MAX_TRANSITION_S: f64 = 3600.0;

/// A new plan for a running runtime, and how it differs from the running one (Python's
/// `PlanUpdate`). A node id appears in at most one of `added`, `removed`, `restarted`,
/// `updated` and `rerouted`.
#[derive(Default)]
pub struct PlanUpdate {
    /// The new plan.
    pub plan: RunPlan,
    /// The new node objects: exactly one for each id in `added` and `restarted`, and none
    /// for any other id. The runtime refuses an update that breaks this.
    pub nodes: Vec<(Arc<str>, Box<dyn Node>)>,
    /// Nodes to start.
    pub added: Vec<Arc<str>>,
    /// Nodes to stop.
    pub removed: Vec<Arc<str>>,
    /// Nodes to stop, whose new objects (in `nodes`) are then started.
    pub restarted: Vec<Arc<str>>,
    /// New settings for running nodes. The runtime prepares each with its node first
    /// (`rasl_graph::prepare_update`, which builds the new node when the running one cannot
    /// take them in place); one refusal refuses the update. Otherwise the nodes that take
    /// theirs in place do, and the rest are stopped and their new nodes started.
    pub updated: Vec<NewSettings>,
    /// Running nodes whose connections alone changed.
    pub rerouted: Vec<Arc<str>>,
    /// Every change found, for people (`changed graph > node "leds" > max_count`).
    pub changes: Vec<String>,
    /// The changes among them that have no effect until a restart.
    pub ignored: Vec<String>,
    /// The reload's transition, in seconds (0 to [`MAX_TRANSITION_S`]; default 0), measured
    /// on tick time. It drives two things: a running node that takes new settings in place and
    /// eases them moves to them over this time ([`rasl_graph::Node::apply_update_eased`]), and
    /// a sink the update keeps, whose input it changes, fades from the last frame it was given
    /// to the new graph's output over it (crossfade on reload). 0 applies every change and
    /// switches at once. A fade already running goes on with its own length unless the reload
    /// changes that setting's value: a reload that changes only the transition, or sends the
    /// same value at 0 s, does not cut it short (a node restart does).
    pub transition: f64,
}

impl fmt::Debug for PlanUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlanUpdate")
            .field("plan", &self.plan)
            .field("added", &self.added)
            .field("removed", &self.removed)
            .field("restarted", &self.restarted)
            .field(
                "updated",
                &self.updated.iter().map(|u| &u.id).collect::<Vec<_>>(),
            )
            .field("rerouted", &self.rerouted)
            .field("transition", &self.transition)
            .finish()
    }
}

impl PlanUpdate {
    /// An update to `plan` that changes no node.
    pub fn new(plan: RunPlan) -> Self {
        Self {
            plan,
            ..Self::default()
        }
    }

    /// False when every change is ignored: there is nothing to swap.
    pub fn changes_graph(&self) -> bool {
        !(self.added.is_empty()
            && self.removed.is_empty()
            && self.restarted.is_empty()
            && self.updated.is_empty()
            && self.rerouted.is_empty())
    }
}

/// Node objects that do not match the plan they came with: a node the plan runs with no
/// object, an object for a node it does not expect one for, or two objects for one node.
#[derive(Debug, Clone, PartialEq, Eq, Default, thiserror::Error)]
#[error("{}", self.describe())]
pub struct NodeObjectsError {
    /// Nodes that need an object and have none, sorted.
    pub missing: Vec<String>,
    /// Objects for nodes that should not have one, sorted.
    pub unexpected: Vec<String>,
    /// Nodes given more than one object, sorted.
    pub duplicated: Vec<String>,
}

impl NodeObjectsError {
    fn describe(&self) -> String {
        let mut parts = Vec::new();
        for (what, ids) in [
            ("no object for", &self.missing),
            ("an object not expected for", &self.unexpected),
            ("more than one object for", &self.duplicated),
        ] {
            if !ids.is_empty() {
                parts.push(format!("{what} {}", ids.join(", ")));
            }
        }
        format!("node objects do not match the plan: {}", parts.join("; "))
    }

    /// Check that `given` names each of `expected` exactly once and nothing else.
    ///
    /// # Errors
    /// Naming every id that is missing, not expected, or given twice.
    pub fn check<'a>(
        expected: impl IntoIterator<Item = &'a str>,
        given: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), Self> {
        let expected: BTreeSet<&str> = expected.into_iter().collect();
        let mut seen = BTreeSet::new();
        let mut error = Self::default();
        for id in given {
            if !seen.insert(id) {
                error.duplicated.push(id.to_string());
            } else if !expected.contains(id) {
                error.unexpected.push(id.to_string());
            }
        }
        error.missing = expected.difference(&seen).map(|s| s.to_string()).collect();
        error.unexpected.sort();
        error.duplicated.sort();
        error.duplicated.dedup();
        if error == Self::default() {
            Ok(())
        } else {
            Err(error)
        }
    }
}
