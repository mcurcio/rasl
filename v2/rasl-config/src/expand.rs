//! Expansion: the running graph's nodes as the plan nodes rasl runs. A port of Python's
//! `rasl.config.expand`.
//!
//! A node of a graph type runs as the nodes of its type's graph, each under the path id
//! `<node id>/<inner id>` (`left/smooth`), with the node's own settings given to the inner
//! settings its type's `param` lines name. Each of its type's `input` ports runs as one more
//! plan node, `<node id>/<input>` (a graph input node): what the outside `connect` lines fill
//! and the inner lines read. A node of a graph type inside a type's graph expands the same way,
//! one level deeper. A plain node runs as itself, under its written id.
//!
//! Every graph owns one show clock ([`ExpandedClock`]), named by its path: `""` for the show,
//! a nested graph's path id for each node of a graph type. A node runs on the clock of the
//! graph it is written in; a graph input's plan node on the outer graph's.
//!
//! Pure: it reads graph lines and never builds a node or a plan. Connections are resolved by
//! [`crate::connect`] through each node line's scope ([`ConnectScope`]).

use std::collections::{BTreeMap, BTreeSet};

use crate::error::{config_error, ConfigError};
use rasl_graph::errors::{ConnectError, ConnectProblem, ErrorClass};

use crate::connect::{end, no_end, node_end};
use crate::py::repr_list;
use crate::structure::{
    find_type, required_settings, setting_lines, ClockSettings, GraphLines, GraphType, NodeLine,
    ParamValue, PortRef, PATH_SEPARATOR,
};
use crate::tree::Directive;

/// The input port of an input's plan node: what an outside `connect` into the input fills.
pub const GRAPH_INPUT_PORT: &str = "in";

/// The plan id of the inner node `local_id` of the node `owner`: the one place path ids are made.
pub fn path_id(owner: &str, local_id: &str) -> String {
    format!("{owner}{PATH_SEPARATOR}{local_id}")
}

/// What a plan node is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanNodeKind {
    /// A node of a registered type.
    Node,
    /// An input port of a node of a graph type: the build makes a graph input node for it.
    Input,
}

/// One plan node: what the plan runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandedNode<'t> {
    /// Its plan id: the written id for a plain node, `<owner>/<local id>` for an inner one.
    pub path_id: String,
    /// A registered node type's name (never a graph type); empty for an input.
    pub type_name: String,
    /// Its own line: its `node` line, or the `input` line of an input.
    pub directive: Directive<'t>,
    /// Values that replace the line's own settings of those keys.
    pub params: Vec<ParamValue<'t>>,
    /// The running graph's node it belongs to (`path_id` for a plain node).
    pub owner: String,
    /// Where errors about this plan node go: its own line for a plain node, the running
    /// graph's node line it belongs to for an inner one.
    pub place: Directive<'t>,
    /// A node or an input.
    pub kind: PlanNodeKind,
    /// Settings fed by a `param` line though nothing gives them a value here; never missing.
    pub supplied: BTreeSet<String>,
    /// The path of its graph's clock (the [`ExpandedClock::path_id`] it runs on): `""` for
    /// the show's.
    pub clock: String,
}

/// One graph's show clock: the show's, or a nested graph's (a node of a graph type).
#[derive(Debug, Clone, PartialEq)]
pub struct ExpandedClock<'t> {
    /// Its graph's path: `""` for the show, the node's path id for a nested graph.
    pub path_id: String,
    /// The path of the outer graph's clock it runs in; `None` only for the show's (in the
    /// root clock).
    pub parent: Option<String>,
    /// Its config rate: a nested graph's node's `clock` block, else its type's body's, else
    /// 1; the show's from the running graph's `clock` block, else 1.
    pub rate: f64,
    /// Its live rate input: the plan id it names in the outer graph (a plain node or a node
    /// of a graph type), the output port as written, and the `connect` line.
    pub input: Option<(String, Option<String>, Directive<'t>)>,
    /// The `clock` block that set its rate or input; `None` when none did.
    pub directive: Option<Directive<'t>>,
    /// The running graph's node line the nested graph belongs to; `None` for the show's.
    pub place: Option<Directive<'t>>,
}

