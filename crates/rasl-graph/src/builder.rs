//! [`GraphBuilder`]: assembling and validating a graph, and compiling it into an
//! [`ExecutionPlan`]. A port of `graph/builder.py`; every message is Python's text.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use rasl_signal::{get_payload_type, list_payload_types, PayloadType, MATRIX};

use crate::counts::{edge_label, CountResolver, PortKey};
use crate::edge::{Edge, Slice};
use crate::errors::{ConnectError, ConnectProblem, Endpoint, ErrorClass, GraphError};
use crate::graph_input::GraphInputNode;
use crate::node::Node;
use crate::node_map::NodeMap;
use crate::order::{find_back_edges, toposort_with_cycles, EdgeKey};
use crate::plan::ExecutionPlan;
use crate::ports::spec::{InputPortSpec, OutputPortSpec};
use crate::routing::compile_input_programs;
use crate::spec_ext::{has_model, is_matrix};

type Ty = &'static PayloadType;
type Incoming = HashMap<Arc<str>, Vec<Edge>>;

/// The output types resolved so far in one pass over a graph, and which outputs' types
/// follow each other round a loop.
struct TypeCache {
    resolved: HashMap<PortKey, Option<Ty>>,
    /// Each output whose type follows its inputs', by the loop it is in: the strongly
    /// connected component of the graph from each such output to the outputs feeding the
    /// inputs it follows. Two outputs in one component follow each other's types.
    loops: HashMap<PortKey, usize>,
    /// The feeds of joining outputs ([`OutputPortSpec::joins`]) left out of `loops`, as
    /// (output, the output feeding it): those that close a loop at an input after the first,
    /// and at the first when another is fed from outside the loop. The joining output takes its type from its other feeds, and the outputs round the loop
    /// take theirs from it.
    closing: HashSet<(PortKey, PortKey)>,
}

/// What feeds the inputs one output's type follows.
struct TypeFeeds {
    /// Whether it joins them ([`OutputPortSpec::joins`]).
    joins: bool,
    /// The outputs among them whose own type follows inputs, by index, each with whether it
    /// feeds the first input followed.
    followed: Vec<(usize, bool)>,
    /// Whether an output with a type of its own feeds one.
    fed_by_source: bool,
}

impl TypeCache {
    /// Whether output `source`'s type follows output `goal`'s, upstream through outputs
    /// that pass their inputs' types on, where `goal` follows `source`'s directly: then
    /// they are in one loop.
    fn follows_back(&self, source: &PortKey, goal: &PortKey) -> bool {
        source == goal
            || (!self.closing.is_empty() && self.closing.contains(&(goal.clone(), source.clone())))
            || matches!(
                (self.loops.get(source), self.loops.get(goal)),
                (Some(a), Some(b)) if a == b
            )
    }
}

/// An output's payload type and width as [`GraphBuilder::output_shapes`] resolves them.
pub type OutputShape = (Option<Ty>, Option<usize>);

/// Builder for assembling and validating a graph: add nodes, connect them, then
/// [`GraphBuilder::build`] an [`ExecutionPlan`].
#[derive(Debug, Default)]
pub struct GraphBuilder {
    nodes: NodeMap,
    edges: Vec<Edge>,
    /// The indices in `edges` of the edges into each input port, by node then port, in
    /// order: so a connect checks the port's own edges, not every edge.
    into: HashMap<Arc<str>, HashMap<Arc<str>, Vec<usize>>>,
}

/// `node.port` with the slice in config notation, `node.port[a~b]`.
fn label(node: &str, port: &str, slice: Option<Slice>) -> String {
    match slice {
        None => format!("{node}.{port}"),
        Some(s) => format!(
            "{node}.{port}[{}~{}]",
            s.start,
            s.end.map(|e| e.to_string()).unwrap_or_default()
        ),
    }
}

/// A row range in config notation: `rows [a~b]`, `rows [a~]`.
fn rows_text(start: usize, end: Option<usize>) -> String {
    format!(
        "rows [{start}~{}]",
        end.map(|e| e.to_string()).unwrap_or_default()
    )
}

/// Python's repr of a tuple of names: `('a', 'b')`, `('a',)`, `()`.
fn py_tuple<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let items: Vec<String> = names.map(|n| format!("'{n}'")).collect();
    match items.len() {
        1 => format!("({},)", items[0]),
        _ => format!("({})", items.join(", ")),
    }
}

/// Python's `str` of an optional number.
fn py_opt(n: Option<usize>) -> String {
    n.map_or_else(|| "None".to_string(), |n| n.to_string())
}

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

fn pkey(node: &str, port: &str) -> (Arc<str>, Arc<str>) {
    (Arc::from(node), Arc::from(port))
}

/// Whether a type is the generic colour type or another colour type with no model of its
/// own (Python: `model_name` is None, where a non-colour type has no such attribute).
fn model_unknown(ty: Ty) -> bool {
    get_payload_type("color").is_some_and(|color| ty.is_a(color)) && !has_model(ty)
}

impl GraphBuilder {
    /// An empty builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// The nodes added so far, in order.
    pub fn nodes(&self) -> &NodeMap {
        &self.nodes
    }

