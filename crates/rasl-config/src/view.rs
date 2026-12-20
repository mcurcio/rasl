//! The graph as the config files write it, for the graph editor. A port of Python's
//! `rasl.config.view`.
//!
//! [`describe_config`] reads the files (not the running graph) and lists each node and each
//! `connect` line with where it is written, whether the editor may change it, and the node's
//! ports. Ports exist only on a built node (some depend on its settings: an sACN source's
//! universes, a Compose node's ports), so each node is built on its own (never started); a
//! node that does not build is listed with its error and no ports, and the rest still are.
//!
//! It also lists each node type written as a graph ([`GraphTypeView`]): its settings, ports,
//! the nodes and `connect` lines of its graph by local id, and the running graph's nodes of
//! that type: what an edit batch sent with the type's name edits.
//!
//! Each node names its frame, the included file it is read in, and `frames` lists them
//! ([`crate::frames`]). Each node of a graph type in the running graph carries its own inner
//! graph ([`InnerView`]): what the editor shows when it expands that one node in place.
//!
//! Each graph's clock says where its rate is written ([`clock_sources`]): the running
//! graph's own `clock` block, a nested graph's node line, its type's body, or nowhere (rate
//! 1). That is what the files say, apart from what runs: after a failed reload the two differ.
//!
//! The view is what [`crate::edit`] edits: its `version` is the one an edit batch is made
//! against.

use std::collections::BTreeMap;
use std::path::Path;

use rasl_graph::{GraphBuilder, InputPortSpec, Node, OutputPortSpec, OutputShape, PortSpecs};
use rasl_signal::{payload_registry, PayloadType};

use crate::build::{connect_lines, make_node};
use crate::connect::parse_connect_directive;
use crate::document::{children, include_chain, line_of, use_origin};
use crate::error::ConfigError;
pub use crate::expand::RateHome;
use crate::expand::{
    expand, expand_as_written, expand_type, path_id, ExpandedNode, Expansion, NodeOfType,
    OutputTarget, PlanNodeKind, GRAPH_INPUT_PORT,
};
use crate::frames::{frame_id, frames_of, Frame};
use crate::load::parse_document;
use crate::node_directive::node_settings;
use crate::structure::{
    parse_port_ref, read_graph_lines, required_settings, GraphLines, GraphType, NodeLine,
    ParamTarget, ROUTING_KEYWORDS,
};
use crate::tree::{Directive, Rendered};
use crate::written::{Snapshot, WrittenConfig};
use crate::{FilesVersion, ReadError};

pub use crate::written::Definition;

/// One port of a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortView {
    /// The port's name.
    pub name: String,
    /// The payload type names it takes (an input) or emits (an output).
    pub types: Vec<String>,
    /// Fewest elements.
    pub min_count: usize,
    /// Most elements; `None` when unbounded.
    pub max_count: Option<usize>,
    /// Columns per element when known before the graph runs; else `None`.
    pub components: Option<usize>,
    /// The node's default port in its group (what a connect line that names no port uses).
    pub default: bool,
    /// An input's: the names of the types it refuses although `types` take them, each
    /// refused type's registered descendants included; empty for an output.
    pub refuses: Vec<String>,
    /// An input's own width, which every source of a known width must match; `None` for an
    /// output or a port of any width.
    pub required_components: Option<usize>,
}

/// Where a line is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// The file's resolved path.
    pub path: String,
    /// The line (1-indexed).
    pub line: usize,
}

/// One line of a node's block other than `connect`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingView {
    /// The line's name.
    pub key: String,
    /// Its position among the node's lines of that key (0 for the first).
    pub index: usize,
    /// Its values after variables are filled in, in canonical config text.
    pub values: String,
    /// Its values as the line writes them (`$rate`).
    pub written: String,
    /// Why the editor may not change the line itself, or `None` when it may.
    pub locked: Option<String>,
    /// Where its value comes from when it reads one `$variable`; else `None`.
    pub definition: Option<Definition>,
    /// The line has a block of its own (`ports { ... }`), which the editor shows but does
    /// not edit.
    pub has_block: bool,
}