impl<'t> ExpandedClock<'t> {
    /// A graph's clock from its own `clock` block (the running graph's, or a type's body
    /// when the type is expanded on its own): at path `path_id` in the root clock.
    fn of_graph(path_id: &str, settings: Option<&ClockSettings<'t>>) -> Self {
        Self {
            path_id: path_id.to_owned(),
            parent: None,
            rate: settings.and_then(|c| c.rate).unwrap_or(1.0),
            input: None,
            directive: settings.map(|c| c.directive),
            place: None,
        }
    }
}

/// What an output port of a node of a graph type reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputTarget {
    /// The inner plan node (followed through inner nodes of graph types).
    pub path_id: String,
    /// Its output port; `None` for its default.
    pub port: Option<String>,
}

/// A node of a graph type, as expanded.
#[derive(Debug, Clone)]
pub struct NodeOfType<'t> {
    /// Its path id.
    pub id: String,
    /// Its type's name.
    pub type_name: String,
    /// Its node line.
    pub line: NodeLine<'t>,
    /// Every plan id it runs as, at every depth, in its type's reading order.
    pub inner: Vec<String>,
    /// Its output ports by name, in written order; the first is the default.
    pub outputs: Vec<(String, OutputTarget)>,
    /// Its input ports by name, each the path id of the input's plan node, in written order;
    /// the first is the default.
    pub inputs: Vec<(String, String)>,
    /// One error for each required setting of its type it neither writes nor is given.
    pub missing: Vec<ConfigError>,
}

impl NodeOfType<'_> {
    fn output(&self, port: &str) -> Option<&OutputTarget> {
        self.outputs.iter().find(|(n, _)| n == port).map(|(_, t)| t)
    }

    fn input(&self, port: &str) -> Option<&str> {
        self.inputs
            .iter()
            .find(|(n, _)| n == port)
            .map(|(_, id)| id.as_str())
    }
}

/// One graph's names as plan ids: the running graph's, or those of the type's graph of one
/// node of a graph type.
#[derive(Debug, Clone, Default)]
struct Names {
    plain: BTreeMap<String, String>,
    /// Local id to the path id of a node of a graph type (its record is in `of_type`).
    of_type: BTreeMap<String, String>,
    inputs: Vec<(String, String)>,
}

/// One node line's scope: the names of the graph it is written in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeRef {
    names: usize,
    local: String,
    node: String,
}

/// The names one node line's `connect` lines may use, as plan ids.
pub trait ConnectScope {
    /// A written source (`reference.node` set) as the plan node and port it reads; the slice
    /// is kept.
    ///
    /// # Errors
    /// `UnknownNode` (key family) when the scope has no such node, `UnknownPort` (value
    /// family) when a node of a graph type has no such output.
    fn source(&self, reference: &PortRef) -> Result<PortRef, ConnectError>;

    /// The receiving plan node and the input port `port` names (`None`: its default).
    ///
    /// # Errors
    /// `UnknownPort` when a node of a graph type has no input `port` (or no input at all).
    fn target(&self, port: Option<&str>) -> Result<(String, Option<String>), ConnectError>;
}

/// A [`ScopeRef`] read against its [`Expansion`].
#[derive(Clone, Copy)]
pub struct Scope<'e, 't> {
    expansion: &'e Expansion<'t>,
    scope: &'e ScopeRef,
}