    /// The edges added so far, in order.
    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }

    /// Add a node.
    ///
    /// # Errors
    /// [`GraphError::DuplicateNode`] if a node of that id is already there.
    pub fn add_node(&mut self, node: Box<dyn Node>) -> Result<(), GraphError> {
        self.nodes
            .insert(node)
            .map_err(|node| GraphError::DuplicateNode(node.id().to_string()))
    }

    fn output_spec(&self, node: &str, port: &str) -> Option<&OutputPortSpec> {
        self.nodes.get(node).and_then(|n| n.outputs().get(port))
    }

    fn input_spec(&self, node: &str, port: &str) -> Option<&InputPortSpec> {
        self.nodes.get(node).and_then(|n| n.inputs().get(port))
    }

    /// Connect an output port to an input port, optionally sliced or repeated.
    ///
    /// # Errors
    /// A [`ConnectError`] naming the problem and both ends: an unknown node (`Key`), an
    /// unknown port, a slice out of range, fixed counts that differ, a duplicate or an
    /// overlapping connection (`Value`), an unregistered or mismatched type, a width that
    /// differs, or a non-matrix sliced, repeated or joined (`Type`).
    #[allow(clippy::too_many_arguments)]
    pub fn connect(
        &mut self,
        source: &str,
        source_port: &str,
        target: &str,
        target_port: &str,
        source_slice: Option<Slice>,
        target_slice: Option<Slice>,
        repeat: usize,
        repeat_until: Option<usize>,
    ) -> Result<(), ConnectError> {
        let src_end = Endpoint::new(source, source_port, source_slice);
        let tgt_end = Endpoint::new(target, target_port, target_slice);
        let err = |problem, class, message: String| {
            ConnectError::new(problem, class, message, src_end.clone(), tgt_end.clone())
        };
        for (node_id, kind) in [(source, "source"), (target, "target")] {
            if !self.nodes.contains(node_id) {
                return Err(err(
                    ConnectProblem::UnknownNode,
                    ErrorClass::Key,
                    format!("Unknown {kind} node '{node_id}'"),
                ));
            }
        }
        let src_node = self.nodes.get(source).expect("checked");
        let tgt_node = self.nodes.get(target).expect("checked");
        if !src_node.outputs().contains(source_port) {
            return Err(err(
                ConnectProblem::UnknownPort,
                ErrorClass::Value,
                format!(
                    "Node '{source}' has no output port '{source_port}'. Available: {}",
                    py_tuple(src_node.outputs().names())
                ),
            ));
        }
        if !tgt_node.inputs().contains(target_port) {
            return Err(err(
                ConnectProblem::UnknownPort,
                ErrorClass::Value,
                format!(
                    "Node '{target}' has no input port '{target_port}'. Available: {}",
                    py_tuple(tgt_node.inputs().names())
                ),
            ));
        }
        let src_spec = src_node.outputs().get(source_port).expect("checked");
        let tgt_spec = tgt_node.inputs().get(target_port).expect("checked");
        let src_label = format!("{source}.{source_port}");
        let tgt_label = format!("{target}.{target_port}");

        for (label, unknown) in [
            (&src_label, src_spec.unknown_type_names()),
            (&tgt_label, tgt_spec.unknown_type_names()),
        ] {
            if !unknown.is_empty() {
                return Err(err(
                    ConnectProblem::UnregisteredType,
                    ErrorClass::Type,
                    format!(
                        "Port {label} names a payload type that is not registered: {}. Registered: {}",
                        unknown
                            .iter()
                            .map(|n| format!("'{n}'"))
                            .collect::<Vec<_>>()
                            .join(", "),
                        list_payload_types().join(", ")
                    ),
                ));
            }
        }

        for (label, slice, max, fixed) in [
            (
                &src_label,
                source_slice,
                src_spec.count.max_count(),
                src_spec.count.fixed_count(),
            ),
            (
                &tgt_label,
                target_slice,
                tgt_spec.count.max_count(),
                tgt_spec.count.fixed_count(),
            ),
        ] {
            if let Some(problem) = slice_out_of_range(label, slice, max, fixed) {
                return Err(err(ConnectProblem::SliceRange, ErrorClass::Value, problem));
            }
        }

        if !src_spec.is_pass_through() {
            if let Some(src_type) = src_spec.primary_type() {
                check_type(
                    src_type,
                    src_spec.known_components(),
                    tgt_spec,
                    &src_end,
                    &tgt_end,
                    format!(
                        "Type mismatch: {source}.{source_port} emits {}, but {target}.{target_port} does not accept it",
                        src_type.class_name
                    ),
                )?;
            }
        }

        let edge = Edge {
            source: Arc::from(source),
            source_port: Arc::from(source_port),
            target: Arc::from(target),
            target_port: Arc::from(target_port),
            source_slice,
            target_slice,
            repeat,
            repeat_until,
        };
        let earlier: Vec<&Edge> = self
            .edges_into(target, target_port)
            .iter()
            .map(|&i| &self.edges[i])
            .collect();
        if let Some(problem) = not_sliceable(&edge, &earlier, &|e| self.declared_type(e)) {
            return Err(err(ConnectProblem::NotSliceable, ErrorClass::Type, problem));
        }
        self.check_count(&edge, src_spec, tgt_spec)?;
        self.check_no_overlap(&edge)?;
        self.into
            .entry(Arc::clone(&edge.target))
            .or_default()
            .entry(Arc::clone(&edge.target_port))
            .or_default()
            .push(self.edges.len());
        self.edges.push(edge);
        Ok(())
    }

    /// The indices in `edges` of the edges into `target.port`, in order.
    fn edges_into(&self, target: &str, port: &str) -> &[usize] {
        self.into
            .get(target)
            .and_then(|ports| ports.get(port))
            .map_or(&[], Vec::as_slice)
    }

    /// Connect the default output of `source` to the default input of `target`.
    ///
    /// # Errors
    /// [`GraphError::UnknownNode`] for an unknown node, [`GraphError::Node`] for a node
    /// without one default port, or what [`GraphBuilder::connect`] returns.
    pub fn connect_default(&mut self, source: &str, target: &str) -> Result<(), GraphError> {
        let Some(src) = self.nodes.get(source) else {
            return Err(GraphError::UnknownNode(format!(
                "Unknown source node '{source}'"
            )));
        };
        let Some(tgt) = self.nodes.get(target) else {
            return Err(GraphError::UnknownNode(format!(
                "Unknown target node '{target}'"
            )));
        };
        let no_default = |node: &str, ports: usize| GraphError::Node {
            node: node.to_string(),
            message: if ports == 0 {
                "Empty port group has no default".to_string()
            } else {
                format!("No default port: group has {ports} ports")
            },
        };
        let src_port = src
            .outputs()
            .get_default()
            .map(|(n, _)| n.to_string())
            .ok_or_else(|| no_default(source, src.outputs().len()))?;
        let tgt_port = tgt
            .inputs()
            .get_default()
            .map(|(n, _)| n.to_string())
            .ok_or_else(|| no_default(target, tgt.inputs().len()))?;
        self.connect(source, &src_port, target, &tgt_port, None, None, 1, None)
            .map_err(GraphError::from)
    }

    /// The type an edge's source declares; `None` for a pass-through or unresolved output.
    fn declared_type(&self, edge: &Edge) -> Option<Ty> {
        let spec = self.output_spec(&edge.source, &edge.source_port)?;
        if spec.is_pass_through() {
            return None;
        }
        spec.primary_type()
    }

    /// Rows the edge carries from a fixed source, repeats included; `None` when unknown.
    fn supplied_rows(edge: &Edge, src_spec: &OutputPortSpec) -> Option<usize> {
        if edge.repeat_until.is_some() {
            return None;
        }
        let fixed = src_spec.count.fixed_count();
        let rows = match edge.source_slice {
            Some(s) => s
                .end
                .map(|e| e.saturating_sub(s.start))
                .or(fixed.map(|n| n.saturating_sub(s.start))),
            None => fixed,
        };
        rows.map(|r| r * edge.repeat.max(1))
    }

    fn check_count(
        &self,
        edge: &Edge,
        src_spec: &OutputPortSpec,
        tgt_spec: &InputPortSpec,
    ) -> Result<(), ConnectError> {
        let supplied = Self::supplied_rows(edge, src_spec);
        let fixed = tgt_spec.count.fixed_count();
        let window = match edge.target_slice {
            Some(s) => s
                .end
                .map(|e| e.saturating_sub(s.start))
                .or(fixed.map(|n| n.saturating_sub(s.start))),
            None => fixed,
        };
        let (Some(supplied), Some(window)) = (supplied, window) else {
            return Ok(());
        };
        if supplied == window {
            return Ok(());
        }
        let repeat = if edge.repeat > 1 {
            format!(" (repeated {} times)", edge.repeat)
        } else {
            String::new()
        };
        let mut error = ConnectError::new(
            ConnectProblem::Count,
            ErrorClass::Value,
            format!(
                "Count mismatch: {} supplies {supplied} elements{repeat}, but {} takes {window}",
                label(&edge.source, &edge.source_port, edge.source_slice),
                label(&edge.target, &edge.target_port, edge.target_slice)
            ),
            Endpoint::source_of(edge),
            Endpoint::target_of(edge),
        );
        error.supplied = Some(supplied as i64);
        error.takes = Some(window as i64);
        Err(error)
    }

    /// The rows of the target port an edge writes, `[start, end)`; end `None` for to the end.
    fn written_rows(&self, edge: &Edge) -> (usize, Option<usize>) {
        let start = edge.target_slice.map_or(0, |s| s.start);
        if let Some(end) = edge.target_slice.and_then(|s| s.end) {
            return (start, Some(end));
        }
        if let Some(until) = edge.repeat_until {
            return (start, Some(start + until));
        }
        let supplied = self
            .output_spec(&edge.source, &edge.source_port)
            .and_then(|spec| Self::supplied_rows(edge, spec));
        (start, supplied.map(|s| start + s))
    }

    fn check_no_overlap(&self, edge: &Edge) -> Result<(), ConnectError> {
        let (start, end) = self.written_rows(edge);
        for other in self
            .edges_into(&edge.target, &edge.target_port)
            .iter()
            .map(|&i| &self.edges[i])
        {
            if other.source == edge.source
                && other.source_port == edge.source_port
                && other.source_slice == edge.source_slice
                && other.target_slice == edge.target_slice
            {
                let mut error = ConnectError::new(
                    ConnectProblem::Duplicate,
                    ErrorClass::Value,
                    format!(
                        "Duplicate connection: {} is already connected to {}",
                        label(&edge.source, &edge.source_port, edge.source_slice),
                        label(&edge.target, &edge.target_port, edge.target_slice)
                    ),
                    Endpoint::source_of(edge),
                    Endpoint::target_of(edge),
                );
                error.other = Some(Endpoint::source_of(other));
                return Err(error);
            }
            let (o_start, o_end) = self.written_rows(other);
            if end.is_none_or(|e| o_start < e)
                && o_end.is_none_or(|e| start < e)
                && Some(start) != end
                && Some(o_start) != o_end
            {
                let mut error = ConnectError::new(
                    ConnectProblem::Overlap,
                    ErrorClass::Value,
                    format!(
                        "Overlapping connections into {}.{}: {} writes {}, which {} already writes ({}). \
                         Give each a target slice that does not overlap",
                        edge.target,
                        edge.target_port,
                        label(&edge.source, &edge.source_port, edge.source_slice),
                        rows_text(start, end),
                        label(&other.source, &other.source_port, other.source_slice),
                        rows_text(o_start, o_end)
                    ),
                    Endpoint::source_of(edge),
                    Endpoint::target_of(edge),
                );
                error.other = Some(Endpoint::source_of(other));
                error.rows = Some((start, end));
                error.other_rows = Some((o_start, o_end));
                return Err(error);
            }
        }
        Ok(())
    }

    /// The payload type an output carries, following pass-through outputs upstream (Python's
    /// `_output_type`).
    fn output_type(
        &self,
        node_id: &str,
        port: &str,
        incoming: &Incoming,
        resolved: &mut TypeCache,
        resolving: &mut HashSet<(Arc<str>, Arc<str>)>,
    ) -> Option<Ty> {
        let key = pkey(node_id, port);
        if let Some(found) = resolved.resolved.get(&key) {
            return *found;
        }
        let spec = self.output_spec(node_id, port)?;
        if !spec.is_pass_through() {
            return spec.primary_type();
        }
        if resolving.contains(&key) {
            return None;
        }
        resolving.insert(key.clone());
        let mut feeds: BTreeMap<String, Option<Ty>> = BTreeMap::new();
        let node = self.nodes.get(node_id).expect("output_spec found it");
        for name in spec.follows_types() {
            let input = node.inputs().get(name);
            let mut feeding: Vec<Option<Ty>> = Vec::new();
            for e in incoming.get(node_id).map_or(&[][..], Vec::as_slice) {
                if &*e.target_port != name
                    || resolved
                        .follows_back(&(Arc::clone(&e.source), Arc::clone(&e.source_port)), &key)
                {
                    continue;
                }
                let fed =
                    self.output_type(&e.source, &e.source_port, incoming, resolved, resolving);
                let received = match (fed, input) {
                    (Some(fed), Some(input)) => Some(input.received_type(fed)),
                    (fed, _) => fed,
                };
                if !feeding.iter().any(|f| match (f, received) {
                    (Some(a), Some(b)) => std::ptr::eq(*a, b),
                    (None, None) => true,
                    _ => false,
                }) {
                    feeding.push(received);
                }
            }
            if !feeding.is_empty() {
                feeds.insert(
                    name.to_string(),
                    if feeding.len() == 1 { feeding[0] } else { None },
                );
            }
        }
        resolving.remove(&key);
        let result = spec.carried_type(&feeds);
        resolved.resolved.insert(key, result);
        result
    }

    /// A cache for one pass resolving output types: empty, with the loops of outputs whose
    /// types follow each other worked out once (Tarjan's strongly connected components,
    /// linear in the outputs and edges), so no lookup walks upstream.
    fn type_cache(&self, incoming: &Incoming) -> TypeCache {
        let mut keys: Vec<PortKey> = Vec::new();
        let mut at: HashMap<PortKey, usize> = HashMap::new();
        for (node_id, node) in self.nodes.iter() {
            for (port, spec) in node.outputs().iter() {
                if !spec.follows_types().is_empty() {
                    let key = (Arc::clone(node_id), Arc::from(port));
                    at.insert(key.clone(), keys.len());
                    keys.push(key);
                }
            }
        }
        let feeds: Vec<TypeFeeds> = keys
            .iter()
            .map(|(node_id, port)| {
                let spec = self.output_spec(node_id, port);
                let followed = spec.map(OutputPortSpec::follows_types).unwrap_or_default();
                let mut feeds = TypeFeeds {
                    joins: spec.is_some_and(|spec| spec.joins.is_some()),
                    followed: Vec::new(),
                    fed_by_source: false,
                };
                for e in incoming.get(node_id).map_or(&[][..], Vec::as_slice) {
                    if !followed.contains(&&*e.target_port) {
                        continue;
                    }
                    match at.get(&(Arc::clone(&e.source), Arc::clone(&e.source_port))) {
                        Some(&n) => feeds.followed.push((n, followed[0] == &*e.target_port)),
                        None => feeds.fed_by_source = true,
                    }
                }
                feeds
            })
            .collect();
        let components = |closing: &HashSet<(usize, usize)>| {
            let next: Vec<Vec<usize>> = feeds
                .iter()
                .enumerate()
                .map(|(at, feeds)| {
                    let kept = feeds.followed.iter().map(|(n, _)| *n);
                    kept.filter(|&n| !closing.contains(&(at, n))).collect()
                })
                .collect();
            strong_components(&next)
        };
        let mut closing: HashSet<(usize, usize)> = HashSet::new();
        let mut loops = components(&closing);
        // A joining output in a loop takes its type from outside it: first cut what closes the
        // loop at an input after the first; then, where the first input still does, that too,
        // if another feed is left to give the type
        for first_too in [false, true] {
            let mut cut = Vec::new();
            for (at, feeds) in feeds.iter().enumerate().filter(|(_, f)| f.joins) {
                let closes = |n: usize| loops[n] == loops[at];
                let outside = feeds.fed_by_source
                    || feeds
                        .followed
                        .iter()
                        .any(|&(n, _)| !closes(n) && !closing.contains(&(at, n)));
                for &(n, first) in &feeds.followed {
                    if closes(n) && if first_too { outside } else { !first } {
                        cut.push((at, n));
                    }
                }
            }
            if !cut.is_empty() {
                closing.extend(cut);
                loops = components(&closing);
            }
        }
        let closing = closing
            .into_iter()
            .map(|(at, n)| (keys[at].clone(), keys[n].clone()))
            .collect();
        TypeCache {
            resolved: HashMap::new(),
            closing,
            loops: keys.into_iter().zip(loops).collect(),
        }
    }

    fn fresh_type(
        &self,
        node: &str,
        port: &str,
        incoming: &Incoming,
        resolved: &mut TypeCache,
    ) -> Option<Ty> {
        self.output_type(node, port, incoming, resolved, &mut HashSet::new())
    }

    fn check_pass_through_types(&self, incoming: &Incoming) -> Result<(), ConnectError> {
        let mut resolved = self.type_cache(incoming);
        for edge in &self.edges {
            let Some(src_spec) = self.output_spec(&edge.source, &edge.source_port) else {
                continue;
            };
            if !src_spec.is_pass_through() {
                continue;
            }
            let src_type =
                self.fresh_type(&edge.source, &edge.source_port, incoming, &mut resolved);
            let tgt_spec = self.input_spec(&edge.target, &edge.target_port);
            let (Some(src_type), Some(tgt_spec)) = (src_type, tgt_spec) else {
                continue;
            };
            let message = format!(
                "Type mismatch: {}.{} passes on {} from its '{}' input, but {}.{} does not accept it",
                edge.source,
                edge.source_port,
                src_type.class_name,
                src_spec.follows_types().join("/"),
                edge.target,
                edge.target_port
            );
            check_type(
                src_type,
                None,
                tgt_spec,
                &Endpoint::source_of(edge),
                &Endpoint::target_of(edge),
                message,
            )
            .map_err(|e| port_type_error(edge, e.problem, e.message.clone(), None, None))?;
        }
        Ok(())
    }

    fn check_fan_in_models(&self, incoming: &Incoming) -> Result<(), ConnectError> {
        let mut resolved = self.type_cache(incoming);
        for (node_id, node) in self.nodes.iter() {
            let followed: HashSet<&str> = node
                .outputs()
                .iter()
                .flat_map(|(_, spec)| spec.follows_types())
                .collect();
            for (port_name, spec) in node.inputs().iter() {
                let is_followed = followed.contains(port_name);
                if !is_followed
                    && (spec.accepts_payload_type(&MATRIX) || spec.device_model.is_some())
                {
                    continue;
                }
                let edges: Vec<&Edge> = incoming
                    .get(node_id)
                    .map_or(&[][..], Vec::as_slice)
                    .iter()
                    .filter(|e| &*e.target_port == port_name)
                    .collect();
                if edges.len() < 2 {
                    continue;
                }
                let typed: Vec<(&Edge, Option<Ty>)> = edges
                    .iter()
                    .map(|e| {
                        (
                            *e,
                            self.fresh_type(&e.source, &e.source_port, incoming, &mut resolved),
                        )
                    })
                    .collect();
                let Some((first_edge, first_type)) = typed
                    .iter()
                    .find_map(|(e, t)| t.filter(|t| has_model(t)).map(|t| (*e, t)))
                else {
                    continue;
                };
                let clash = typed.iter().find_map(|(e, t)| {
                    t.filter(|t| !std::ptr::eq(*t, first_type) && !model_unknown(t))
                        .map(|t| (*e, t))
                });
                let Some((edge, other)) = clash else {
                    continue;
                };
                let whose = if is_followed {
                    format!("one port whose type {node_id} passes on")
                } else {
                    format!("{node_id}.{port_name}")
                };
                return Err(port_type_error(
                    edge,
                    ConnectProblem::Type,
                    format!(
                        "Type mismatch: {}.{} brings {} to {node_id}.{port_name}, which {}.{} feeds {}; \
                         {whose} takes colours of one model only: convert them with a Color node",
                        edge.source,
                        edge.source_port,
                        other.class_name,
                        first_edge.source,
                        first_edge.source_port,
                        first_type.class_name
                    ),
                    None,
                    None,
                ));
            }
        }
        Ok(())
    }

    fn check_pass_through_widths(
        &self,
        incoming: &Incoming,
        counts: &CountResolver<'_>,
    ) -> Result<(), ConnectError> {
        let mut resolved = self.type_cache(incoming);
        self.check_carried_widths(incoming, counts, &mut resolved)?;
        for edge in &self.edges {
            let src_spec = self.output_spec(&edge.source, &edge.source_port);
            let tgt_spec = self.input_spec(&edge.target, &edge.target_port);
            let (Some(src_spec), Some(tgt_spec)) = (src_spec, tgt_spec) else {
                continue;
            };
            if !src_spec.is_pass_through() {
                continue;
            }
            let width = counts.components(&edge.source, &edge.source_port);
            let src_type =
                self.fresh_type(&edge.source, &edge.source_port, incoming, &mut resolved);
            let (Some(width), Some(src_type)) = (width, src_type) else {
                continue;
            };
            let Err(error) = check_type(
                src_type,
                Some(width),
                tgt_spec,
                &Endpoint::source_of(edge),
                &Endpoint::target_of(edge),
                String::new(),
            ) else {
                continue;
            };
            if error.problem != ConnectProblem::Components {
                continue;
            }
            let (origin, via) = self.width_origin(edge, incoming, counts, width);
            let takes = error
                .message
                .split_once(", but ")
                .map_or("", |(_, rest)| rest);
            let supplies = if via.is_empty() {
                format!(
                    "{}.{} passes on {width} columns from its '{}' input",
                    edge.source,
                    edge.source_port,
                    src_spec.follows_types().join("/")
                )
            } else {
                format!(
                    "{}.{} emits {width} columns, passed on by graph input{} {}",
                    origin.source,
                    origin.source_port,
                    if via.len() > 1 { "s" } else { "" },
                    via.join(" -> ")
                )
            };
            return Err(port_type_error(
                origin,
                ConnectProblem::Components,
                format!("Component mismatch: {supplies}, but {takes}"),
                error.supplied,
                error.takes,
            ));
        }
        Ok(())
    }

    fn check_carried_widths(
        &self,
        incoming: &Incoming,
        counts: &CountResolver<'_>,
        resolved: &mut TypeCache,
    ) -> Result<(), ConnectError> {
        for (node_id, node) in self.nodes.iter() {
            for (port_name, spec) in node.outputs().iter() {
                if !spec.is_pass_through() {
                    continue;
                }
                let carried = self.fresh_type(node_id, port_name, incoming, resolved);
                let Some(carried) = carried else {
                    continue;
                };
                let Some(fixed) = carried.components else {
                    continue;
                };
                if spec
                    .primary_type()
                    .is_some_and(|p| std::ptr::eq(p, carried))
                {
                    continue;
                }
                let Some(width) = counts.components(node_id, port_name) else {
                    continue;
                };
                if width == fixed {
                    continue;
                }
                let mut found = None;
                for name in spec.follows_types() {
                    let edge = incoming
                        .get(node_id)
                        .and_then(|edges| edges.iter().find(|e| &*e.target_port == name));
                    if let Some(edge) = edge {
                        let fed =
                            self.fresh_type(&edge.source, &edge.source_port, incoming, resolved);
                        if fed.is_some_and(|f| std::ptr::eq(f, carried)) {
                            found = Some((edge, name));
                            break;
                        }
                    }
                }
                let Some((edge, name)) = found else {
                    continue;
                };
                return Err(port_type_error(
                    edge,
                    ConnectProblem::Components,
                    format!(
                        "Component mismatch: {node_id}.{port_name} carries {} ({fixed} wide) from its '{name}' input, \
                         but its inputs make it {width} wide",
                        carried.class_name
                    ),
                    Some(width as i64),
                    Some(fixed as i64),
                ));
            }
        }
        Ok(())
    }

    /// The edge a pass-through's `width` came in on, through graph-type inputs only, and
    /// those inputs, outermost first.
    fn width_origin<'e>(
        &self,
        edge: &'e Edge,
        incoming: &'e Incoming,
        counts: &CountResolver<'_>,
        width: usize,
    ) -> (&'e Edge, Vec<String>) {
        let mut origin = edge;
        let mut via: Vec<String> = Vec::new();
        while self
            .nodes
            .get(&origin.source)
            .is_some_and(|n| n.as_any().is::<GraphInputNode>())
        {
            via.insert(0, origin.source.to_string());
            let feeding: Vec<&Edge> = incoming
                .get(&origin.source)
                .map_or(&[][..], Vec::as_slice)
                .iter()
                .filter(|e| &*e.target_port == "in")
                .collect();
            let found = feeding
                .iter()
                .find(|e| counts.components(&e.source, &e.source_port) == Some(width))
                .or(feeding.first());
            match found {
                Some(e) => origin = e,
                None => break,
            }
        }
        (origin, via)
    }

    fn check_pass_through_sliceable(&self, incoming: &Incoming) -> Result<(), ConnectError> {
        let resolved = std::cell::RefCell::new(self.type_cache(incoming));
        let is_pass_through = |e: &Edge| {
            self.output_spec(&e.source, &e.source_port)
                .is_some_and(OutputPortSpec::is_pass_through)
        };
        let type_of = |e: &Edge| {
            self.fresh_type(
                &e.source,
                &e.source_port,
                incoming,
                &mut resolved.borrow_mut(),
            )
        };
        for (index, edge) in self.edges.iter().enumerate() {
            let earlier: Vec<&Edge> = self
                .edges_into(&edge.target, &edge.target_port)
                .iter()
                .take_while(|&&i| i < index)
                .map(|&i| &self.edges[i])
                .collect();
            if !is_pass_through(edge) && !earlier.iter().any(|e| is_pass_through(e)) {
                continue;
            }
            if let Some(problem) = not_sliceable(edge, &earlier, &type_of) {
                return Err(port_type_error(
                    edge,
                    ConnectProblem::NotSliceable,
                    problem,
                    None,
                    None,
                ));
            }
        }
        Ok(())
    }

    fn check_value_multiples(&self, incoming: &Incoming) -> Result<(), ConnectError> {
        for (node_id, node) in self.nodes.iter() {
            let Some(edges) = incoming.get(node_id) else {
                continue;
            };
            let mut by_port: Vec<(&str, Vec<&Edge>)> = Vec::new();
            for edge in edges {
                match by_port.iter_mut().find(|(p, _)| *p == &*edge.target_port) {
                    Some((_, list)) => list.push(edge),
                    None => by_port.push((&edge.target_port, vec![edge])),
                }
            }
            for (port_name, port_edges) in by_port {
                let Some(spec) = node.inputs().get(port_name) else {
                    continue;
                };
                let Some(multiple) = spec.values_multiple_of else {
                    continue;
                };
                if port_edges.iter().any(|e| {
                    self.declared_type(e)
                        .is_some_and(|t| t.components.is_some())
                }) {
                    continue;
                }
                let Some(total) = self.supplied_values(spec, &port_edges) else {
                    continue;
                };
                if total % multiple == 0 {
                    continue;
                }
                let first = port_edges[0];
                return Err(port_type_error(
                    first,
                    ConnectProblem::Multiple,
                    self.values_message(node_id, port_name, &port_edges, total, multiple),
                    Some(total as i64),
                    Some(multiple as i64),
                ));
            }
        }
        Ok(())
    }

    fn values_message(
        &self,
        node_id: &str,
        port_name: &str,
        edges: &[&Edge],
        total: usize,
        multiple: usize,
    ) -> String {
        let sources: Vec<String> = edges
            .iter()
            .map(|edge| {
                let spec = self
                    .output_spec(&edge.source, &edge.source_port)
                    .expect("connected");
                format!(
                    "{} ({} rows × {})",
                    label(&edge.source, &edge.source_port, edge.source_slice),
                    py_opt(Self::supplied_rows(edge, spec)),
                    py_opt(spec.known_components())
                )
            })
            .collect();
        let mut message = format!(
            "Value count mismatch: {node_id}.{port_name} is supplied {total} values by {}, which is not a multiple of {multiple}",
            sources.join(", ")
        );
        let only = edges[0];
        if edges.len() == 1 && only.source_slice.is_none() && only.repeat <= 1 {
            let spec = self
                .output_spec(&only.source, &only.source_port)
                .expect("connected");
            let width = spec.known_components().unwrap_or(1).max(1);
            let rows = total / width;
            let step = multiple / gcd(multiple, width);
            let fits = rows - rows % step;
            if fits > 0 {
                message.push_str(&format!(
                    "; supply a multiple of {multiple} values, e.g. connect {}.{}[0~{fits}]",
                    only.source, only.source_port
                ));
            }
        }
        message
    }

    /// Values (rows × columns) in the frame a port receives, or `None` when unknown.
    fn supplied_values(&self, spec: &InputPortSpec, edges: &[&Edge]) -> Option<usize> {
        let mut widths = Vec::new();
        let mut ends = Vec::new();
        for edge in edges {
            let src_spec = self.output_spec(&edge.source, &edge.source_port)?;
            Self::supplied_rows(edge, src_spec)?;
            let width = src_spec.known_components()?;
            let end = self.written_rows(edge).1?;
            widths.push(width);
            ends.push(end);
        }
        let only = edges[0];
        if edges.len() == 1
            && only.source_slice.is_none()
            && only.target_slice.is_none()
            && only.repeat <= 1
            && only.repeat_until.is_none()
        {
            return Some(ends[0] * widths[0]);
        }
        let rows = ends
            .iter()
            .copied()
            .chain([spec.count.fixed_count().unwrap_or(0)])
            .max()
            .unwrap_or(0);
        let cols = spec
            .known_components()
            .unwrap_or_else(|| widths.iter().copied().chain([1]).max().unwrap_or(1));
        Some(rows * cols)
    }

    fn incoming(&self) -> Incoming {
        let mut incoming: Incoming = self
            .nodes
            .ids()
            .map(|id| (Arc::clone(id), Vec::new()))
            .collect();
        for edge in &self.edges {
            incoming
                .entry(Arc::clone(&edge.target))
                .or_default()
                .push(edge.clone());
        }
        incoming
    }

    /// The edges out of each node, the node order, the cycles and the back edges.
    #[allow(clippy::type_complexity)]
    fn ordering(
        &self,
    ) -> (
        Vec<(Arc<str>, Vec<Edge>)>,
        Vec<Arc<str>>,
        Vec<Vec<String>>,
        std::collections::BTreeSet<EdgeKey>,
    ) {
        let mut adjacency: Vec<(Arc<str>, Vec<Edge>)> = self
            .nodes
            .ids()
            .map(|id| (Arc::clone(id), Vec::new()))
            .collect();
        let position: HashMap<&str, usize> = adjacency
            .iter()
            .enumerate()
            .map(|(i, (id, _))| (&**id, i))
            .collect();
        let mut out: Vec<Vec<Edge>> = vec![Vec::new(); adjacency.len()];
        for edge in &self.edges {
            if let Some(&i) = position.get(&*edge.source) {
                out[i].push(edge.clone());
            }
        }
        for ((_, edges), list) in adjacency.iter_mut().zip(out) {
            *edges = list;
        }
        let feedback: HashSet<(Arc<str>, Arc<str>)> = self
            .nodes
            .iter()
            .flat_map(|(id, node)| {
                node.inputs()
                    .iter()
                    .filter(|(_, spec)| spec.feedback)
                    .map(|(port, _)| (Arc::clone(id), Arc::<str>::from(port)))
                    .collect::<Vec<_>>()
            })
            .collect();
        let forward: Vec<Edge> = self
            .edges
            .iter()
            .filter(|e| !feedback.contains(&(Arc::clone(&e.target), Arc::clone(&e.target_port))))
            .cloned()
            .collect();
        let ids: Vec<Arc<str>> = self.nodes.ids().cloned().collect();
        let (order, cycles) = toposort_with_cycles(&ids, &forward);
        let back = find_back_edges(&adjacency, &feedback);
        (adjacency, order, cycles, back)
    }

    fn output_types(&self, incoming: &Incoming) -> BTreeMap<PortKey, Ty> {
        let mut resolved = self.type_cache(incoming);
        let mut types = BTreeMap::new();
        for (node_id, node) in self.nodes.iter() {
            for (port, _) in node.outputs().iter() {
                if let Some(carried) = self.fresh_type(node_id, port, incoming, &mut resolved) {
                    types.insert((Arc::clone(node_id), Arc::from(port)), carried);
                }
            }
        }
        types
    }

    /// Each output port's payload type and width as the edges added so far resolve them,
    /// checking nothing: a view of a graph that may not build (the editor's).
    pub fn output_shapes(&self) -> BTreeMap<PortKey, OutputShape> {
        let incoming = self.incoming();
        let (_, order, _, back) = self.ordering();
        let types = self.output_types(&incoming);
        let mut counts = CountResolver::new(&self.nodes, &incoming, &order, &back, &types);
        counts.settle();
        let mut shapes = BTreeMap::new();
        for (node_id, node) in self.nodes.iter() {
            for (port, _) in node.outputs().iter() {
                let key = (Arc::clone(node_id), Arc::from(port));
                let shape = (types.get(&key).copied(), counts.components(node_id, port));
                shapes.insert(key, shape);
            }
        }
        shapes
    }

    /// Validate the graph and compile it into an [`ExecutionPlan`].
    ///
    /// Cycles are found and warned about (the plan's `cycle_warning`, also logged), unless
    /// `allow_cycles` is false, when they are an error. An edge into a feedback port is
    /// always a back edge: it is left out of the order and of the cycle search.
    ///
    /// # Errors
    /// [`GraphError::Cycle`] for a cycle not allowed; [`GraphError::Node`] for a node
    /// refusing its connections; a [`ConnectError`] on an edge (Python's `PortTypeError`,
    /// `PortValuesError`, `PortCountError`) for a pass-through type or width its target
    /// does not take, colours of different models meeting at a port that cannot hand them
    /// on, a non-matrix sliced, repeated or joined, a value count that is not a multiple,
    /// or an element count that cannot be resolved or does not fit.
    pub fn build(self, allow_cycles: bool) -> Result<ExecutionPlan, GraphError> {
        let (adjacency, order, cycles, back_edges) = self.ordering();
        let mut cycle_warning = None;
        if !cycles.is_empty() {
            let lines: Vec<String> = cycles
                .iter()
                .map(|cycle| {
                    let mut path = cycle.clone();
                    path.push(cycle[0].clone());
                    format!("  {}", path.join(" → "))
                })
                .collect();
            let message = format!(
                "Cycle(s) detected in graph:\n{}\n\nNodes in cycles may receive stale data on first frame.",
                lines.join("\n")
            );
            if !allow_cycles {
                return Err(GraphError::Cycle(message));
            }
            tracing::warn!(target: "rasl.graph", "{message}");
            cycle_warning = Some(message);
        }

        let incoming = self.incoming();
        self.check_pass_through_types(&incoming)?;
        self.check_fan_in_models(&incoming)?;
        self.check_pass_through_sliceable(&incoming)?;
        self.check_value_multiples(&incoming)?;

        for (node_id, node) in self.nodes.iter() {
            let edges = incoming.get(node_id).map_or(&[][..], Vec::as_slice);
            node.validate_connections(edges)
                .map_err(|message| GraphError::Node {
                    node: node_id.to_string(),
                    message,
                })?;
        }

        let output_types = self.output_types(&incoming);
        let mut counts =
            CountResolver::new(&self.nodes, &incoming, &order, &back_edges, &output_types);
        counts.resolve()?;
        self.check_pass_through_widths(&incoming, &counts)?;
        let input_programs =
            compile_input_programs(&self.nodes, &incoming, &back_edges, &counts.inputs)?;
        let input_counts = counts.inputs.clone();
        let output_counts = counts
            .outputs
            .iter()
            .filter_map(|(k, v)| v.map(|v| (k.clone(), v)))
            .collect();
        let GraphBuilder { nodes, edges, .. } = self;
        Ok(ExecutionPlan::new(
            nodes,
            adjacency,
            order,
            input_programs,
            back_edges,
            input_counts,
            output_counts,
            output_types,
            cycle_warning,
            edges,
        ))
    }
}

