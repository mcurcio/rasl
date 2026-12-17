//! Building an execution plan from a rendered config. A port of Python's `rasl.config.build`.
//!
//! - the running graph's `node` lines are read by [`crate::structure`], with the node types
//!   written as graphs;
//! - they are expanded into plan nodes ([`crate::expand`]): a node of a graph type runs as its
//!   type's nodes under path ids (`left/smooth`), and each of its inputs as a graph input node;
//! - each plan node becomes a node object ([`make_node`], [`crate::node_directive`]);
//! - each `connect` line becomes edges, resolved through its block's scope against the ports
//!   the nodes declare ([`crate::connect`]). An input that no outside line fills leaves the
//!   inner lines that read it unconnected.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use rasl_graph::errors::ConnectError;
use rasl_graph::{
    Edge, ExecutionPlan, GraphBuilder, GraphError, GraphInputNode, Node, PlanView, Slice,
};

use crate::connect::{
    parse_connect_directive, resolve_connections, Assembly, ConnectionDescriptor,
};
use crate::document::{children, line_of};
use crate::error::{config_error, config_warning, ConfigError};
use crate::expand::{expand, ConnectBlock, ExpandedNode, Expansion, PlanNodeKind};
use crate::load::{is_program_code, load_document, parse_document, LoadError};
use crate::node_directive::node_settings;
use crate::structure::{parse_port_ref, read_graph_lines};
use crate::tree::{Directive, Rendered};
use crate::ConfigValue;

impl Assembly for GraphBuilder {
    fn node(&self, id: &str) -> Option<&dyn Node> {
        self.nodes().get(id)
    }

    fn connect(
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
        GraphBuilder::connect(
            self,
            source,
            source_port,
            target,
            target_port,
            source_slice,
            target_slice,
            repeat,
            repeat_until,
        )
    }
}

/// A node object and, for a node of a registered type, its type's name and settings.
pub type MadeNode = (Box<dyn Node>, Option<(String, ConfigValue)>);

/// A plan node as a new node object, never started, and its settings (`None` for a graph
/// input): the one place a plan node becomes a node object.
///
/// # Errors
/// Placed on the node's line or the setting at fault: `rasl/unknown-node`,
/// `rasl/node-syntax`, `rasl/invalid-node` or `rasl/metadata`.
pub fn make_node(node: &ExpandedNode<'_>, tree: &Rendered) -> Result<MadeNode, ConfigError> {
    if node.kind == PlanNodeKind::Input {
        return Ok((Box::new(GraphInputNode::new(&node.path_id)), None));
    }
    let settings = node_settings(
        &node.type_name,
        &node.path_id,
        node.directive,
        tree,
        &node.params,
    )?;
    let built = settings.build(tree)?;
    Ok((
        built,
        Some((settings.node_type.name.to_string(), settings.config)),
    ))
}

/// Python's `repr` of a float, for the rate message (`5.0`, `inf`, `nan`).
fn float_text(value: f64) -> String {
    if value.is_nan() {
        "nan".into()
    } else if value.is_infinite() {
        if value > 0.0 { "inf" } else { "-inf" }.into()
    } else {
        format!("{value:?}")
    }
}