impl ConnectScope for Scope<'_, '_> {
    fn source(&self, reference: &PortRef) -> Result<PortRef, ConnectError> {
        let node = reference.node.clone().unwrap_or_default();
        let names = &self.expansion.names[self.scope.names];
        if let Some((_, plan_id)) = names.inputs.iter().find(|(n, _)| *n == node) {
            return Ok(PortRef {
                node: Some(plan_id.clone()),
                port: reference.port.clone(),
                slice: reference.slice,
            });
        }
        if let Some(found) = names
            .of_type
            .get(&node)
            .and_then(|id| self.expansion.of_type(id))
        {
            let port = reference
                .port
                .clone()
                .or_else(|| found.outputs.first().map(|(n, _)| n.clone()));
            let output = port.as_deref().and_then(|p| found.output(p));
            return match output {
                Some(output) => Ok(PortRef {
                    node: Some(output.path_id.clone()),
                    port: output.port.clone(),
                    slice: reference.slice,
                }),
                None => {
                    let message = match &port {
                        Some(port) => format!(
                            "Node '{node}' has no output port '{port}'. Available: {}",
                            repr_list(found.outputs.iter().map(|(n, _)| n))
                        ),
                        None => format!(
                            "Node '{node}' has no output ports: {} has no 'output' line",
                            found.type_name
                        ),
                    };
                    Err(ConnectError::new(
                        ConnectProblem::UnknownPort,
                        ErrorClass::Value,
                        message,
                        end(&node, port, reference.slice),
                        node_end(&self.scope.node),
                    ))
                }
            };
        }
        if let Some(plan_id) = names.plain.get(&node) {
            return Ok(PortRef {
                node: Some(plan_id.clone()),
                port: reference.port.clone(),
                slice: reference.slice,
            });
        }
        Err(ConnectError::new(
            ConnectProblem::UnknownNode,
            ErrorClass::Key,
            format!("Unknown source node '{node}'"),
            end(&node, reference.port.clone(), reference.slice),
            node_end(&self.scope.node),
        ))
    }

    fn target(&self, port: Option<&str>) -> Result<(String, Option<String>), ConnectError> {
        let names = &self.expansion.names[self.scope.names];
        let Some(found) = names
            .of_type
            .get(&self.scope.local)
            .and_then(|id| self.expansion.of_type(id))
        else {
            return Ok((self.scope.node.clone(), port.map(String::from)));
        };
        let name = port
            .map(String::from)
            .or_else(|| found.inputs.first().map(|(n, _)| n.clone()));
        match name.as_deref().and_then(|n| found.input(n)) {
            Some(plan_id) => Ok((plan_id.to_string(), Some(GRAPH_INPUT_PORT.to_string()))),
            None => {
                let message = if found.inputs.is_empty() {
                    format!("{} has no input ports", found.type_name)
                } else {
                    format!(
                        "{} has no input port '{}'. Available: {}",
                        found.type_name,
                        name.unwrap_or_default(),
                        repr_list(found.inputs.iter().map(|(n, _)| n))
                    )
                };
                Err(ConnectError::new(
                    ConnectProblem::UnknownPort,
                    ErrorClass::Value,
                    message,
                    no_end(),
                    end(&self.scope.node, port.map(String::from), None),
                ))
            }
        }
    }
}

/// One node line's `connect` lines and the names they may use.
#[derive(Debug, Clone)]
pub struct ConnectBlock<'t> {
    /// The node line holding the `connect` lines.
    pub directive: Directive<'t>,
    /// How their names become plan ids (read with [`Expansion::scope`]).
    pub scope: ScopeRef,
    /// `None`: errors go on the `connect` line; else on this line (an inner node's lines
    /// report on the running graph's node line they belong to).
    pub place: Option<Directive<'t>>,
    /// The line's node, by plan id or path id: what error messages name.
    pub node: String,
}

/// The running graph as the plan nodes it runs, and the record of which node runs as which.
#[derive(Debug, Clone)]
pub struct Expansion<'t> {
    /// The graph lines it was made from.
    pub lines: GraphLines<'t>,
    /// Every plan node, in reading order.
    pub nodes: Vec<ExpandedNode<'t>>,
    /// The nodes of graph types at every depth, in the order they were expanded.
    pub of_type: Vec<NodeOfType<'t>>,
    /// Every node line, with the scope its `connect` lines resolve in.
    pub connect_blocks: Vec<ConnectBlock<'t>>,
    /// Every graph's clock: the show's first, then each nested graph's as it expands
    /// (pre-order, so parents before the clocks they hold).
    pub clocks: Vec<ExpandedClock<'t>>,
    names: Vec<Names>,
}