/// One node as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeView {
    /// The node's id.
    pub id: String,
    /// Its type name as written.
    pub type_name: String,
    /// Where its `node` line is.
    pub place: Place,
    /// Why the editor may not change its line, or `None` when it may.
    pub locked: Option<String>,
    /// The values written after its id (`srgb` in `node Color c srgb`).
    pub values: String,
    /// The `@snippet` whose `@use` made it, or `None`.
    pub uses: Option<String>,
    /// Its block's lines other than `connect`.
    pub settings: Vec<SettingView>,
    /// Its input ports; empty when it does not build.
    pub inputs: Vec<PortView>,
    /// Its output ports; empty when it does not build.
    pub outputs: Vec<PortView>,
    /// Why it does not build on its own, or `None`.
    pub error: Option<String>,
    /// The plan ids it runs as.
    pub plan_nodes: Vec<String>,
    /// The id of the frame its line is read in, or `None`.
    pub frame: Option<String>,
    /// For an inner node, the path id of the node of a graph type it sits in directly.
    pub within: Option<String>,
    /// For a node of a graph type in the running graph, its inner graph.
    pub inner: Option<Box<InnerView>>,
}

/// One `connect` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeView {
    /// The id of the node whose block holds the line (the receiver).
    pub target: String,
    /// The line's source, in config notation (`hue.out[0~3]`).
    pub source: String,
    /// The line's target port, in config notation, or `None` for the default.
    pub port: Option<String>,
    /// The node the source names; `None` when the text does not parse.
    pub source_node: Option<String>,
    /// The output port read: as written, else the source node's default.
    pub source_port: Option<String>,
    /// The input port written: as written, else the target's default.
    pub target_port: Option<String>,
    /// The line's `repeat`, or `None`.
    pub repeat: Option<usize>,
    /// The line's `repeat_until`, or `None`.
    pub repeat_until: Option<usize>,
    /// Where the line is.
    pub place: Place,
    /// Why the editor may not change the line, or `None` when it may.
    pub locked: Option<String>,
}

/// Which side of a node of a graph type a port is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortKind {
    /// An `input` line.
    Input,
    /// An `output` line.
    Output,
}

/// A port of a node of a graph type, and the inner node it goes through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InnerPortView {
    /// The path id of the node of a graph type the port belongs to.
    pub within: String,
    /// Input or output.
    pub kind: PortKind,
    /// The port's name.
    pub name: String,
    /// The inner path id it goes through.
    pub node: String,
    /// That inner node's port; `None` when unknown.
    pub port: Option<String>,
}

/// The inner graph of one node of a graph type, as that node runs it; flat lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InnerView {
    /// Every inner node at every depth, by path id.
    pub nodes: Vec<NodeView>,
    /// The inner `connect` lines, their ends by path id.
    pub edges: Vec<EdgeView>,
    /// The ports of this node and of each inner node of a graph type.
    pub ports: Vec<InnerPortView>,
}

/// One setting of a graph type: its `param` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamView {
    /// The setting's name.
    pub name: String,
    /// The inner settings it gives its value to, in written order.
    pub targets: Vec<ParamTarget>,
    /// Where the line is.
    pub place: Place,
    /// Why the editor may not change the line, or `None`.
    pub locked: Option<String>,
    /// A node of the type must write it.
    pub required: bool,
}

/// A node type written as a graph, as the editor edits it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphTypeView {
    /// The type's name.
    pub name: String,
    /// Where its `graph` line is.
    pub place: Place,
    /// Why the editor may not change its `graph` line, or `None`.
    pub locked: Option<String>,
    /// Its settings, in written order.
    pub params: Vec<ParamView>,
    /// Its input ports, in written order.
    pub inputs: Vec<PortView>,
    /// Its output ports, in written order.
    pub outputs: Vec<PortView>,
    /// Its graph's nodes by local id.
    pub nodes: Vec<NodeView>,
    /// Its graph's `connect` lines.
    pub edges: Vec<EdgeView>,
    /// The running graph's ids of the nodes of this type (and of types whose graph holds one).
    pub used_by: Vec<String>,
    /// The first problem expanding its graph, else the first inner node's error.
    pub error: Option<String>,
}

/// The graph as the files write it.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigView {
    /// The root config file.
    pub path: String,
    /// The files' version.
    pub version: FilesVersion,
    /// Every node, in the order the graph lists them.
    pub nodes: Vec<NodeView>,
    /// Every `connect` line, by node, then line.
    pub edges: Vec<EdgeView>,
    /// Why the whole config does not build, or `None` when it does.
    pub error: Option<ConfigError>,
    /// Every node type written as a graph, in reading order.
    pub graph_types: Vec<GraphTypeView>,
    /// The included files that hold the running graph's nodes.
    pub frames: Vec<Frame>,
    /// Where each graph's clock rate is written ([`clock_sources`]); empty when the graph
    /// lines do not read.
    pub clocks: Vec<ClockSource>,
}