/// Build an execution plan from a rendered config.
///
/// Each node's registered type and settings are recorded on the plan (for its plan checks
/// and its description). Each node type's plan warnings are logged on its nodes' lines.
///
/// # Errors
/// [`ConfigError`] if the config is invalid: its lines, a node's settings, a connection the
/// graph refuses (placed on the connect line that asks for it), or a node's rate.
pub fn build_plan(tree: &Rendered) -> Result<ExecutionPlan, ConfigError> {
    let lines = read_graph_lines(tree)?;
    let expansion = expand(&lines)?;
    let mut builder = GraphBuilder::new();
    let mut places: BTreeMap<String, Directive<'_>> = BTreeMap::new();
    let mut infos: Vec<(String, String, ConfigValue)> = Vec::new();

    // First pass: every plan node
    for planned in &expansion.nodes {
        let (node, info) = make_node(planned, tree)?;
        builder
            .add_node(node)
            .map_err(|e| config_error(&planned.place, &e.to_string(), "rasl/node-syntax", tree))?;
        places.insert(planned.path_id.clone(), planned.place);
        if let Some((type_name, config)) = info {
            infos.push((planned.path_id.clone(), type_name, config));
        }
    }

    // Second pass: each node line's connect directives become edges, now that every node
    // (and so every port) is known
    let edge_lines = connect_lines(&mut builder, &expansion, tree, false)?;
    let edges: Vec<Edge> = builder.edges().to_vec();

    let mut plan = builder.build(true).map_err(|error| match &error {
        // A type known only once every edge is: placed on the connect line that made the edge
        GraphError::Connect(connect) if connect.edge.is_some() => {
            let edge = connect.edge.as_ref().expect("checked");
            // Every edge the graph names is one the connect lines made; one that is not is
            // reported unplaced rather than on a wrong line
            let line = edges.iter().position(|e| e == edge).and_then(|index| {
                edge_lines
                    .iter()
                    .rev()
                    .find(|(first, _, _)| *first <= index)
            });
            match line {
                Some((_, line, block)) => connect_error(line, block, connect, tree),
                None => ConfigError::new(connect.message.clone(), 0, None),
            }
        }
        _ => ConfigError::new(error.to_string(), 0, None),
    })?;
    for (node_id, type_name, config) in infos {
        plan.set_node_info(&node_id, type_name, config);
    }

    // A node's rate comes from its settings: check it here, on the node's line
    for (node_id, node) in plan.nodes().iter() {
        let wiring = plan.wiring(node_id).unwrap_or_default();
        if let Some(hz) = node.pull_rate(&wiring) {
            if !hz.is_finite() || hz <= 0.0 {
                let message = format!(
                    "Node '{node_id}' declares a pull rate of {} Hz; it must be positive and finite",
                    float_text(hz)
                );
                return Err(config_error(
                    &places[&**node_id],
                    &message,
                    "rasl/rate",
                    tree,
                ));
            }
        }
    }
    set_clocks(&mut plan, &expansion, tree)?;
    log_plan_warnings(&plan, &places, tree);
    Ok(plan)
}

/// Record the expansion's show clocks on `plan`, and which node runs on which. A clock no
/// node runs on, directly or through the clocks it holds, is logged as `rasl/empty-clock`.
///
/// # Errors
/// `rasl/clock-depth` for a clock nested deeper than
/// [`rasl_signal::timewarp::MAX_DEPTH`] clocks (counting graph types' clocks), and
/// `rasl/clock-count` for more than 255 clocks in all, and `rasl/clock-input` for a live rate
/// input that names no node or no output of it.
fn set_clocks(
    plan: &mut ExecutionPlan,
    expansion: &Expansion<'_>,
    tree: &Rendered,
) -> Result<(), ConfigError> {
    use rasl_graph::{ClockId, ClockSpec};
    use rasl_signal::timewarp::MAX_DEPTH;
    const MAX_CLOCKS: usize = 255;

    let mut ids: BTreeMap<&str, (ClockId, usize)> = BTreeMap::new();
    for clock in &expansion.clocks {
        if plan.clocks.len() == MAX_CLOCKS {
            let message = format!(
                "clock {} is one too many: a config runs at most {MAX_CLOCKS} clocks",
                clock.path_id
            );
            return Err(config_error(
                &clock.place,
                &message,
                "rasl/clock-count",
                tree,
            ));
        }
        let (parent, depth) = match &clock.parent {
            None => (ClockId::ROOT, 1),
            Some(parent) => {
                let (id, depth) = ids[parent.as_str()];
                (id, depth + 1)
            }
        };
        if depth > MAX_DEPTH {
            let message = format!(
                "clock {} runs {depth} clocks deep; clocks nest at most {MAX_DEPTH} deep",
                clock.path_id
            );
            return Err(config_error(
                &clock.place,
                &message,
                "rasl/clock-depth",
                tree,
            ));
        }
        plan.clocks.push(ClockSpec {
            name: Arc::from(clock.path_id.as_str()),
            parent,
            rate: clock.rate,
        });
        let id = ClockId(u16::try_from(plan.clocks.len()).expect("at most 255 clocks"));
        ids.insert(&clock.path_id, (id, depth));
    }
    for clock in &expansion.clocks {
        let Some((node, port, line)) = &clock.input else {
            continue;
        };
        let place = if clock.place == clock.directive {
            line
        } else {
            &clock.place
        };
        let fail = |message: String| config_error(place, &message, "rasl/clock-input", tree);
        let (node_id, port) = match expansion.of_type(node) {
            Some(of_type) => {
                let target = match port {
                    Some(p) => of_type.outputs.iter().find(|(name, _)| name == p),
                    None => of_type.outputs.first(),
                };
                let Some((_, target)) = target else {
                    return Err(fail(format!(
                        "clock {}: '{node}' has no output '{}'",
                        clock.path_id,
                        port.as_deref().unwrap_or("(default)")
                    )));
                };
                (target.path_id.clone(), target.port.clone())
            }
            None if expansion.node(node).is_some() => (node.clone(), port.clone()),
            None => {
                return Err(fail(format!(
                    "clock {}: its rate input names '{node}', which is not a node",
                    clock.path_id
                )))
            }
        };
        let outputs = plan.shape(&node_id).map(|shape| &shape.outputs);
        let port = match port {
            Some(port) => outputs
                .filter(|o| o.contains(&port))
                .map(|_| port.clone())
                .ok_or_else(|| {
                    fail(format!(
                        "clock {}: '{node}' has no output '{port}'",
                        clock.path_id
                    ))
                })?,
            None => outputs
                .and_then(|o| o.get_default())
                .map(|(name, _)| name.to_string())
                .ok_or_else(|| {
                    fail(format!(
                        "clock {}: '{node}' has no default output: name one, '{node}.<port>'",
                        clock.path_id
                    ))
                })?,
        };
        plan.clock_inputs.push(rasl_graph::ClockInput {
            clock: ids[clock.path_id.as_str()].0,
            node: Arc::from(node_id.as_str()),
            port: Arc::from(port.as_str()),
        });
    }
    let mut used: BTreeSet<&str> = BTreeSet::new();
    for node in &expansion.nodes {
        let Some(clock) = &node.clock else { continue };
        plan.node_clocks
            .insert(Arc::from(node.path_id.as_str()), ids[clock.as_str()].0);
        let mut at = Some(clock.as_str());
        while let Some(name) = at {
            if !used.insert(name) {
                break;
            }
            at = expansion
                .clocks
                .iter()
                .find(|c| c.path_id == name)
                .and_then(|c| c.parent.as_deref());
        }
    }
    // A node on a clock that follows a live input runs only forward
    let live: BTreeSet<ClockId> = plan.clock_inputs.iter().map(|i| i.clock).collect();
    if !live.is_empty() {
        let forward: Vec<Arc<str>> = plan
            .node_clocks
            .iter()
            .filter(|(_, clock)| live.contains(clock))
            .map(|(node, _)| Arc::clone(node))
            .collect();
        plan.set_forward_only(forward.iter().map(|n| &**n));
    }
    for clock in &expansion.clocks {
        if !used.contains(clock.path_id.as_str()) {
            config_warning(
                &clock.place,
                &format!("clock {} holds no nodes", clock.path_id),
                "rasl/empty-clock",
                tree,
            );
        }
    }
    Ok(())
}