impl<'t> Expansion<'t> {
    /// The plan ids the node `node_id` (a written id, or a path id of a node of a graph
    /// type) runs as.
    pub fn plan_ids(&self, node_id: &str) -> Vec<String> {
        match self.of_type(node_id) {
            None => vec![node_id.to_string()],
            Some(found) => found.inner.clone(),
        }
    }

    /// The plan node with id `plan_id`.
    pub fn node(&self, plan_id: &str) -> Option<&ExpandedNode<'t>> {
        self.nodes.iter().find(|n| n.path_id == plan_id)
    }

    /// The node of a graph type at path id `id`.
    pub fn of_type(&self, id: &str) -> Option<&NodeOfType<'t>> {
        self.of_type.iter().find(|n| n.id == id)
    }

    /// The scope a connect block's lines resolve in.
    pub fn scope<'e>(&'e self, scope: &'e ScopeRef) -> Scope<'e, 't> {
        Scope {
            expansion: self,
            scope,
        }
    }
}

struct Expander<'l, 't> {
    lines: &'l GraphLines<'t>,
    problems: Vec<ConfigError>,
    /// Indexes into `problems` of the required settings nodes of graph types miss.
    missing: Vec<usize>,
    nodes: Vec<ExpandedNode<'t>>,
    of_type: Vec<NodeOfType<'t>>,
    blocks: Vec<ConnectBlock<'t>>,
    clocks: Vec<ExpandedClock<'t>>,
    names: Vec<Names>,
}

type Settings<'t> = BTreeMap<String, Vec<ParamValue<'t>>>;
type Supplied = BTreeMap<String, BTreeSet<String>>;

impl<'l, 't> Expander<'l, 't> {
    fn new(lines: &'l GraphLines<'t>) -> Self {
        Self {
            lines,
            problems: Vec::new(),
            missing: Vec::new(),
            nodes: Vec::new(),
            of_type: Vec::new(),
            blocks: Vec::new(),
            clocks: Vec::new(),
            names: Vec::new(),
        }
    }

    fn error(&self, at: &Directive<'t>, message: &str, code: &str) -> ConfigError {
        config_error(at, message, code, self.lines.tree)
    }

