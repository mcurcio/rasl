//! Element counts: how many elements every connected port carries, fixed when the plan is
//! built. A port of `graph/counts.py`.
//!
//! Owner, 2026-11-21 (rasl-00l): connection sizes are fixed once configuration is complete,
//! so a port's length never depends on which of its sources have written. An output's count
//! comes from, in order: its spec's fixed `count`; the node's
//! [`Node::output_counts`](crate::Node::output_counts) hook; the input its spec names in
//! `count_of` or `same_as`.
//!
//! An input's count is the furthest element its connections write: a target slice's end,
//! `start + repeat_until`, or `start` plus what the source supplies (its slice of the
//! source's count, times `repeat`); a fixed-count spec must hold them all. A back edge's
//! source comes later in the order, so counts are resolved in repeated passes until nothing
//! changes; a cycle whose counts only follow one another has none, which is a load error.
//!
//! A port whose payload is not a matrix (a counter) has no elements to count. A connected
//! port whose count cannot be resolved is a load error, placed on a connection into it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use rasl_signal::PayloadType;

use crate::edge::Edge;
use crate::errors::{ConnectError, ConnectProblem, GraphError};
use crate::node::{InputCountError, InputSize};
use crate::node_map::NodeMap;
use crate::order::{edge_key, EdgeKey};
use crate::spec_ext::is_matrix;

/// `(node id, port name)`.
pub type PortKey = (Arc<str>, Arc<str>);

fn key(node: &Arc<str>, port: &str) -> PortKey {
    (Arc::clone(node), Arc::from(port))
}

fn label(node: &str, port: &str) -> String {
    format!("{node}.{port}")
}

/// `node.port` with the edge's slice on that side in config notation, `node.port[a~b]`.
pub(crate) fn edge_label(edge: &Edge, source: bool) -> String {
    let (node, port, slice) = if source {
        (&edge.source, &edge.source_port, edge.source_slice)
    } else {
        (&edge.target, &edge.target_port, edge.target_slice)
    };
    match slice {
        None => format!("{node}.{port}"),
        Some(s) => format!(
            "{node}.{port}[{}~{}]",
            s.start,
            s.end.map(|e| e.to_string()).unwrap_or_default()
        ),
    }
}

/// A count error on a connection (Python's `PortCountError`).
fn count_error(edge: &Edge, message: String) -> ConnectError {
    ConnectError::on_edge(edge, ConnectProblem::Count, message)
}

/// Works out every port's element count for a graph, in topological order.
pub struct CountResolver<'a> {
    nodes: &'a NodeMap,
    incoming: &'a HashMap<Arc<str>, Vec<Edge>>,
    order: &'a [Arc<str>],
    back: &'a BTreeSet<EdgeKey>,
    /// The payload type each output port carries, where known.
    types: &'a BTreeMap<PortKey, &'static PayloadType>,
    /// Each counted input port's element count.
    pub inputs: BTreeMap<PortKey, usize>,
    /// Each counted output port's element count, `None` where unknown.
    pub outputs: BTreeMap<PortKey, Option<usize>>,
    uncounted: BTreeSet<PortKey>,
    out_components: BTreeMap<PortKey, Option<usize>>,
}

impl<'a> CountResolver<'a> {
    /// Hold the graph; [`CountResolver::resolve`] does the work.
    pub fn new(
        nodes: &'a NodeMap,
        incoming: &'a HashMap<Arc<str>, Vec<Edge>>,
        order: &'a [Arc<str>],
        back: &'a BTreeSet<EdgeKey>,
        types: &'a BTreeMap<PortKey, &'static PayloadType>,
    ) -> Self {
        Self {
            nodes,
            incoming,
            order,
            back,
            types,
            inputs: BTreeMap::new(),
            outputs: BTreeMap::new(),
            uncounted: BTreeSet::new(),
            out_components: BTreeMap::new(),
        }
    }

    /// Values per element an output port carries once resolved, or `None` when unknown.
    pub fn components(&self, node: &str, port: &str) -> Option<usize> {
        self.out_components
            .get(&(Arc::from(node), Arc::from(port)))
            .copied()
            .flatten()
    }

    fn is_back(&self, edge: &Edge) -> bool {
        self.back.contains(&edge_key(edge))
    }

    fn source_count(&self, edge: &Edge) -> Option<usize> {
        self.outputs
            .get(&(Arc::clone(&edge.source), Arc::clone(&edge.source_port)))
            .copied()
            .flatten()
    }

    /// Elements the edge carries from its source, repeats included; `None` if unknown, and
    /// with `repeat_until`, which sizes the edge by what it fills instead.
    /// Negative when a source slice starts past the source's count, as in Python.
    pub fn supplied(&self, edge: &Edge) -> Option<i64> {
        if edge.repeat_until.is_some() {
            return None;
        }
        let rows = match edge.source_slice {
            Some(s) if s.end.is_some() => Some(s.end.unwrap_or(0) as i64 - s.start as i64),
            slice => {
                let start = slice.map_or(0, |s| s.start);
                self.source_count(edge)
                    .map(|count| count as i64 - start as i64)
            }
        };
        rows.map(|r| r * edge.repeat.max(1) as i64)
    }