/// Log each node type's plan warnings on its nodes' lines, as `config.warning`.
fn log_plan_warnings(
    plan: &ExecutionPlan,
    places: &BTreeMap<String, Directive<'_>>,
    tree: &Rendered,
) {
    let mut by_type: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for id in plan.node_ids() {
        if let Some(type_name) = plan.node_type(id) {
            by_type
                .entry(type_name.to_string())
                .or_default()
                .push(id.to_string());
        }
    }
    for (type_name, ids) in by_type {
        let Some(check) = rasl_graph::get_node_type(&type_name).and_then(|t| t.plan_warnings)
        else {
            continue;
        };
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        // A warning hook must never stop a valid config from loading (as in Python)
        let warnings =
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(plan, &ids))) {
                Ok(warnings) => warnings,
                Err(_) => {
                    tracing::error!(node_type = %type_name, "plan_warnings_failed");
                    continue;
                }
            };
        for warning in warnings {
            match places
                .get(&warning.node_id)
                .filter(|_| is_program_code(&warning.code))
            {
                Some(place) => {
                    config_warning(place, &warning.message, &warning.code, tree);
                }
                None => tracing::error!(
                    node_type = %type_name,
                    warning = ?warning,
                    expected = "PlanWarning(node_id of one of its nodes, 'rasl/<name>', message)",
                    "plan_warnings_failed"
                ),
            }
        }
    }
}