    /// A node of a graph type's settings as the values they give its inner nodes, what it
    /// passes on of `supplied`, and its errors for missing required settings.
    fn type_settings(
        &mut self,
        line: &NodeLine<'t>,
        node_id: &str,
        graph_type: &GraphType<'t>,
        given: &[ParamValue<'t>],
        supplied: &BTreeSet<String>,
    ) -> (Settings<'t>, Supplied, Vec<ConfigError>) {
        let directive = line.directive;
        if directive.values().len() > 2 {
            let error = self.error(
                &directive,
                &format!(
                    "Node '{node_id}' of type {} takes no values after its id; write its settings in its block",
                    graph_type.name
                ),
                "rasl/node-syntax",
            );
            self.problems.push(error);
        }
        let overridden: BTreeSet<&str> = given.iter().map(|v| v.key.as_str()).collect();
        let mut written: BTreeSet<String> = overridden.iter().map(|s| s.to_string()).collect();
        let mut settings: Settings<'t> = BTreeMap::new();
        for child in setting_lines(&directive) {
            let Some(param) = graph_type.params.iter().find(|p| p.name == child.name()) else {
                let names: Vec<&str> = graph_type.params.iter().map(|p| p.name.as_str()).collect();
                let names = if names.is_empty() {
                    "none".to_string()
                } else {
                    names.join(", ")
                };
                let error = self.error(
                    &child,
                    &format!(
                        "Invalid config for node '{node_id}': {} has no setting '{}' (its settings: {names})",
                        graph_type.name,
                        child.name()
                    ),
                    "rasl/invalid-node",
                );
                self.problems.push(error);
                continue;
            };
            written.insert(child.name().to_string());
            if !overridden.contains(child.name()) {
                for target in &param.targets {
                    settings
                        .entry(target.node.clone())
                        .or_default()
                        .push(ParamValue {
                            key: target.key.clone(),
                            directive: child,
                        });
                }
            }
        }
        for value in given {
            if let Some(param) = graph_type.params.iter().find(|p| p.name == value.key) {
                for target in &param.targets {
                    settings
                        .entry(target.node.clone())
                        .or_default()
                        .push(ParamValue {
                            key: target.key.clone(),
                            directive: value.directive,
                        });
                }
            }
        }
        let missing: BTreeSet<String> = required_settings(&graph_type.name, &self.lines.types)
            .into_iter()
            .filter(|name| !written.contains(name) && !supplied.contains(name))
            .collect();
        let errors: Vec<ConfigError> = missing
            .iter()
            .map(|name| {
                self.error(
                    &directive,
                    &format!(
                        "Node '{node_id}' of type {} is missing required setting '{name}'",
                        graph_type.name
                    ),
                    "rasl/invalid-node",
                )
            })
            .collect();
        for error in &errors {
            self.missing.push(self.problems.len());
            self.problems.push(error.clone());
        }
        let mut passed: Supplied = BTreeMap::new();
        for param in &graph_type.params {
            let fed = supplied.contains(&param.name) || missing.contains(&param.name);
            if fed && !written.contains(&param.name) {
                for target in &param.targets {
                    passed
                        .entry(target.node.clone())
                        .or_default()
                        .insert(target.key.clone());
                }
            }
        }
        (settings, passed, errors)
    }

    /// The clock of the nested graph `line` (a node of `graph_type` at path `node_id`,
    /// written in the graph whose names are under `prefix`), inside the clock `outer`.
    fn nested_clock(
        &mut self,
        line: &NodeLine<'t>,
        node_id: &str,
        graph_type: &GraphType<'t>,
        prefix: Option<&str>,
        outer: &str,
        owner: &NodeLine<'t>,
    ) {
        let own = line.clock.as_ref();
        let default = graph_type.clock.as_ref();
        let rate = own
            .and_then(|c| c.rate)
            .or_else(|| default.and_then(|c| c.rate))
            .unwrap_or(1.0);
        let input = own.and_then(|c| c.input.as_ref()).map(|source| {
            let node = match prefix {
                None => source.node.clone(),
                Some(prefix) => path_id(prefix, &source.node),
            };
            (node, source.port.clone(), source.directive)
        });
        let set = |c: &&ClockSettings<'t>| c.rate.is_some() || c.input.is_some();
        self.clocks.push(ExpandedClock {
            path_id: node_id.to_owned(),
            parent: Some(outer.to_owned()),
            rate,
            input,
            directive: own.filter(set).or(default.filter(set)).map(|c| c.directive),
            place: Some(owner.directive),
        });
    }

    /// One graph's node lines as plan nodes, on its clock `clock` (its path); returns the
    /// index of its names.
    #[allow(clippy::too_many_arguments)]
    fn graph(
        &mut self,
        node_lines: &[NodeLine<'t>],
        clock: &str,
        prefix: Option<&str>,
        inputs: Vec<(String, String)>,
        top: Option<&NodeLine<'t>>,
        given: &Settings<'t>,
        supplied: &Supplied,
    ) -> usize {
        let names_index = self.names.len();
        self.names.push(Names {
            inputs,
            ..Names::default()
        });
        for line in node_lines {
            let node_id = match prefix {
                None => line.id.clone(),
                Some(prefix) => path_id(prefix, &line.id),
            };
            let owner = top.unwrap_or(line);
            let none = BTreeSet::new();
            let line_supplied = supplied.get(&line.id).unwrap_or(&none);
            let line_given: &[ParamValue<'t>] =
                given.get(&line.id).map(Vec::as_slice).unwrap_or(&[]);
            match find_type(&self.lines.types, &line.type_name) {
                None => {
                    self.names[names_index]
                        .plain
                        .insert(line.id.clone(), node_id.clone());
                    self.nodes.push(ExpandedNode {
                        path_id: node_id.clone(),
                        type_name: line.type_name.clone(),
                        directive: line.directive,
                        params: line_given.to_vec(),
                        owner: owner.id.clone(),
                        place: owner.directive,
                        kind: PlanNodeKind::Node,
                        supplied: line_supplied.clone(),
                        clock: clock.to_owned(),
                    });
                }
                Some(graph_type) => {
                    let (settings, passed, missing) =
                        self.type_settings(line, &node_id, graph_type, line_given, line_supplied);
                    self.nested_clock(line, &node_id, graph_type, prefix, clock, owner);
                    self.node_of_type(
                        line, &node_id, graph_type, owner, &settings, &passed, missing, clock,
                    );
                    self.names[names_index]
                        .of_type
                        .insert(line.id.clone(), node_id.clone());
                }
            }
            self.blocks.push(ConnectBlock {
                directive: line.directive,
                scope: ScopeRef {
                    names: names_index,
                    local: line.id.clone(),
                    node: node_id.clone(),
                },
                place: top.map(|t| t.directive),
                node: node_id,
            });
        }
        names_index
    }

    /// A plan node for each input port of `graph_type`, under `prefix` (`None`: at the
    /// port's name), on the outer graph's clock `clock`; the plan ids by port name.
    fn inputs(
        &mut self,
        graph_type: &GraphType<'t>,
        prefix: Option<&str>,
        owner: Option<&NodeLine<'t>>,
        clock: &str,
    ) -> Vec<(String, String)> {
        let mut own = Vec::new();
        for port in &graph_type.inputs {
            let plan_id = match prefix {
                None => port.name.clone(),
                Some(prefix) => path_id(prefix, &port.name),
            };
            own.push((port.name.clone(), plan_id.clone()));
            self.nodes.push(ExpandedNode {
                path_id: plan_id.clone(),
                type_name: String::new(),
                directive: port.directive,
                params: Vec::new(),
                owner: owner.map_or(plan_id, |o| o.id.clone()),
                place: owner.map_or(port.directive, |o| o.directive),
                kind: PlanNodeKind::Input,
                supplied: BTreeSet::new(),
                clock: clock.to_owned(),
            });
        }
        own
    }

    /// A node of a graph type as its inner plan nodes, on its own graph's clock (`node_id`);
    /// its inputs' plan nodes on the outer graph's clock `outer`.
    #[allow(clippy::too_many_arguments)]
    fn node_of_type(
        &mut self,
        line: &NodeLine<'t>,
        node_id: &str,
        graph_type: &GraphType<'t>,
        owner: &NodeLine<'t>,
        settings: &Settings<'t>,
        supplied: &Supplied,
        missing: Vec<ConfigError>,
        outer: &str,
    ) {
        let start = self.nodes.len();
        let own_inputs = self.inputs(graph_type, Some(node_id), Some(owner), outer);
        let inner = self.graph(
            &graph_type.nodes,
            node_id,
            Some(node_id),
            own_inputs.clone(),
            Some(owner),
            settings,
            supplied,
        );
        let outputs = self.outputs(graph_type, inner);
        self.of_type.push(NodeOfType {
            id: node_id.to_string(),
            type_name: graph_type.name.clone(),
            line: line.clone(),
            inner: self.nodes[start..]
                .iter()
                .map(|n| n.path_id.clone())
                .collect(),
            outputs,
            inputs: own_inputs,
            missing,
        });
    }

    /// What each output port of a node of `graph_type` reads, from the plan ids its type's
    /// graph was given (`names`).
    fn outputs(&self, graph_type: &GraphType<'t>, names: usize) -> Vec<(String, OutputTarget)> {
        let inner = &self.names[names];
        let mut outputs = Vec::new();
        for output in &graph_type.outputs {
            let nested = inner
                .of_type
                .get(&output.node)
                .and_then(|id| self.of_type.iter().find(|n| &n.id == id));
            match nested {
                None => {
                    if let Some(plan_id) = inner.plain.get(&output.node) {
                        outputs.push((
                            output.name.clone(),
                            OutputTarget {
                                path_id: plan_id.clone(),
                                port: output.port.clone(),
                            },
                        ));
                    }
                }
                Some(nested) => {
                    let port = output
                        .port
                        .clone()
                        .or_else(|| nested.outputs.first().map(|(n, _)| n.clone()));
                    if let Some(target) = port.as_deref().and_then(|p| nested.output(p)) {
                        outputs.push((output.name.clone(), target.clone()));
                    }
                }
            }
        }
        outputs
    }

    fn expansion(self) -> Expansion<'t> {
        Expansion {
            lines: self.lines.clone(),
            nodes: self.nodes,
            of_type: self.of_type,
            connect_blocks: self.blocks,
            clocks: self.clocks,
            names: self.names,
        }
    }

    fn raise_problems(&self, missing: bool) -> Result<(), ConfigError> {
        let problems: Vec<ConfigError> = self
            .problems
            .iter()
            .enumerate()
            .filter(|(i, _)| missing || !self.missing.contains(i))
            .map(|(_, e)| e.clone())
            .collect();
        if problems.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::merged(problems, self.lines.tree))
        }
    }
}