    /// The elements of its target port the edge writes, `[start, end)`; end `None` if unknown.
    /// The end is below `start` when the edge supplies a negative count ([`Self::supplied`]).
    pub fn written(&self, edge: &Edge) -> (usize, Option<i64>) {
        let start = edge.target_slice.map_or(0, |s| s.start);
        if let Some(end) = edge.target_slice.and_then(|s| s.end) {
            return (start, Some(end as i64));
        }
        if let Some(until) = edge.repeat_until {
            return (start, Some((start + until) as i64));
        }
        (start, self.supplied(edge).map(|s| start as i64 + s))
    }

    /// Resolve every port's count, then check every connection against them.
    ///
    /// # Errors
    /// A count error (Python's `PortCountError`) on a connection whose count cannot be
    /// resolved or does not fit, or [`GraphError::Node`] for a hook refusing a node with no
    /// connection to place it on.
    pub fn resolve(&mut self) -> Result<(), GraphError> {
        self.settle();
        for node_id in self.order {
            self.resolve_node(node_id, true)?;
        }
        for node_id in self.order {
            for edge in self.incoming.get(node_id).map_or(&[][..], Vec::as_slice) {
                self.check_edge(edge)?;
            }
        }
        Ok(())
    }

    /// Work out every count and width the graph fixes, checking nothing: `resolve` without
    /// its errors. A hook that refuses its inputs gives no counts here.
    pub fn settle(&mut self) {
        for _ in 0..=self.order.len() {
            let before = (
                self.inputs.clone(),
                self.outputs.clone(),
                self.out_components.clone(),
            );
            for node_id in self.order {
                // Hook errors count only in resolve's last pass
                let _ = self.resolve_node(node_id, false);
            }
            if (&self.inputs, &self.outputs, &self.out_components)
                == (&before.0, &before.1, &before.2)
            {
                break;
            }
        }
    }

    fn resolve_node(&mut self, node_id: &Arc<str>, last: bool) -> Result<(), GraphError> {
        let Some(node) = self.nodes.get(node_id) else {
            return Ok(());
        };
        let incoming = self.incoming.get(node_id).map_or(&[][..], Vec::as_slice);
        let mut edges_by_port: BTreeMap<&str, Vec<&Edge>> = BTreeMap::new();
        for edge in incoming {
            edges_by_port
                .entry(&edge.target_port)
                .or_default()
                .push(edge);
        }

        let mut sizes: BTreeMap<String, InputSize> = BTreeMap::new();
        for (name, spec) in node.inputs().iter() {
            let edges = edges_by_port.get(name).cloned().unwrap_or_default();
            let forward: Vec<&Edge> = edges.iter().copied().filter(|e| !self.is_back(e)).collect();
            let mut sizing = forward.clone();
            sizing.extend(edges.iter().copied().filter(|e| {
                self.is_back(e) && (end_without_source(e) || self.source_count(e).is_some())
            }));
            if !forward.is_empty()
                && forward.iter().all(|e| {
                    self.uncounted
                        .contains(&(Arc::clone(&e.source), Arc::clone(&e.source_port)))
                })
            {
                sizes.insert(name.to_string(), InputSize::default());
                continue;
            }
            let pending = sizing.len() < edges.len();
            let fixed = spec.count.fixed_count();
            let count = if pending {
                fixed
            } else {
                self.input_count(fixed, &sizing)
            };
            let components = spec.known_components().or_else(|| {
                let widths: Vec<Option<usize>> = edges
                    .iter()
                    .map(|e| {
                        self.out_components
                            .get(&(Arc::clone(&e.source), Arc::clone(&e.source_port)))
                            .copied()
                            .flatten()
                    })
                    .collect();
                if widths.is_empty() || widths.iter().any(Option::is_none) {
                    None
                } else {
                    widths.into_iter().flatten().max()
                }
            });
            sizes.insert(name.to_string(), InputSize { count, components });
            if let Some(count) = count {
                self.inputs.insert(key(node_id, name), count);
            }
        }

        let computed = match node.output_counts(&sizes) {
            Ok(c) => c,
            Err(error) if last => return Err(self.hook_error(node_id, &edges_by_port, error)),
            Err(_) => BTreeMap::new(),
        };

        for (name, spec) in node.outputs().iter() {
            let k = key(node_id, name);
            if spec.primary_type().is_some_and(|t| !is_matrix(t)) {
                self.uncounted.insert(k);
                continue;
            }
            let follows = spec.count_follows().and_then(|f| sizes.get(f)).copied();
            let hooked = computed.get(name).copied().unwrap_or_default();
            let count = spec
                .count
                .fixed_count()
                .or(hooked.count)
                .or_else(|| follows.and_then(|f| f.count));
            self.outputs.insert(k.clone(), count);
            // A pass-through declared as a base type (a color of any model) is as wide as the
            // type it carries (HSBK has 4 columns), not as the base
            let carried = self.types.get(&k).and_then(|t| t.components);
            let mut components = match (spec.components, spec.known_components(), carried) {
                (None, Some(_), Some(width)) if spec.is_pass_through() => Some(width),
                (_, known, _) => known.or(hooked.components),
            };
            if components.is_none() && spec.is_pass_through() {
                components = follows.and_then(|f| f.components);
            }
            self.out_components.insert(k, components);
        }
        Ok(())
    }