/// Where one graph's clock rate is written in the files: what an edit of that rate
/// ([`crate::edit::Edit::SetClockRate`]) names. Apart from the running show: after a failed
/// reload the two differ.
#[derive(Debug, Clone, PartialEq)]
pub struct ClockSource {
    /// The graph's path: `""` for the show's, a nested graph's path id (`left/inner`).
    pub graph: String,
    /// The rate the files give it, against its outer graph's clock (1 when written nowhere).
    pub rate: f64,
    /// Where that rate is written.
    pub written_at: RateHome,
    /// The graph type whose body holds it: the type's own `clock` block for
    /// [`RateHome::Type`]; the body the nested graph's node line is written in for
    /// [`RateHome::Node`] and [`RateHome::Nowhere`]; `None` in the running graph. An edit
    /// of the rate is sent with this type as its graph.
    pub type_name: Option<String>,
    /// The nested graph's node line, by its id where it is written, for [`RateHome::Node`]
    /// and [`RateHome::Nowhere`]; `None` for the show's clock and a type's default.
    pub node: Option<String>,
}

/// Where each graph's clock rate is written, the show's first, then each nested graph's,
/// parents first (the order the built plan declares its clocks in).
pub fn clock_sources(view: &ConfigView) -> Vec<ClockSource> {
    view.clocks.clone()
}

/// Every graph's [`ClockSource`] in `expansion`.
fn clock_sources_of(expansion: &Expansion<'_>) -> Vec<ClockSource> {
    expansion
        .clocks
        .iter()
        .map(|clock| ClockSource {
            graph: clock.path_id.clone(),
            rate: clock.rate,
            written_at: clock.rate_home,
            type_name: clock.written_in.clone(),
            node: match clock.rate_home {
                RateHome::Node | RateHome::Nowhere => clock.node.clone(),
                RateHome::Graph | RateHome::Type => None,
            },
        })
        .collect()
}