/// The plan nodes the running graph runs, and the record of nodes of graph types.
///
/// # Errors
/// Every problem with a node of a graph type, each on its line: `rasl/node-syntax` (values
/// after its id), `rasl/invalid-node` (a setting its type has no `param` line for, or a
/// required setting it does not write).
pub fn expand<'t>(lines: &GraphLines<'t>) -> Result<Expansion<'t>, ConfigError> {
    let mut expander = Expander::new(lines);
    expander
        .clocks
        .push(ExpandedClock::of_graph("", lines.clock.as_ref()));
    expander.graph(
        &lines.nodes,
        "",
        None,
        Vec::new(),
        None,
        &BTreeMap::new(),
        &BTreeMap::new(),
    );
    expander.raise_problems(true)?;
    Ok(expander.expansion())
}

/// [`expand`], for a view of a config that may not build: a required setting a node of a
/// graph type misses is kept on its record ([`NodeOfType::missing`]), not raised.
///
/// # Errors
/// Every other problem [`expand`] raises.
pub fn expand_as_written<'t>(lines: &GraphLines<'t>) -> Result<Expansion<'t>, ConfigError> {
    let mut expander = Expander::new(lines);
    expander
        .clocks
        .push(ExpandedClock::of_graph("", lines.clock.as_ref()));
    expander.graph(
        &lines.nodes,
        "",
        None,
        Vec::new(),
        None,
        &BTreeMap::new(),
        &BTreeMap::new(),
    );
    expander.raise_problems(false)?;
    Ok(expander.expansion())
}