/// Where each connect line's edges start in the builder's edges: (first edge index, the
/// line, its block).
pub type EdgeLines<'e, 't> = Vec<(usize, Directive<'t>, &'e ConnectBlock<'t>)>;

/// Every node line's `connect` directives of `expansion` as edges of `builder`, whose plan
/// nodes are added.
///
/// An error is placed on the connect line that asks for the connection (or, for an inner
/// node's, on its owner's node line). A line that reads an input of a node of a graph type
/// waits until the lines filling that input are in: an input nothing fills leaves its
/// readers unconnected. `skip_errors` leaves out a line that fails instead of raising, as a
/// view of a config that may not build does.
///
/// # Errors
/// A connect line that does not parse or resolve (never with `skip_errors`).
pub fn connect_lines<'e, 't>(
    builder: &mut GraphBuilder,
    expansion: &'e Expansion<'t>,
    tree: &Rendered,
    skip_errors: bool,
) -> Result<EdgeLines<'e, 't>, ConfigError> {
    let mut edge_lines: EdgeLines<'e, 't> = Vec::new();
    let inputs: Vec<&str> = expansion
        .nodes
        .iter()
        .filter(|n| n.kind == PlanNodeKind::Input)
        .map(|n| n.path_id.as_str())
        .collect();
    let mut waiting: Vec<(
        String,
        Directive<'t>,
        &'e ConnectBlock<'t>,
        ConnectionDescriptor,
    )> = Vec::new();

    let add_edges = |builder: &mut GraphBuilder,
                     edge_lines: &mut EdgeLines<'e, 't>,
                     line: Directive<'t>,
                     block: &'e ConnectBlock<'t>,
                     descriptor: &ConnectionDescriptor|
     -> Result<(), ConfigError> {
        edge_lines.push((builder.edges().len(), line, block));
        let scope = expansion.scope(&block.scope);
        match resolve_connections(builder, std::slice::from_ref(descriptor), &scope) {
            Err(e) if !skip_errors => Err(connect_error(&line, block, &e, tree)),
            _ => Ok(()),
        }
    };

    for block in &expansion.connect_blocks {
        for line in children(&block.directive, Some("connect")) {
            let descriptor = match parse_connect_directive(&line) {
                Ok(d) => d,
                Err(_) if skip_errors => continue,
                Err(e) => return Err(line_error(&line, block, &e.to_string(), tree)),
            };
            match input_source(&descriptor, block, expansion, &inputs) {
                None => add_edges(builder, &mut edge_lines, line, block, &descriptor)?,
                Some(source) => waiting.push((source, line, block, descriptor)),
            }
        }
    }
    let mut filled = true;
    while filled {
        filled = false;
        let mut index = 0;
        while index < waiting.len() {
            let source = &waiting[index].0;
            if builder.edges().iter().any(|e| &*e.target == source) {
                let (_, line, block, descriptor) = waiting.remove(index);
                add_edges(builder, &mut edge_lines, line, block, &descriptor)?;
                filled = true;
            } else {
                index += 1;
            }
        }
    }
    Ok(edge_lines)
}

/// The plan id of the input of a node of a graph type a connect line reads, or `None` when
/// it reads anything else (or its source does not resolve: adding its edges says why).
fn input_source(
    descriptor: &ConnectionDescriptor,
    block: &ConnectBlock<'_>,
    expansion: &Expansion<'_>,
    inputs: &[&str],
) -> Option<String> {
    let reference = parse_port_ref(&descriptor.source).ok()?;
    reference.node.as_ref()?;
    let source = expansion
        .scope(&block.scope)
        .source(&reference)
        .ok()?
        .node?;
    inputs.contains(&source.as_str()).then_some(source)
}

use crate::expand::ConnectScope as _;

fn line_error(
    line: &Directive<'_>,
    block: &ConnectBlock<'_>,
    message: &str,
    tree: &Rendered,
) -> ConfigError {
    let node_id = &block.node;
    let mut message = message.to_string();
    if block.place.is_some() {
        message = format!(
            "{message} (at {}:{})",
            line.origin().place.path().unwrap_or_default(),
            line_of(line)
        );
    }
    let at = block.place.unwrap_or(*line);
    config_error(
        &at,
        &format!("Node '{node_id}': {message}"),
        "rasl/connect",
        tree,
    )
}

/// A connect line's error: placed on that line, or, for an inner node's line, on its owner's
/// node line, naming the inner line's place.
fn connect_error(
    line: &Directive<'_>,
    block: &ConnectBlock<'_>,
    error: &ConnectError,
    tree: &Rendered,
) -> ConfigError {
    line_error(line, block, &error.message, tree).with_connection(error.clone())
}

/// Parse config text and build an execution plan.
///
/// # Errors
/// [`ConfigError`] if parsing fails or the config is invalid.
pub fn parse_config(text: &str) -> Result<ExecutionPlan, ConfigError> {
    build_plan(&parse_document(text)?)
}

/// Load a config file and build an execution plan.
///
/// # Errors
/// [`LoadError`] if the file does not exist, does not load, or is invalid.
pub fn load_config(path: impl AsRef<Path>) -> Result<ExecutionPlan, LoadError> {
    Ok(build_plan(&load_document(path)?)?)
}