    fn hook_error(
        &self,
        node_id: &str,
        edges_by_port: &BTreeMap<&str, Vec<&Edge>>,
        error: InputCountError,
    ) -> GraphError {
        let edge = edges_by_port
            .get(error.port.as_str())
            .and_then(|edges| edges.first().copied())
            .or_else(|| self.incoming.get(node_id).and_then(|edges| edges.first()));
        match edge {
            Some(edge) => count_error(edge, error.message).into(),
            None => GraphError::Node {
                node: node_id.to_string(),
                message: format!("Node '{node_id}': {}", error.message),
            },
        }
    }

    fn input_count(&self, fixed: Option<usize>, edges: &[&Edge]) -> Option<usize> {
        if fixed.is_some() {
            return fixed;
        }
        if edges.is_empty() {
            return None;
        }
        let ends: Option<Vec<i64>> = edges.iter().map(|e| self.written(e).1).collect();
        // A negative end (a source slice past its source's count) sizes nothing; that
        // edge's check reports it
        ends.and_then(|e| e.into_iter().max())
            .map(|end| usize::try_from(end).unwrap_or(0))
    }

    fn check_edge(&self, edge: &Edge) -> Result<(), ConnectError> {
        if self
            .uncounted
            .contains(&(Arc::clone(&edge.source), Arc::clone(&edge.source_port)))
        {
            return Ok(());
        }
        let port_count = self
            .inputs
            .get(&(Arc::clone(&edge.target), Arc::clone(&edge.target_port)))
            .copied();
        let source_count = self.source_count(edge);
        let (start, end) = self.written(edge);
        let target = edge_label(edge, false);
        let source = edge_label(edge, true);

        let Some(source_count) = source_count else {
            return Err(count_error(
                edge,
                format!(
                    "Element count unknown: {} has no element count fixed by its config or its \
                     inputs, so the connection to {target} cannot be sized",
                    label(&edge.source, &edge.source_port)
                ),
            ));
        };
        let Some(port_count) = port_count else {
            let message = if self.is_back(edge) {
                format!(
                    "Element count unknown: {target} is fed by a back-edge from {source}, and \
                     the counts around that cycle only follow one another; give a node in the \
                     cycle a count, or the back-edge a target slice with an end"
                )
            } else {
                format!("Element count unknown: {target} cannot be sized from its connections")
            };
            return Err(count_error(edge, message));
        };

        if let Some(end) = end {
            if end > port_count as i64 {
                return Err(count_error(
                    edge,
                    format!(
                        "Count mismatch: {source} writes elements [{start}~{end}] of {}, which has {port_count}",
                        label(&edge.target, &edge.target_port)
                    ),
                )
                .with_numbers(Some(end - start as i64), Some(port_count as i64 - start as i64)));
            }
        }
        let supplied = self.supplied(edge);
        if let (Some(ts), Some(supplied)) = (edge.target_slice, supplied) {
            if let Some(ts_end) = ts.end {
                let window = ts_end as i64 - ts.start as i64;
                if supplied != window {
                    let repeat = if edge.repeat > 1 {
                        format!(" (repeated {} times)", edge.repeat)
                    } else {
                        String::new()
                    };
                    return Err(count_error(
                        edge,
                        format!(
                            "Count mismatch: {source} supplies {supplied} elements{repeat}, but {target} takes {window}"
                        ),
                    )
                    .with_numbers(Some(supplied), Some(window)));
                }
            }
        }
        if let Some(ss) = edge.source_slice {
            let s_end = ss.end.unwrap_or(source_count);
            if ss.start >= source_count || s_end > source_count {
                return Err(count_error(
                    edge,
                    format!(
                        "Slice [{}:{}] is out of range for port {}, which has {source_count} elements",
                        ss.start,
                        ss.end.map(|e| e.to_string()).unwrap_or_default(),
                        label(&edge.source, &edge.source_port)
                    ),
                ));
            }
        }
        Ok(())
    }
}

/// Whether where the edge ends in its target is known without its source's count.
fn end_without_source(edge: &Edge) -> bool {
    edge.target_slice.is_some_and(|s| s.end.is_some()) || edge.repeat_until.is_some()
}