/// The strongly connected component of each vertex of the graph whose edges out of vertex
/// `v` are `next[v]` (Tarjan's algorithm, iterative so a long chain cannot overflow the
/// stack): linear in the vertices and edges.
fn strong_components(next: &[Vec<usize>]) -> Vec<usize> {
    const NONE: usize = usize::MAX;
    let count = next.len();
    let (mut index, mut low) = (vec![NONE; count], vec![0; count]);
    let mut on_stack = vec![false; count];
    let mut component = vec![NONE; count];
    let (mut stack, mut work) = (Vec::new(), Vec::new());
    let (mut visited, mut components) = (0, 0);
    for root in 0..count {
        if index[root] != NONE {
            continue;
        }
        work.push((root, 0));
        while let Some(&(v, i)) = work.last() {
            if index[v] == NONE {
                index[v] = visited;
                low[v] = visited;
                visited += 1;
                stack.push(v);
                on_stack[v] = true;
            }
            if let Some(&w) = next[v].get(i) {
                if let Some(top) = work.last_mut() {
                    top.1 += 1;
                }
                if index[w] == NONE {
                    work.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
                continue;
            }
            work.pop();
            if let Some(&(u, _)) = work.last() {
                low[u] = low[u].min(low[v]);
            }
            if low[v] == index[v] {
                while let Some(w) = stack.pop() {
                    on_stack[w] = false;
                    component[w] = components;
                    if w == v {
                        break;
                    }
                }
                components += 1;
            }
        }
    }
    component
}

/// A build-time error on an edge (Python's `PortTypeError`).
fn port_type_error(
    edge: &Edge,
    problem: ConnectProblem,
    message: String,
    supplied: Option<i64>,
    takes: Option<i64>,
) -> ConnectError {
    ConnectError::on_edge(edge, problem, message).with_numbers(supplied, takes)
}

/// Why a slice reaches past the end of a port, or `None` when it does not; a port with no
/// fixed count and no maximum has no end to check.
fn slice_out_of_range(
    label: &str,
    slice: Option<Slice>,
    max: Option<usize>,
    fixed: Option<usize>,
) -> Option<String> {
    let (slice, limit) = (slice?, max?);
    if slice.start >= limit || slice.end.is_some_and(|e| e > limit) {
        let end = slice.end.map(|e| e.to_string()).unwrap_or_default();
        let size = if fixed.is_some() {
            format!("has {limit} elements")
        } else {
            format!("has at most {limit} elements")
        };
        return Some(format!(
            "Slice [{}:{end}] is out of range for port {label}, which {size}",
            slice.start
        ));
    }
    None
}

/// Refuse a source type the target does not take, as is or by coercion, or a known width
/// that differs from what it takes.
fn check_type(
    src_type: Ty,
    src_components: Option<usize>,
    tgt_spec: &InputPortSpec,
    src_end: &Endpoint,
    tgt_end: &Endpoint,
    mismatch: String,
) -> Result<(), ConnectError> {
    let port = |e: &Endpoint| format!("{}.{}", e.node, e.port.as_deref().unwrap_or("None"));
    if !tgt_spec.accepts_payload_type(src_type) {
        let Some(target_type) = tgt_spec.coercion_target(src_type) else {
            return Err(ConnectError::new(
                ConnectProblem::Type,
                ErrorClass::Type,
                mismatch,
                src_end.clone(),
                tgt_end.clone(),
            ));
        };
        if let (Some(takes), Some(supplied)) = (target_type.components, src_components) {
            if supplied != takes {
                return Err(ConnectError::new(
                    ConnectProblem::Components,
                    ErrorClass::Type,
                    format!(
                        "Component mismatch: {} emits {supplied} columns, but {} takes {} ({takes} components)",
                        port(src_end),
                        port(tgt_end),
                        target_type.class_name
                    ),
                    src_end.clone(),
                    tgt_end.clone(),
                )
                .with_numbers(Some(supplied as i64), Some(takes as i64)));
            }
        }
    }
    if let (Some(width), Some(supplied)) = (tgt_spec.components, src_components) {
        if supplied != width {
            return Err(ConnectError::new(
                ConnectProblem::Components,
                ErrorClass::Type,
                format!(
                    "Component mismatch: {} emits {supplied} columns, but {} takes rows of {width}",
                    port(src_end),
                    port(tgt_end)
                ),
                src_end.clone(),
                tgt_end.clone(),
            )
            .with_numbers(Some(supplied as i64), Some(width as i64)));
        }
    }
    Ok(())
}

/// Why `edge` cannot be routed because a source is not a matrix; `None` when it can
/// (owner, 2026-11-20, Q13). `earlier` holds the edges already into its port; a source whose
/// type is unknown (`type_of` gives `None`) is not judged.
fn not_sliceable(
    edge: &Edge,
    earlier: &[&Edge],
    type_of: &dyn Fn(&Edge) -> Option<Ty>,
) -> Option<String> {
    let not_matrix = |e: &Edge| type_of(e).filter(|t| !is_matrix(t));
    let mut kind = not_matrix(edge);
    if let Some(k) = kind {
        if edge.source_slice.is_some()
            || edge.target_slice.is_some()
            || edge.repeat > 1
            || edge.repeat_until.is_some()
        {
            return Some(format!(
                "Not sliceable: {} emits {}, which is not a matrix, so it cannot be sliced or repeated into {}",
                edge_label(edge, true),
                k.class_name,
                edge_label(edge, false)
            ));
        }
    }
    if earlier.is_empty() {
        return None;
    }
    let mut culprit = edge;
    if kind.is_none() {
        culprit = earlier
            .iter()
            .copied()
            .find(|e| not_matrix(e).is_some())
            .unwrap_or(edge);
        kind = not_matrix(culprit);
    }
    let kind = kind?;
    Some(format!(
        "Not sliceable: {} emits {}, which is not a matrix, so it cannot share {}.{} with another connection",
        edge_label(culprit, true),
        kind.class_name,
        edge.target,
        edge.target_port
    ))
}

#[cfg(test)]
mod tests {
    use super::strong_components;

    /// Whether `a` and `b` are in one component.
    fn together(components: &[usize], a: usize, b: usize) -> bool {
        components[a] == components[b]
    }

    #[test]
    fn test_strong_components_join_loops_and_only_loops() {
        // 0 -> 1 -> 2 -> 0 a loop; 2 -> 3 -> 4 a tail; 4 -> 4 a self-loop; 5 alone
        let next = vec![vec![1], vec![2], vec![0, 3], vec![4], vec![4], vec![]];
        let c = strong_components(&next);
        assert!(together(&c, 0, 1) && together(&c, 1, 2));
        assert!(!together(&c, 2, 3) && !together(&c, 3, 4) && !together(&c, 4, 5));
        assert!(!together(&c, 0, 5));
    }

    #[test]
    fn test_strong_components_walk_a_long_chain_without_recursing() {
        // A loop 100 000 long: one component, and no stack overflow
        let count = 100_000;
        let next: Vec<Vec<usize>> = (0..count).map(|i| vec![(i + 1) % count]).collect();
        let c = strong_components(&next);
        assert!(c.iter().all(|&x| x == c[0]));
        // The same chain open at the end: every vertex its own component
        let open: Vec<Vec<usize>> = (0..count)
            .map(|i| if i + 1 < count { vec![i + 1] } else { vec![] })
            .collect();
        let c = strong_components(&open);
        let mut seen = c.clone();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), count);
    }
}