/// A graph type's graph expanded on its own, as an editor describes the type.
#[derive(Debug, Clone)]
pub struct TypeExpansion<'t> {
    /// Its plan nodes and records.
    pub expansion: Expansion<'t>,
    /// Its input ports by name, each the plan id of the input's plan node.
    pub inputs: Vec<(String, String)>,
    /// What its output ports read, by name, in written order.
    pub outputs: Vec<(String, OutputTarget)>,
    /// What expanding it found, each on its line.
    pub problems: Vec<ConfigError>,
}

/// `graph_type`'s graph on its own, by the same rules a node of the type runs by; the inner
/// settings its `param` lines feed are supplied, never missing. Its own clock is `""`, at its
/// body's default rate.
pub fn expand_type<'t>(lines: &GraphLines<'t>, graph_type: &GraphType<'t>) -> TypeExpansion<'t> {
    let mut expander = Expander::new(lines);
    expander
        .clocks
        .push(ExpandedClock::of_graph("", graph_type.clock.as_ref()));
    let inputs = expander.inputs(graph_type, None, None, "");
    let mut supplied: Supplied = BTreeMap::new();
    for param in &graph_type.params {
        for target in &param.targets {
            supplied
                .entry(target.node.clone())
                .or_default()
                .insert(target.key.clone());
        }
    }
    let inner = expander.graph(
        &graph_type.nodes,
        "",
        None,
        inputs.clone(),
        None,
        &BTreeMap::new(),
        &supplied,
    );
    let outputs = expander.outputs(graph_type, inner);
    let problems = expander.problems.clone();
    TypeExpansion {
        expansion: expander.expansion(),
        inputs,
        outputs,
        problems,
    }
}