/// Why there is no view.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ViewError {
    /// The root file cannot be read.
    #[error(transparent)]
    Read(#[from] ReadError),
    /// The files do not render (a syntax error): there is no graph to show.
    #[error(transparent)]
    Config(#[from] ConfigError),
}

fn place(directive: &Directive<'_>) -> Place {
    Place {
        path: directive
            .origin()
            .place
            .path()
            .unwrap_or_default()
            .to_string(),
        line: line_of(directive),
    }
}

/// The name a payload type is listed by: its domain when that is registered for it, else
/// its model's name (`color:srgb`) when that is, else its first registered name in
/// alphabetical order, else its domain.
///
/// Python lists the name registered first; Rust's registrations have no order, and the one
/// type registered under two names past its domain (`color:srgb`, `color:rgb`) is
/// registered first by its model's name.
pub fn type_name(ty: &'static PayloadType) -> String {
    let registry = payload_registry();
    let registered = |name: &str| registry.get(name).is_some_and(|t| std::ptr::eq(*t, ty));
    if registered(ty.domain) {
        return ty.domain.to_string();
    }
    if let Some(model) = ty.model {
        let name = format!("{}:{model}", ty.domain);
        if registered(&name) {
            return name;
        }
    }
    registry
        .iter()
        .find(|(_, t)| std::ptr::eq(**t, ty))
        .map_or_else(|| ty.domain.to_string(), |(name, _)| (*name).to_string())
}

fn refused_names(refused: &[&'static PayloadType]) -> Vec<String> {
    if refused.is_empty() {
        return Vec::new();
    }
    payload_registry()
        .iter()
        .filter(|(_, ty)| refused.iter().any(|r| ty.is_a(r)))
        .map(|(name, _)| (*name).to_string())
        .collect()
}

fn input_ports(group: &PortSpecs<InputPortSpec>) -> Vec<PortView> {
    let default = group.get_default().map(|(name, _)| name.to_string());
    group
        .iter()
        .map(|(name, spec)| PortView {
            name: name.to_string(),
            types: spec
                .resolve_payload_types()
                .into_iter()
                .map(type_name)
                .collect(),
            min_count: spec.count.min_count(),
            max_count: spec.count.max_count(),
            components: spec.known_components(),
            default: default.as_deref() == Some(name),
            refuses: refused_names(&spec.refuses),
            required_components: spec.components,
        })
        .collect()
}

/// Each output port's type and width as the graph's connections resolve them, by port.
type Shapes = BTreeMap<String, BTreeMap<String, OutputShape>>;

fn output_ports(
    group: &PortSpecs<OutputPortSpec>,
    shapes: Option<&BTreeMap<String, OutputShape>>,
) -> Vec<PortView> {
    let default = group.get_default().map(|(name, _)| name.to_string());
    group
        .iter()
        .map(|(name, spec)| {
            let mut types = vec![spec
                .primary_type()
                .map_or_else(|| spec.produces.domain_name().to_string(), type_name)];
            let mut components = spec.known_components();
            if let Some((carried, width)) = shapes.and_then(|s| s.get(name)) {
                if let Some(carried) = carried {
                    types = vec![type_name(carried)];
                }
                if width.is_some() {
                    components = *width;
                }
            }
            PortView {
                name: name.to_string(),
                types,
                min_count: spec.count.min_count(),
                max_count: spec.count.max_count(),
                components,
                default: default.as_deref() == Some(name),
                refuses: Vec::new(),
                required_components: None,
            }
        })
        .collect()
}

fn default_port(ports: &[PortView]) -> Option<String> {
    ports.iter().find(|p| p.default).map(|p| p.name.clone())
}

fn unknown_port(name: &str) -> PortView {
    PortView {
        name: name.to_string(),
        types: Vec::new(),
        min_count: 0,
        max_count: None,
        components: None,
        default: false,
        refuses: Vec::new(),
        required_components: None,
    }
}

/// The plan nodes of one expansion built on their own (never started), in one builder
/// with every `connect` line that resolves, for their ports and the shapes their outputs
/// carry; and why each that does not build does not.
struct Builds {
    builder: GraphBuilder,
    errors: BTreeMap<String, String>,
    shapes: Shapes,
}

impl Builds {
    fn of(expansion: &Expansion<'_>, tree: &Rendered) -> Self {
        let mut builder = GraphBuilder::new();
        let mut errors = BTreeMap::new();
        for node in &expansion.nodes {
            match built(node, tree) {
                Ok(Some(made)) => {
                    // A plan id is unique in an expansion
                    let _ = builder.add_node(made);
                }
                Ok(None) => {}
                Err(error) => {
                    errors.insert(node.path_id.clone(), error);
                }
            }
        }
        let mut shapes: Shapes = BTreeMap::new();
        if connect_lines(&mut builder, expansion, tree, true).is_ok() {
            for ((node, port), shape) in builder.output_shapes() {
                shapes
                    .entry(node.to_string())
                    .or_default()
                    .insert(port.to_string(), shape);
            }
        }
        Self {
            builder,
            errors,
            shapes,
        }
    }

    fn node(&self, plan_id: &str) -> Option<&dyn Node> {
        self.builder.nodes().get(plan_id)
    }

    /// The plan node's inputs, outputs (as connected) and error.
    fn ports(&self, plan_id: &str) -> (Vec<PortView>, Vec<PortView>, Option<String>) {
        match self.node(plan_id) {
            Some(node) => (
                input_ports(node.inputs()),
                output_ports(node.outputs(), self.shapes.get(plan_id)),
                None,
            ),
            None => (Vec::new(), Vec::new(), self.errors.get(plan_id).cloned()),
        }
    }

    fn outputs_of(&self, plan_id: &str) -> Option<Vec<PortView>> {
        self.node(plan_id)
            .map(|node| output_ports(node.outputs(), self.shapes.get(plan_id)))
    }
}

/// A plan node built on its own (never started), or why it does not build; neither for one
/// of a type's graph that lacks only settings a `param` line feeds (Python's
/// `SuppliedSettingsMissing`).
fn built(node: &ExpandedNode<'_>, tree: &Rendered) -> Result<Option<Box<dyn Node>>, String> {
    if node.kind == PlanNodeKind::Input {
        return make_node(node, tree)
            .map(|(made, _)| Some(made))
            .map_err(|e| e.message.clone());
    }
    let settings = node_settings(
        &node.type_name,
        &node.path_id,
        node.directive,
        tree,
        &node.params,
    )
    .map_err(|e| e.message.clone())?;
    match (settings.node_type.build)(&settings.config) {
        Ok(made) => Ok(Some(made)),
        Err(error) => {
            let unset = |field: &str| match &settings.config {
                rasl_graph::ConfigValue::Object(map) => !map.contains_key(field),
                _ => true,
            };
            // serde names a missing setting only in its message, as rasl-graph's
            // `parse_node_config` finds an unknown one
            let field = error.field.as_deref().or_else(|| {
                error
                    .message
                    .strip_prefix("missing field `")
                    .and_then(|m| m.split('`').next())
            });
            match field {
                Some(field) if node.supplied.contains(field) && unset(field) => Ok(None),
                _ => Err(settings.refused(&error, tree).message.clone()),
            }
        }
    }
}

fn setting_views(snapshot: &Snapshot, directive: &Directive<'_>) -> Vec<SettingView> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut views = Vec::new();
    for child in children(directive, None) {
        if ROUTING_KEYWORDS.contains(&child.name()) {
            continue;
        }
        let index = seen.entry(child.name().to_string()).or_insert(0);
        views.push(SettingView {
            key: child.name().to_string(),
            index: *index,
            values: values_text(&child, 0),
            written: snapshot.written_text(&child),
            locked: snapshot.lock_reason(&child),
            definition: snapshot.definition(&child),
            has_block: child.block().is_some(),
        });
        *index += 1;
    }
    views
}

fn values_text(directive: &Directive<'_>, skip: usize) -> String {
    directive
        .values()
        .iter()
        .skip(skip)
        .map(|v| v.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// One node line as the editor shows it, with its ports and error.
fn node_view(
    snapshot: &Snapshot,
    line: &NodeLine<'_>,
    inputs: Vec<PortView>,
    outputs: Vec<PortView>,
    error: Option<String>,
    plan_nodes: Vec<String>,
) -> NodeView {
    let directive = &line.directive;
    NodeView {
        id: line.id.clone(),
        type_name: line.type_name.clone(),
        place: place(directive),
        locked: snapshot.lock_reason(directive),
        values: values_text(directive, 2),
        uses: use_origin(&directive.origin().via).map(|o| o.snippet),
        settings: setting_views(snapshot, directive),
        inputs,
        outputs,
        error,
        plan_nodes,
        frame: None,
        within: None,
        inner: None,
    }
}

fn plain_view(
    snapshot: &Snapshot,
    line: &NodeLine<'_>,
    builds: &Builds,
    plan_nodes: Vec<String>,
) -> NodeView {
    let (inputs, outputs, error) = builds.ports(&line.id);
    node_view(snapshot, line, inputs, outputs, error, plan_nodes)
}

/// The output ports of a node of a graph type, or of the type itself, by name in written
/// order (the first is the default), each with the types and counts of the plan node's port
/// it reads. One whose plan node does not build is kept with no types when `keep_unknown`.
fn type_output_ports(
    outputs: &[(String, OutputTarget)],
    builds: &Builds,
    keep_unknown: bool,
) -> Vec<PortView> {
    let mut ports = Vec::new();
    for (index, (name, target)) in outputs.iter().enumerate() {
        let found = builds.outputs_of(&target.path_id).and_then(|read| {
            let port = target.port.clone().or_else(|| default_port(&read));
            read.into_iter().find(|p| Some(&p.name) == port.as_ref())
        });
        if found.is_none() && !keep_unknown {
            continue;
        }
        let mut port = found.unwrap_or_else(|| unknown_port(name));
        port.name.clone_from(name);
        port.default = index == 0;
        ports.push(port);
    }
    ports
}

/// A node of a graph type: an ordinary node with its type's inputs and outputs, from the
/// plan nodes under it. Its error is the first required setting it misses, else the first
/// of the plan nodes under it.
fn type_view(
    snapshot: &Snapshot,
    expansion: &Expansion<'_>,
    found: &NodeOfType<'_>,
    builds: &Builds,
) -> NodeView {
    let inner: Vec<&ExpandedNode<'_>> = expansion.nodes[found.inner.clone()].iter().collect();
    let mut error = found.missing.first().map(|e| e.message.clone());
    if error.is_none() {
        error = inner.iter().find_map(|node| {
            builds
                .errors
                .get(&node.path_id)
                .map(|e| format!("{}: {e}", node.path_id))
        });
    }
    let mut inputs = Vec::new();
    for (index, (name, input_id)) in found.inputs.iter().enumerate() {
        if let Some(node) = builds.node(input_id) {
            if let Some(mut port) = input_ports(node.inputs()).into_iter().next() {
                port.name.clone_from(name);
                port.default = index == 0;
                inputs.push(port);
            }
        }
    }
    let outputs = type_output_ports(&found.outputs, builds, false);
    let plan_nodes = inner.iter().map(|n| n.path_id.clone()).collect();
    node_view(snapshot, &found.line, inputs, outputs, error, plan_nodes)
}

fn inner_lock(within: &str, type_name: &str) -> String {
    format!("is inside {within} (graph type {type_name}): edit the type's graph")
}

/// An inner node's settings as it runs: its lines in the type's graph, with the values the
/// node of a graph type gives (its `param` settings) in place of those keys.
fn applied_settings(
    snapshot: &Snapshot,
    node: &ExpandedNode<'_>,
    locked: &str,
) -> Vec<SettingView> {
    let given: Vec<&str> = node.params.iter().map(|p| p.key.as_str()).collect();
    let mut views: Vec<SettingView> = setting_views(snapshot, &node.directive)
        .into_iter()
        .filter(|view| !given.contains(&view.key.as_str()))
        .map(|mut view| {
            view.locked = Some(locked.to_string());
            view
        })
        .collect();
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    for value in &node.params {
        let index = seen.entry(value.key.as_str()).or_insert(0);
        views.push(SettingView {
            key: value.key.clone(),
            index: *index,
            values: values_text(&value.directive, 0),
            written: snapshot.written_text(&value.directive),
            locked: Some(locked.to_string()),
            definition: None,
            has_block: false,
        });
        *index += 1;
    }
    views
}

/// The inner graph of the running graph's node of a graph type `found`: every depth, by
/// path id.
fn inner_view(
    snapshot: &Snapshot,
    lines: &GraphLines<'_>,
    expansion: &Expansion<'_>,
    found: &NodeOfType<'_>,
    builds: &Builds,
) -> InnerView {
    let mut view = InnerView {
        nodes: Vec::new(),
        edges: Vec::new(),
        ports: Vec::new(),
    };
    walk_inner(snapshot, lines, expansion, found, builds, &mut view);
    view
}

fn walk_inner(
    snapshot: &Snapshot,
    lines: &GraphLines<'_>,
    expansion: &Expansion<'_>,
    record: &NodeOfType<'_>,
    builds: &Builds,
    view: &mut InnerView,
) {
    let locked = inner_lock(&record.id, &record.type_name);
    let Some(graph_type) = lines.graph_type(&record.type_name) else {
        return;
    };
    let mut input_outputs: BTreeMap<&str, Vec<PortView>> = BTreeMap::new();
    for (name, input_id) in &record.inputs {
        let (inputs, outputs, error) = builds.ports(input_id);
        let planned = expansion
            .node(input_id)
            .expect("the record names plan nodes");
        input_outputs.insert(name.as_str(), outputs.clone());
        view.nodes.push(NodeView {
            id: input_id.clone(),
            type_name: "input".into(),
            place: place(&planned.directive),
            locked: Some(locked.clone()),
            values: String::new(),
            uses: None,
            settings: Vec::new(),
            inputs,
            outputs,
            error,
            plan_nodes: vec![input_id.clone()],
            frame: None,
            within: Some(record.id.clone()),
            inner: None,
        });
        view.ports.push(InnerPortView {
            within: record.id.clone(),
            kind: PortKind::Input,
            name: name.clone(),
            node: input_id.clone(),
            port: Some(GRAPH_INPUT_PORT.to_string()),
        });
    }
    let mut local: Vec<NodeView> = Vec::new();
    for line in &graph_type.nodes {
        let inner_id = path_id(&record.id, &line.id);
        let nested = expansion.of_type(&inner_id);
        let mut node = match nested {
            Some(nested) => {
                let mut node = type_view(snapshot, expansion, nested, builds);
                node.settings = setting_views(snapshot, &line.directive)
                    .into_iter()
                    .map(|mut s| {
                        s.locked = Some(locked.clone());
                        s
                    })
                    .collect();
                node
            }
            None => {
                let planned = expansion
                    .node(&inner_id)
                    .expect("a plain inner node is a plan node");
                let (inputs, outputs, error) = builds.ports(&inner_id);
                let mut node = node_view(
                    snapshot,
                    line,
                    inputs,
                    outputs,
                    error,
                    vec![inner_id.clone()],
                );
                node.settings = applied_settings(snapshot, planned, &locked);
                node
            }
        };
        node.id.clone_from(&inner_id);
        node.locked = Some(locked.clone());
        node.within = Some(record.id.clone());
        let mut as_local = node.clone();
        as_local.id.clone_from(&line.id);
        local.push(as_local);
        view.nodes.push(node);
        if let Some(nested) = nested {
            walk_inner(snapshot, lines, expansion, nested, builds, view);
        }
    }
    for mut edge in edge_views(snapshot, &local, &graph_type.nodes) {
        if let Some(outputs) = edge
            .source_node
            .as_deref()
            .and_then(|s| input_outputs.get(s))
        {
            edge.source_port = default_port(outputs);
        }
        edge.target = path_id(&record.id, &edge.target);
        edge.source_node = edge.source_node.map(|s| path_id(&record.id, &s));
        edge.locked = Some(locked.clone());
        view.edges.push(edge);
    }
    for output in &graph_type.outputs {
        let reader = local.iter().find(|v| v.id == output.node);
        let port = output
            .port
            .clone()
            .or_else(|| reader.and_then(|r| default_port(&r.outputs)));
        view.ports.push(InnerPortView {
            within: record.id.clone(),
            kind: PortKind::Output,
            name: output.name.clone(),
            node: path_id(&record.id, &output.node),
            port,
        });
    }
}

/// The graph as the files at `path` write it.
///
/// # Errors
/// [`ViewError::Read`] when the root file cannot be read; [`ViewError::Config`] when the
/// files do not render (a syntax error). A config that renders but whose graph lines are
/// wrong is described with no nodes and that `error`; one that does not build is
/// described, with `error`.
pub fn describe_config(path: &Path) -> Result<ConfigView, ViewError> {
    let written = WrittenConfig::load(path)?;
    describe_written(&written)
}

/// [`describe_config`] of files already loaded.
///
/// # Errors
/// As [`describe_config`]'s [`ViewError::Config`].
pub fn describe_written(written: &WrittenConfig) -> Result<ConfigView, ViewError> {
    let snapshot = written.snapshot()?;
    let tree = snapshot.tree();
    let path = written.root().to_string_lossy().into_owned();
    let version = written.version();
    let read = read_graph_lines(tree).and_then(|lines| {
        let expansion = expand_as_written(&lines)?;
        Ok((lines, expansion))
    });
    let (lines, expansion) = match read {
        Ok(found) => found,
        Err(error) => {
            return Ok(ConfigView {
                path,
                version,
                nodes: Vec::new(),
                edges: Vec::new(),
                error: Some(error),
                graph_types: Vec::new(),
                frames: Vec::new(),
                clocks: Vec::new(),
            })
        }
    };
    let builds = Builds::of(&expansion, tree);
    let mut nodes = Vec::new();
    let mut chains = Vec::new();
    for line in &lines.nodes {
        let mut view = match expansion.of_type(&line.id) {
            Some(found) => {
                let mut view = type_view(&snapshot, &expansion, found, &builds);
                view.inner = Some(Box::new(inner_view(
                    &snapshot, &lines, &expansion, found, &builds,
                )));
                view
            }
            None => plain_view(&snapshot, line, &builds, vec![line.id.clone()]),
        };
        let chain = include_chain(&line.directive);
        view.frame = frame_id(&chain);
        chains.push(chain);
        nodes.push(view);
    }
    let edges = edge_views(&snapshot, &nodes, &lines.nodes);
    let graph_types = lines
        .types
        .iter()
        .map(|t| graph_type_view(&snapshot, t, &lines, tree))
        .collect();
    let error = crate::build::build_plan(tree).err();
    Ok(ConfigView {
        path,
        version,
        nodes,
        edges,
        error,
        graph_types,
        frames: frames_of(&chains),
        clocks: clock_sources_of(&expansion),
    })
}

/// One graph type as the editor edits it: its graph expanded on its own, each plan node
/// built on its own for its ports and errors.
fn graph_type_view(
    snapshot: &Snapshot,
    graph_type: &GraphType<'_>,
    lines: &GraphLines<'_>,
    tree: &Rendered,
) -> GraphTypeView {
    let expanded = expand_type(lines, graph_type);
    let expansion = &expanded.expansion;
    let builds = Builds::of(expansion, tree);
    let nodes: Vec<NodeView> = graph_type
        .nodes
        .iter()
        .map(|line| match expansion.of_type(&line.id) {
            Some(nested) => {
                let mut view = type_view(snapshot, expansion, nested, &builds);
                view.plan_nodes = Vec::new();
                view
            }
            None => plain_view(snapshot, line, &builds, Vec::new()),
        })
        .collect();
    let error = expanded
        .problems
        .first()
        .map(|p| p.message.clone())
        .or_else(|| {
            nodes
                .iter()
                .find_map(|n| n.error.as_ref().map(|e| format!("{}: {e}", n.id)))
        });
    let edges = edge_views(snapshot, &nodes, &graph_type.nodes);
    let inputs = graph_type
        .inputs
        .iter()
        .enumerate()
        .map(|(index, port)| {
            let found = edges
                .iter()
                .find(|e| e.source_node.as_deref() == Some(port.name.as_str()))
                .and_then(|reader| {
                    let target = nodes.iter().find(|n| n.id == reader.target)?;
                    target
                        .inputs
                        .iter()
                        .find(|p| Some(&p.name) == reader.target_port.as_ref())
                        .cloned()
                });
            let mut view = found.unwrap_or_else(|| unknown_port(&port.name));
            view.name.clone_from(&port.name);
            view.default = index == 0;
            view
        })
        .collect();
    let required = required_settings(&graph_type.name, &lines.types);
    GraphTypeView {
        name: graph_type.name.clone(),
        place: place(&graph_type.directive),
        locked: snapshot.lock_reason(&graph_type.directive),
        params: graph_type
            .params
            .iter()
            .map(|param| ParamView {
                name: param.name.clone(),
                targets: param.targets.clone(),
                place: place(&param.directive),
                locked: snapshot.lock_reason(&param.directive),
                required: required.contains(&param.name),
            })
            .collect(),
        inputs,
        outputs: type_output_ports(&expanded.outputs, &builds, true),
        nodes,
        edges,
        used_by: lines.used_by(&graph_type.name),
        error,
    }
}

/// The `connect` lines of one graph's nodes, in node order, then line order; `nodes` are
/// the views of `node_lines`, by id.
fn edge_views(
    snapshot: &Snapshot,
    nodes: &[NodeView],
    node_lines: &[NodeLine<'_>],
) -> Vec<EdgeView> {
    let mut edges = Vec::new();
    for node in nodes {
        let Some(line) = node_lines.iter().find(|l| l.id == node.id) else {
            continue;
        };
        for connect in children(&line.directive, Some("connect")) {
            let values: Vec<&str> = connect.values().iter().map(|v| v.text.as_str()).collect();
            let source = values.first().copied().unwrap_or_default().to_string();
            let port = values.get(1).map(|p| (*p).to_string());
            let parsed = parse_connect_directive(&connect)
                .ok()
                .and_then(|descriptor| {
                    let found = parse_port_ref(&descriptor.source).ok()?;
                    Some((found, descriptor))
                });
            let (source_node, mut source_port, repeat, repeat_until) = match &parsed {
                Some((found, descriptor)) => (
                    found.node.clone(),
                    found.port.clone(),
                    (descriptor.repeat > 1).then_some(descriptor.repeat),
                    descriptor.repeat_until,
                ),
                None => (None, None, None, None),
            };
            if source_port.is_none() {
                if let Some(feeding) = source_node
                    .as_deref()
                    .and_then(|s| nodes.iter().find(|n| n.id == s))
                {
                    source_port = default_port(&feeding.outputs);
                }
            }
            let target_port = match &port {
                Some(port) => parse_port_ref(&port.replace('~', ":"))
                    .ok()
                    .and_then(|r| r.node),
                None => default_port(&node.inputs),
            };
            edges.push(EdgeView {
                target: node.id.clone(),
                source,
                port,
                source_node,
                source_port,
                target_port,
                repeat,
                repeat_until,
                place: place(&connect),
                locked: snapshot.lock_reason(&connect),
            });
        }
    }
    edges
}

/// A node that is not in the config yet, built on its own to show its ports: what an
/// `AddNode` edit takes. The node is never started.
///
/// # Errors
/// [`ConfigError`] if the text does not parse, or the line does not read as a node.
pub fn preview_node(
    type_name: &str,
    values: &str,
    settings: &[(String, String)],
) -> Result<NodeView, ConfigError> {
    let body: String = settings
        .iter()
        .map(|(key, text)| format!("{key} {text};"))
        .collect();
    let mut line = format!("node {type_name} preview");
    if !values.is_empty() {
        line.push(' ');
        line.push_str(values);
    }
    let text = format!("graph {{ {line} {{ {body} }} }}");
    let tree = parse_document(&text)?;
    let lines = read_graph_lines(&tree)?;
    let expansion = expand(&lines)?;
    let node_line = &lines.nodes[0];
    let node = &expansion.nodes[0];
    let (inputs, outputs, error) = match built(node, &tree) {
        Ok(Some(made)) => (
            input_ports(made.inputs()),
            output_ports(made.outputs(), None),
            None,
        ),
        Ok(None) => (Vec::new(), Vec::new(), None),
        Err(error) => (Vec::new(), Vec::new(), Some(error)),
    };
    let directive = &node_line.directive;
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let settings = children(directive, None)
        .into_iter()
        .filter(|c| !ROUTING_KEYWORDS.contains(&c.name()))
        .map(|child| {
            let index = seen.entry(child.name().to_string()).or_insert(0);
            let view = SettingView {
                key: child.name().to_string(),
                index: *index,
                values: values_text(&child, 0),
                written: values_text(&child, 0),
                locked: None,
                definition: None,
                has_block: child.block().is_some(),
            };
            *index += 1;
            view
        })
        .collect();
    Ok(NodeView {
        id: node_line.id.clone(),
        type_name: node_line.type_name.clone(),
        place: Place {
            path: String::new(),
            line: 0,
        },
        locked: None,
        values: values.to_string(),
        uses: None,
        settings,
        inputs,
        outputs,
        error,
        plan_nodes: vec![node.path_id.clone()],
        frame: None,
        within: None,
        inner: None,
    })
}
