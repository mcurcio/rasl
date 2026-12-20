//! The one reader of graph lines: which directives make the graph, and their names. A port of
//! Python's `rasl.config.structure`.
//!
//! - Every unnamed top-level `graph { ... }` block is part of the one running graph: the blocks
//!   run together, in reading order, and a node id used twice in them is an error naming both
//!   places (`rasl/duplicate-id`).
//! - A named `graph Name { ... }` at the top level defines a node type ([`GraphType`]): its
//!   `node` lines, its settings (`param` lines), its inputs (`input`) and outputs (`output`).
//! - Inside a running graph block only `node` and `clock` lines are allowed, inside a type's
//!   graph only `node`, `clock`, `param`, `input` and `output`; anything else is
//!   `rasl/unknown-directive`.
//! - Every graph owns one show clock. A `clock { rate <r>; connect <node>[.<port>]; }` block
//!   ([`ClockSettings`]) sets it: on a running graph block (the show's clock, one across all
//!   the blocks), in a type's body (the default for every node of the type) or on a nested
//!   graph's node (that graph's clock). It holds settings only, never nodes.
//! - The types are checked once each: their place, their lines, the names a `connect` line in
//!   them may use, that no type uses itself, and that no type has a registered node type's name.
//!
//! It also holds the grammar of the names a graph line writes ([`ID_PATTERN`], [`PortRef`]).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use rasl_graph::ports::names::PORT_NAME_PATTERN;
use rasl_graph::{get_node_type, NodeType, Slice};
use regex::Regex;

use crate::document::{arg_texts, children, line_of};
use crate::error::{config_error, ConfigError, Placed};
use crate::tree::{Diagnostic, Directive, Rendered, StepKind};

/// The keyword of a graph block: unnamed, the running graph; named, a node type.
pub const GRAPH: &str = "graph";

/// What a running graph block may hold; anything else is `rasl/unknown-directive`.
pub const RUNNING_GRAPH_DIRECTIVES: &[&str] = &["node", CLOCK];

/// What a type's graph may hold; anything else is `rasl/unknown-directive`.
pub const TYPE_GRAPH_DIRECTIVES: &[&str] = &["node", CLOCK, "param", "input", "output"];

/// The keyword of a graph's `clock` settings block, and a name no `param` may take.
pub const CLOCK: &str = "clock";

/// What a `clock` settings block may hold; anything else is `rasl/unknown-directive`.
pub const CLOCK_DIRECTIVES: &[&str] = &["rate", "connect"];

/// A node id a graph line writes: letters, digits and `_`, not first a digit. A port it
/// names follows [`PORT_NAME_PATTERN`] (`rasl_graph::ports::names`), the same today.
pub const ID_PATTERN: &str = r"[A-Za-z_][A-Za-z0-9_]*";

/// What joins a node's id and an inner node's id in a path id (`left/smooth`): never in a
/// written id.
pub const PATH_SEPARATOR: &str = "/";

/// The lines in a node's block that describe routing, not the node's settings.
pub const ROUTING_KEYWORDS: &[&str] = &["connect", "edge"];

/// The lines in a node's block that are not its settings: routing, and a nested graph's
/// `clock` settings block. The one list [`setting_lines`] skips, so [`written_settings`] and
/// a nested graph's settings skip it alike.
pub const NOT_SETTINGS: &[&str] = &["connect", "edge", CLOCK];

/// What a node id a new edit writes may be: what a `connect` line can name.
pub static WRITTEN_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"\A{ID_PATTERN}\z")).expect("valid pattern"));

static PARAM_TARGET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\A(?P<node>{ID_PATTERN})\.(?P<key>{ID_PATTERN})\z"
    ))
    .expect("valid")
});

static OUTPUT_TARGET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\A(?P<node>{ID_PATTERN})(?:\.(?P<port>{PORT_NAME_PATTERN}))?\z"
    ))
    .expect("valid")
});

static PORT_REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\A(?P<node>{ID_PATTERN})?(?:\[(?P<s1s>[0-9]*):?(?P<s1e>[0-9]*)\])?(?:\.(?P<port>{PORT_NAME_PATTERN}))?(?:\[(?P<s2s>[0-9]*):?(?P<s2e>[0-9]*)\])?\z"
    ))
    .expect("valid")
});

/// A port reference from connect syntax.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct PortRef {
    /// Node name (required for a source, `None` for a target that names only a port).
    pub node: Option<String>,
    /// Port name, or `None` for the default.
    pub port: Option<String>,
    /// Channel slice, or `None` for the whole port.
    pub slice: Option<Slice>,
}

/// A port reference string that does not read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Invalid port reference: {}", crate::py::repr(.0))]
pub struct PortRefError(pub String);

/// Parse a port reference: `node`, `node.port`, `node[0:100]`, `node[0:].port`,
/// `node.port[0:]`, or `port` alone. An empty string is all `None`.
///
/// # Errors
/// [`PortRefError`] if `text` does not match the syntax.
pub fn parse_port_ref(text: &str) -> Result<PortRef, PortRefError> {
    if text.is_empty() {
        return Ok(PortRef::default());
    }
    let caps = PORT_REF
        .captures(text)
        .ok_or_else(|| PortRefError(text.to_string()))?;
    let bound = |name: &str| caps.name(name).map(|m| m.as_str());
    let slice = |start: Option<&str>, end: Option<&str>| -> Result<Option<Slice>, PortRefError> {
        if start.is_none() && end.is_none() {
            return Ok(None);
        }
        let number = |text: &str| {
            text.parse::<usize>()
                .map_err(|_| PortRefError(text.to_string()))
        };
        Ok(Some(Slice {
            start: match start {
                Some(s) if !s.is_empty() => number(s)?,
                _ => 0,
            },
            end: match end {
                Some(e) if !e.is_empty() => Some(number(e)?),
                _ => None,
            },
        }))
    };
    // A slice after the port wins when both are written.
    let after_port = slice(bound("s2s"), bound("s2e"))?;
    let slice = match after_port {
        Some(found) => Some(found),
        None => slice(bound("s1s"), bound("s1e"))?,
    };
    Ok(PortRef {
        node: bound("node").map(String::from),
        port: bound("port").map(String::from),
        slice,
    })
}

/// The id a `node` directive gives its node, or `None` when it has no values.
///
/// `node <id> { type <Type>; }` names it first; every other form names it second.
pub fn node_id_of(directive: &Directive<'_>) -> Option<String> {
    let args = arg_texts(directive);
    match args.len() {
        0 => None,
        1 => Some(args[0].clone()),
        _ => Some(args[1].clone()),
    }
}

/// A `node` directive's type name and id: `node <Type> <id> [values...] { ... }` or
/// `node <id> { type <Type>; ... }`.
///
/// # Errors
/// `rasl/node-syntax` if the directive is neither form.
pub fn node_spec(
    directive: &Directive<'_>,
    tree: &Rendered,
) -> Result<(String, String), ConfigError> {
    let node_error =
        |at: &Directive<'_>, message: &str| config_error(at, message, "rasl/node-syntax", tree);
    let args = arg_texts(directive);
    if args.is_empty() {
        return Err(node_error(directive, "Node directive requires a name"));
    }
    if args.len() == 1 {
        let node_id = &args[0];
        let type_args = children(directive, Some("type"))
            .first()
            .map(arg_texts)
            .unwrap_or_default();
        return match type_args.first() {
            Some(type_name) => Ok((type_name.clone(), node_id.clone())),
            None => Err(node_error(
                directive,
                &format!("Node '{node_id}' requires 'type' directive"),
            )),
        };
    }
    Ok((args[0].clone(), args[1].clone()))
}

/// One `node` line of a graph, as rasl reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeLine<'t> {
    /// The node's id as written (unique in its graph).
    pub id: String,
    /// Its type name as written.
    pub type_name: String,
    /// The `node` directive: its block holds the settings and `connect` lines.
    pub directive: Directive<'t>,
    /// Its `clock { rate <r>; connect <node>[.<port>]; }` settings block: on a node of a
    /// graph type (a nested graph), that graph's clock; refused on a node of a registered
    /// type (`rasl/clock-place`).
    pub clock: Option<ClockSettings<'t>>,
}

/// A `clock { rate <r>; connect <node>[.<port>]; }` settings block, written on a running
/// graph block (the show's clock), in a graph type's body (the default for every node of
/// the type) or on a nested graph's node (that graph's clock). It holds settings only,
/// never nodes.
#[derive(Debug, Clone, PartialEq)]
pub struct ClockSettings<'t> {
    /// Its `rate` line: show seconds per second of the outer graph's clock, 0 or more,
    /// finite; `None` when it has none (the next in precedence applies: a nested graph's
    /// node, then its type's default, then 1).
    pub rate: Option<f64>,
    /// Its `connect <node>[.<port>];` line, only on a nested graph's node: the rate follows
    /// that output live (time model T7). The node is named in the graph the node line is
    /// written in, as its other `connect` lines name nodes.
    pub input: Option<ClockSource<'t>>,
    /// The `clock` directive.
    pub directive: Directive<'t>,
}

/// A nested graph's live rate input: `connect <node>[.<port>];` in its node's `clock` block.
/// The first value of that output, read each tick, is the clock's rate relative to its
/// parent from the next tick on (time model T7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockSource<'t> {
    /// The node, as written in the graph the nested graph's node line is written in.
    pub node: String,
    /// Its output port; `None` for its default.
    pub port: Option<String>,
    /// The `connect` line.
    pub directive: Directive<'t>,
}

/// One `<node>.<key>` of a `param` line: an inner node (local id) and its setting key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ParamTarget {
    /// The inner node's id, as the type's graph writes it (local).
    pub node: String,
    /// That inner node's setting key.
    pub key: String,
}

/// One `param <setting> <node>.<key> [<node>.<key> ...];` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamLine<'t> {
    /// The setting name a node of the type writes.
    pub name: String,
    /// The inner settings it feeds, distinct, in written order.
    pub targets: Vec<ParamTarget>,
    /// The `param` line.
    pub directive: Directive<'t>,
}

/// A value a node of a graph type gives one of its inner nodes' settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamValue<'t> {
    /// The inner node's setting key.
    pub key: String,
    /// The setting line, on the node of the graph type, that gives the value.
    pub directive: Directive<'t>,
}

/// One `input <port>;` line of a type's graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputLine<'t> {
    /// The port's name on a node of the type.
    pub name: String,
    /// The `input` line.
    pub directive: Directive<'t>,
}

/// One `output <port> <inner node>[.<port>];` line of a type's graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputLine<'t> {
    /// The port's name on a node of the type.
    pub name: String,
    /// The inner node it reads (local id).
    pub node: String,
    /// That inner node's output port; `None` for its default.
    pub port: Option<String>,
    /// The `output` line.
    pub directive: Directive<'t>,
}

/// A node type written as a graph: a named top-level `graph Name { ... }`.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphType<'t> {
    /// The type's name.
    pub name: String,
    /// The `graph Name { ... }` line.
    pub directive: Directive<'t>,
    /// The type's graph's `node` lines, in reading order.
    pub nodes: Vec<NodeLine<'t>>,
    /// Its settings, in reading order.
    pub params: Vec<ParamLine<'t>>,
    /// Its input ports, in reading order; the first is the default.
    pub inputs: Vec<InputLine<'t>>,
    /// Its output ports, in reading order; the first is the default.
    pub outputs: Vec<OutputLine<'t>>,
    /// Its body's `clock { rate <r>; }` block: the default rate of every node of the type.
    pub clock: Option<ClockSettings<'t>>,
}

impl<'t> GraphType<'t> {
    /// The type's graph's node line with id `local_id`.
    pub fn node(&self, local_id: &str) -> Option<&NodeLine<'t>> {
        self.nodes.iter().find(|line| line.id == local_id)
    }
}

/// The config's graph lines: the running graph's blocks and node lines, and the node types
/// written as graphs. Made only by [`read_graph_lines`], which has checked them.
#[derive(Debug, Clone)]
pub struct GraphLines<'t> {
    /// The rendered config the lines were read from.
    pub tree: &'t Rendered,
    /// Every unnamed top-level `graph` block, in reading order; never empty.
    pub blocks: Vec<Directive<'t>>,
    /// Every `node` line of those blocks, in reading order.
    pub nodes: Vec<NodeLine<'t>>,
    /// Every named top-level `graph Name { ... }`, in reading order.
    pub types: Vec<GraphType<'t>>,
    /// The running graph's `clock { rate <r>; }` block (the show's clock), from whichever
    /// running graph block writes it; a second is `rasl/duplicate-clock`.
    pub clock: Option<ClockSettings<'t>>,
}

impl<'t> GraphLines<'t> {
    /// The running graph's node line with id `node_id`.
    pub fn node(&self, node_id: &str) -> Option<&NodeLine<'t>> {
        self.nodes.iter().find(|line| line.id == node_id)
    }

    /// The graph type named `name`.
    pub fn graph_type(&self, name: &str) -> Option<&GraphType<'t>> {
        find_type(&self.types, name)
    }

    /// The running graph's ids of the nodes of graph type `name`, at any depth, in order.
    /// Each type is walked once, with an explicit stack: linear in the type lines, at any
    /// depth.
    pub fn used_by(&self, name: &str) -> Vec<String> {
        let index = TypeIndex::new(&self.types);
        let mut holds: HashMap<&str, bool> = HashMap::new();
        self.nodes
            .iter()
            .filter(|line| reaches(&index, &line.type_name, name, &mut holds))
            .map(|line| line.id.clone())
            .collect()
    }
}

/// Whether a node of type `type_name` holds a node of type `name` at any depth (or is one).
/// `holds` remembers each graph type's answer; a type met again while its own answer is still
/// open (only in a cycle) counts as not holding it.
fn reaches<'a>(
    index: &TypeIndex<'a, '_>,
    type_name: &'a str,
    name: &str,
    holds: &mut HashMap<&'a str, bool>,
) -> bool {
    // Post-order: a type is decided once every type its lines use is
    let known = |type_name: &str, holds: &HashMap<&'a str, bool>| {
        type_name == name || holds.get(type_name).copied().unwrap_or(false)
    };
    if type_name == name || index.get(type_name).is_none() {
        return type_name == name;
    }
    let mut stack: Vec<(&'a str, bool)> = vec![(type_name, false)];
    while let Some((current, children_done)) = stack.pop() {
        let Some(graph_type) = index.get(current) else {
            continue;
        };
        if children_done {
            let found = graph_type
                .nodes
                .iter()
                .any(|line| known(&line.type_name, holds));
            holds.insert(current, found);
            continue;
        }
        if current == name || holds.contains_key(current) {
            continue;
        }
        holds.insert(current, false);
        stack.push((current, true));
        for line in graph_type.nodes.iter().rev() {
            let used = line.type_name.as_str();
            if used != name && index.get(used).is_some() && !holds.contains_key(used) {
                stack.push((used, false));
            }
        }
    }
    known(type_name, holds)
}

/// The graph types by name, built once: each lookup is constant time. A name written twice
/// finds the first, as reading order does.
pub(crate) struct TypeIndex<'a, 't>(HashMap<&'a str, &'a GraphType<'t>>);

impl<'a, 't> TypeIndex<'a, 't> {
    /// The index of `types`.
    pub(crate) fn new(types: &'a [GraphType<'t>]) -> Self {
        let mut index = HashMap::with_capacity(types.len());
        for graph_type in types {
            index.entry(graph_type.name.as_str()).or_insert(graph_type);
        }
        Self(index)
    }

    /// The graph type named `name`.
    pub(crate) fn get(&self, name: &str) -> Option<&'a GraphType<'t>> {
        self.0.get(name).copied()
    }
}

pub(crate) fn find_type<'a, 't>(
    types: &'a [GraphType<'t>],
    name: &str,
) -> Option<&'a GraphType<'t>> {
    types.iter().find(|t| t.name == name)
}

fn is_running_block(directive: &Directive<'_>) -> bool {
    directive.name() == GRAPH
        && directive.values().is_empty()
        && directive.block().is_some()
        && directive.parent().is_none()
}

/// Whether `directive` is a `node` line of the running graph: written in an unnamed top-level
/// `graph` block.
pub fn in_running_graph(directive: &Directive<'_>) -> bool {
    directive.name() == "node" && directive.parent().is_some_and(|p| is_running_block(&p))
}

fn place_text(directive: &Directive<'_>) -> String {
    format!(
        "{}:{}",
        directive.origin().place.path().unwrap_or_default(),
        line_of(directive)
    )
}

/// Problems found while reading, each placed on its line.
struct Problems<'t> {
    tree: &'t Rendered,
    found: Vec<Diagnostic>,
}

impl<'t> Problems<'t> {
    fn add(&mut self, at: &impl Placed, message: &str, code: &str) {
        self.found.push(at.diagnostic(message, code));
    }

    fn extend(&mut self, error: ConfigError) {
        self.found.extend(error.diagnostics.iter().cloned());
    }

    fn finish(self) -> Result<(), ConfigError> {
        if self.found.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::from_diagnostics(self.found, self.tree))
        }
    }
}

/// Read the running graph's lines and the node types written as graphs.
///
/// # Errors
/// Every problem found, each placed on its line, as one [`ConfigError`]: `rasl/no-graph`,
/// `rasl/graph-syntax`, `rasl/graph-type-place`, `rasl/type-name-clash`,
/// `rasl/unknown-directive`, `rasl/graph-type-line`, `rasl/graph-type-scope`,
/// `rasl/graph-type-cycle`, `rasl/node-syntax`, `rasl/node-id` and `rasl/duplicate-id`, as
/// Python's `read_graph_lines` documents them.
pub fn read_graph_lines(tree: &Rendered) -> Result<GraphLines<'_>, ConfigError> {
    let mut problems = Problems {
        tree,
        found: Vec::new(),
    };
    let mut blocks = Vec::new();
    let mut named: Vec<(String, Directive<'_>)> = Vec::new();
    // Each name in `named`, by its index there
    let mut named_at: HashMap<String, usize> = HashMap::new();
    for directive in tree.block().iter() {
        if directive.name() != GRAPH {
            continue;
        }
        if directive.block().is_none() || directive.values().len() > 1 {
            problems.add(
                &directive,
                "A 'graph' line takes a block, and at most one name: 'graph { ... }' or 'graph Name { ... }'",
                "rasl/graph-syntax",
            );
        } else if let Some(value) = directive.values().first() {
            let name = value.text.clone();
            if directive
                .origin()
                .via
                .iter()
                .any(|s| s.kind == StepKind::Use)
            {
                problems.add(
                    &directive,
                    &format!(
                        "graph {name} is made by a @use of a snippet; a named graph is written at the \
                         top level of the root file or of a file included once"
                    ),
                    "rasl/graph-type-place",
                );
                continue;
            }
            if let Some((_, earlier)) = named_at.get(&name).map(|&at| &named[at]) {
                if earlier.origin().place == directive.origin().place {
                    problems.add(
                        &directive,
                        &format!(
                            "graph {name} is read twice: its file {} is included more than once; a \
                             named graph is written in the root file or in a file included once",
                            directive.origin().place.path().unwrap_or_default()
                        ),
                        "rasl/graph-type-place",
                    );
                } else {
                    let message =
                        format!("graph {name} is also written at {}", place_text(earlier));
                    problems.add(&directive, &message, "rasl/type-name-clash");
                }
                continue;
            }
            named_at.insert(name.clone(), named.len());
            named.push((name, directive));
        } else {
            blocks.push(directive);
        }
    }
    if blocks.is_empty() {
        problems.add(
            tree,
            "No 'graph' block found in configuration",
            "rasl/no-graph",
        );
    }

    let types: Vec<GraphType<'_>> = named
        .iter()
        .map(|(name, directive)| read_type(name, *directive, tree, &mut problems))
        .collect();
    let running: Vec<Directive<'_>> = blocks.iter().flat_map(|b| children(b, None)).collect();
    let (nodes, clock) = read_nodes(
        &running,
        RUNNING_GRAPH_DIRECTIVES,
        "a graph block: it holds only 'node' and 'clock' lines",
        ClockOwner::Show,
        tree,
        &mut problems,
    );
    check_clock_places(&types, &nodes, &mut problems);
    check_types_inside_types(&types, &mut problems);
    check_cycles(&types, &mut problems);
    if let Err(error) = ensure_type_names_free(&types, tree) {
        problems.extend(error);
    }
    problems.finish()?;
    Ok(GraphLines {
        tree,
        blocks,
        nodes,
        types,
        clock,
    })
}

/// The registered node type `name` names (an alias included), or `None`: a name a graph type
/// may not have.
pub fn built_in_type(name: &str) -> Option<&'static NodeType> {
    get_node_type(name)
}

/// A node line's setting lines: its block's lines but [`NOT_SETTINGS`] and the `type` line of
/// `node <id> { type <Type>; }`, in written order. The one home of which lines are settings.
pub(crate) fn setting_lines<'t>(directive: &Directive<'t>) -> Vec<Directive<'t>> {
    children(directive, None)
        .into_iter()
        .filter(|child| {
            !NOT_SETTINGS.contains(&child.name())
                && !(child.name() == "type" && directive.values().len() == 1)
        })
        .collect()
}

/// The settings a node line gives itself: its block's setting lines (not `connect`, nor its
/// `clock` block, nor the `type` line of `node <id> { type <Type>; }`) and, for a registered
/// type, what the values after its id give (its positional reader; values it refuses give
/// none).
pub fn written_settings(line: &NodeLine<'_>) -> BTreeSet<String> {
    let directive = line.directive;
    let mut keys: BTreeSet<String> = setting_lines(&directive)
        .iter()
        .map(|child| child.name().to_string())
        .collect();
    let words: Vec<String> = arg_texts(&directive).into_iter().skip(2).collect();
    if !words.is_empty() {
        if let Some(read) = get_node_type(&line.type_name).and_then(|ty| ty.positional) {
            let written: Vec<String> = directive.values()[2..]
                .iter()
                .map(|v| v.text.clone())
                .collect();
            if let Ok(found) = read(&words, &written) {
                keys.extend(found.keys().cloned());
            }
        }
    }
    keys
}

/// The required settings of a registered node type, read from its settings' JSON schema
/// (`required`), less `id`, which rasl gives every node.
pub fn registered_required(ty: &NodeType) -> BTreeSet<String> {
    let schema = (ty.schema)();
    schema
        .get("required")
        .and_then(|r| r.as_array())
        .map(|names| {
            names
                .iter()
                .filter_map(|n| n.as_str())
                .filter(|n| *n != "id")
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// The settings a node of type `type_name` must write: the one home of that rule.
///
/// A registered type's are its config's required fields, but `id`. A graph type's are its
/// `param` lines with any target that feeds a setting its inner node's type requires and the
/// inner node's own line does not give. An unknown type has none (the build reports it).
pub fn required_settings(type_name: &str, types: &[GraphType<'_>]) -> BTreeSet<String> {
    RequiredSettings::new(types).of(type_name).clone()
}

/// [`required_settings`] for many types of one config: each type is worked out once, walking
/// the nesting with an explicit stack (linear in the type lines, at any depth), and kept.
pub(crate) struct RequiredSettings<'a, 't> {
    index: TypeIndex<'a, 't>,
    found: HashMap<String, BTreeSet<String>>,
}

impl<'a, 't> RequiredSettings<'a, 't> {
    /// Nothing worked out yet, for the types `types`.
    pub(crate) fn new(types: &'a [GraphType<'t>]) -> Self {
        Self {
            index: TypeIndex::new(types),
            found: HashMap::new(),
        }
    }

    /// The settings a node of type `type_name` must write ([`required_settings`]).
    pub(crate) fn of(&mut self, type_name: &str) -> &BTreeSet<String> {
        if !self.found.contains_key(type_name) {
            self.work_out(type_name);
        }
        &self.found[type_name]
    }

    /// The inner node lines a graph type's `param` lines target, with the setting each feeds.
    fn targets(graph_type: &'a GraphType<'t>) -> impl Iterator<Item = (&'a NodeLine<'t>, &'a str)> {
        graph_type.params.iter().flat_map(move |param| {
            param.targets.iter().filter_map(move |target| {
                graph_type
                    .node(&target.node)
                    .map(|inner| (inner, target.key.as_str()))
            })
        })
    }

    /// Work out `type_name` and every type below it not yet known, children before parents.
    /// A type met again while its own answer is open (only in a cycle, which the reader
    /// refuses) counts as requiring nothing.
    fn work_out(&mut self, type_name: &str) {
        let Some(root) = self.index.get(type_name) else {
            self.found
                .insert(type_name.to_owned(), registered_required_of(type_name));
            return;
        };
        let mut open: HashSet<&'a str> = HashSet::new();
        let mut stack: Vec<(&'a GraphType<'t>, bool)> = vec![(root, false)];
        while let Some((graph_type, children_done)) = stack.pop() {
            let name = graph_type.name.as_str();
            if children_done {
                let required: BTreeSet<String> = graph_type
                    .params
                    .iter()
                    .filter(|param| {
                        param.targets.iter().any(|target| {
                            graph_type.node(&target.node).is_some_and(|inner| {
                                self.found
                                    .get(&inner.type_name)
                                    .is_some_and(|r| r.contains(&target.key))
                                    && !written_settings(inner).contains(&target.key)
                            })
                        })
                    })
                    .map(|param| param.name.clone())
                    .collect();
                open.remove(name);
                self.found.insert(name.to_owned(), required);
                continue;
            }
            if self.found.contains_key(name) || !open.insert(name) {
                continue;
            }
            stack.push((graph_type, true));
            for (inner, _) in Self::targets(graph_type) {
                let used = inner.type_name.as_str();
                if self.found.contains_key(used) || open.contains(used) {
                    continue;
                }
                match self.index.get(used) {
                    Some(nested) => stack.push((nested, false)),
                    None => {
                        self.found
                            .insert(used.to_owned(), registered_required_of(used));
                    }
                }
            }
        }
    }
}

/// A registered node type's required settings ([`registered_required`]); none for a name no
/// type is registered under.
fn registered_required_of(type_name: &str) -> BTreeSet<String> {
    get_node_type(type_name)
        .map(registered_required)
        .unwrap_or_default()
}

/// Check that no node type written as a graph has the name of a registered node type, aliases
/// included.
///
/// # Errors
/// `rasl/type-name-clash` on each such graph line, naming the registered type. Python names
/// the class (`module.qualname`); Rust names the registered type, which has no module.
pub fn ensure_type_names_free(types: &[GraphType<'_>], tree: &Rendered) -> Result<(), ConfigError> {
    let found: Vec<Diagnostic> = types
        .iter()
        .filter_map(|graph_type| {
            built_in_type(&graph_type.name).map(|ty| {
                graph_type.directive.diagnostic(
                    &format!(
                        "graph {} (at {}) has the name of a built-in node type, {}; give the graph another name",
                        graph_type.name,
                        place_text(&graph_type.directive),
                        ty.name
                    ),
                    "rasl/type-name-clash",
                )
            })
        })
        .collect();
    if found.is_empty() {
        Ok(())
    } else {
        Err(ConfigError::from_diagnostics(found, tree))
    }
}

/// Whose clock a `clock` settings block sets: what its messages name, and whether it may
/// take a live rate input.
#[derive(Clone, Copy)]
enum ClockOwner<'a> {
    /// A running graph block's: the show's clock.
    Show,
    /// A graph type's body: the default of every node of the type.
    Type(&'a str),
    /// A nested graph's node line (its id): that graph's clock.
    Node(&'a str),
}

impl ClockOwner<'_> {
    fn label(self) -> String {
        match self {
            Self::Show => "the show's clock".to_owned(),
            Self::Type(name) => format!("graph {name}'s clock"),
            Self::Node(id) => format!("node {id}'s clock"),
        }
    }
}

/// A graph's `node` lines and its one `clock` settings block (a second is
/// `rasl/duplicate-clock`, naming both places).
fn read_nodes<'t>(
    directives: &[Directive<'t>],
    allowed: &[&str],
    place: &str,
    owner: ClockOwner<'_>,
    tree: &'t Rendered,
    problems: &mut Problems<'t>,
) -> (Vec<NodeLine<'t>>, Option<ClockSettings<'t>>) {
    let mut nodes: Vec<NodeLine<'t>> = Vec::new();
    let clocks: Vec<Directive<'t>> = directives
        .iter()
        .filter(|d| d.name() == CLOCK)
        .copied()
        .collect();
    let clock = read_one_clock(&clocks, owner, problems);
    for &directive in directives {
        if directive.name() == GRAPH
            && !directive.values().is_empty()
            && directive.block().is_some()
        {
            problems.add(
                &directive,
                &format!(
                    "graph {} is written inside a graph; a named graph is written at the top level \
                     of the root file or of a file included once",
                    directive.values()[0].text
                ),
                "rasl/graph-type-place",
            );
            continue;
        }
        if !allowed.contains(&directive.name()) {
            problems.add(
                &directive,
                &format!("Unknown directive '{}' in {place}", directive.name()),
                "rasl/unknown-directive",
            );
            continue;
        }
        if directive.name() != "node" {
            continue;
        }
        let (type_name, node_id) = match node_spec(&directive, tree) {
            Ok(spec) => spec,
            Err(error) => {
                problems.extend(error);
                continue;
            }
        };
        if node_id.contains(PATH_SEPARATOR) {
            problems.add(
                &directive,
                &format!(
                    "Node id '{node_id}' holds '{PATH_SEPARATOR}': rasl names the nodes inside a node \
                     of a graph type '<node>{PATH_SEPARATOR}<inner>', so a written id may not hold it"
                ),
                "rasl/node-id",
            );
            continue;
        }
        if let Some(earlier) = nodes.iter().find(|line| line.id == node_id) {
            let message = format!(
                "Node id '{node_id}' is also written at {}",
                place_text(&earlier.directive)
            );
            problems.add(&directive, &message, "rasl/duplicate-id");
            continue;
        }
        let clock = read_one_clock(
            &children(&directive, Some(CLOCK)),
            ClockOwner::Node(&node_id),
            problems,
        );
        nodes.push(NodeLine {
            id: node_id,
            type_name,
            directive,
            clock,
        });
    }
    (nodes, clock)
}

/// The first of `blocks` (one owner's `clock` blocks, in reading order) as its settings;
/// each later one is `rasl/duplicate-clock`, naming both places.
fn read_one_clock<'t>(
    blocks: &[Directive<'t>],
    owner: ClockOwner<'_>,
    problems: &mut Problems<'t>,
) -> Option<ClockSettings<'t>> {
    let (first, later) = blocks.split_first()?;
    for again in later {
        problems.add(
            again,
            &format!(
                "{} is set by two 'clock' blocks, at {} and at {}: write one",
                owner.label(),
                place_text(first),
                place_text(again)
            ),
            "rasl/duplicate-clock",
        );
    }
    read_clock_settings(*first, owner, problems)
}

/// One `clock { rate <r>; connect <node>[.<port>]; }` settings block; `None` when it does not
/// read, each problem placed on its line.
fn read_clock_settings<'t>(
    directive: Directive<'t>,
    owner: ClockOwner<'_>,
    problems: &mut Problems<'t>,
) -> Option<ClockSettings<'t>> {
    let label = owner.label();
    if directive.block().is_none() || !directive.values().is_empty() {
        problems.add(
            &directive,
            &format!(
                "{label}: a 'clock' line takes no values and a block: \
                 'clock {{ rate <r>; connect <node>[.<port>]; }}'"
            ),
            "rasl/clock-syntax",
        );
        return None;
    }
    let mut rate = None;
    let mut input = None;
    let mut rates = 0;
    let mut connects = 0;
    for line in children(&directive, None) {
        match line.name() {
            "rate" => {
                rates += 1;
                if rates > 1 {
                    problems.add(
                        &line,
                        &format!("{label}: 'rate' is given twice"),
                        "rasl/clock-syntax",
                    );
                    continue;
                }
                let read = match line.values() {
                    [value] if value.kind == crate::tree::ValueKind::Word => {
                        value.text.parse::<f64>().ok()
                    }
                    _ => None,
                };
                match read {
                    Some(r) if r.is_finite() && r >= 0.0 && line.block().is_none() => {
                        rate = Some(r);
                    }
                    _ => problems.add(
                        &line,
                        &format!(
                            "{label}: 'rate' takes one number, 0 or more (show seconds per second \
                             of the outer graph's clock); a negative rate is not supported"
                        ),
                        "rasl/clock-rate",
                    ),
                }
            }
            "connect" => {
                connects += 1;
                if !matches!(owner, ClockOwner::Node(_)) {
                    problems.add(
                        &line,
                        &format!(
                            "{label}: only a nested graph's node takes a live rate input; the \
                             show's clock and a type's default take 'rate' only"
                        ),
                        "rasl/clock-input",
                    );
                    continue;
                }
                let source = match arg_texts(&line).as_slice() {
                    [one] if connects == 1 && line.block().is_none() => {
                        parse_port_ref(one).ok().filter(|r| r.slice.is_none())
                    }
                    _ => None,
                };
                match source.and_then(|r| r.node.map(|node| (node, r.port))) {
                    Some((node, port)) => {
                        input = Some(ClockSource {
                            node,
                            port,
                            directive: line,
                        });
                    }
                    None => problems.add(
                        &line,
                        &format!(
                            "{label}: a clock takes one live rate input, \
                             'connect <node>[.<port>];' with no slice"
                        ),
                        "rasl/clock-input",
                    ),
                }
            }
            other => problems.add(
                &line,
                &format!("Unknown directive '{other}' in {label}: a 'clock' block holds only 'rate' and 'connect' lines"),
                "rasl/unknown-directive",
            ),
        }
    }
    Some(ClockSettings {
        rate,
        input,
        directive,
    })
}

/// A `clock` block sets a nested graph's clock: on a node of a registered node type it is
/// `rasl/clock-place`. Checked once every type is read, the running graph's nodes and the
/// types' alike.
fn check_clock_places<'t>(
    types: &[GraphType<'t>],
    running: &[NodeLine<'t>],
    problems: &mut Problems<'t>,
) {
    let index = TypeIndex::new(types);
    let lines = running.iter().chain(types.iter().flat_map(|t| &t.nodes));
    for line in lines {
        let Some(clock) = &line.clock else { continue };
        if index.get(&line.type_name).is_none() && built_in_type(&line.type_name).is_some() {
            problems.add(
                &clock.directive,
                &format!(
                    "node {}: a 'clock' block sets a nested graph's clock, and {} is a node \
                     type, not a graph type: it runs on its graph's clock",
                    line.id, line.type_name
                ),
                "rasl/clock-place",
            );
        }
    }
}

fn read_type<'t>(
    name: &str,
    directive: Directive<'t>,
    tree: &'t Rendered,
    problems: &mut Problems<'t>,
) -> GraphType<'t> {
    let lines = children(&directive, None);
    let (nodes, clock) = read_nodes(
        &lines,
        TYPE_GRAPH_DIRECTIVES,
        &format!(
            "graph {name}: a node type's graph holds only 'node', 'clock', 'param', 'input' and \
             'output' lines"
        ),
        ClockOwner::Type(name),
        tree,
        problems,
    );
    let local: BTreeSet<&str> = nodes.iter().map(|line| line.id.as_str()).collect();

    let unique = |problems: &mut Problems<'t>,
                  line: &Directive<'t>,
                  kind: &str,
                  names: &mut Vec<String>|
     -> bool {
        let written = arg_texts(line).swap_remove(0);
        if names.contains(&written) {
            problems.add(
                line,
                &format!("graph {name}: {kind} '{written}' is given twice"),
                "rasl/graph-type-line",
            );
            return false;
        }
        names.push(written);
        true
    };

    let mut inputs = Vec::new();
    let mut input_names: Vec<String> = Vec::new();
    for line in lines.iter().filter(|l| l.name() == "input") {
        let values = arg_texts(line);
        if values.len() != 1 || line.block().is_some() || !WRITTEN_ID.is_match(&values[0]) {
            problems.add(
                line,
                &format!("graph {name}: input takes one name, like 'input <port>'"),
                "rasl/graph-type-line",
            );
        } else if local.contains(values[0].as_str()) {
            problems.add(
                line,
                &format!(
                    "graph {name}: input '{}' has the id of a node of this graph; give the input another name",
                    values[0]
                ),
                "rasl/graph-type-line",
            );
        } else if unique(problems, line, "input", &mut input_names) {
            inputs.push(InputLine {
                name: values[0].clone(),
                directive: *line,
            });
        }
    }

    let readable: BTreeSet<&str> = local
        .iter()
        .copied()
        .chain(input_names.iter().map(String::as_str))
        .collect();
    for line in &nodes {
        // Its `connect` lines, and its clock's live rate input, name nodes of this graph
        let clock_input = line
            .clock
            .as_ref()
            .and_then(|c| c.input.as_ref())
            .map(|input| (input.directive, Some(input.node.clone())));
        let connects = children(&line.directive, Some("connect"))
            .into_iter()
            .map(|connect| {
                let source = arg_texts(&connect);
                let node = source
                    .first()
                    .and_then(|s| parse_port_ref(s).ok())
                    .and_then(|r| r.node);
                (connect, node)
            });
        for (connect, node) in connects.chain(clock_input) {
            if let Some(node) = node {
                if !readable.contains(node.as_str()) {
                    let names: Vec<&str> = readable.iter().copied().collect();
                    let names = if names.is_empty() {
                        "none".to_string()
                    } else {
                        names.join(", ")
                    };
                    problems.add(
                        &connect,
                        &format!(
                            "graph {name}: '{node}' is not a node or input of this graph; a node \
                             type's graph connects only its own nodes and inputs ({names})"
                        ),
                        "rasl/graph-type-scope",
                    );
                }
            }
        }
    }

    let pointer = |problems: &mut Problems<'t>,
                   line: &Directive<'t>,
                   kind: &str,
                   form: &str,
                   value: &str,
                   pattern: &Regex|
     -> Option<(String, Option<String>)> {
        let Some(caps) = pattern.captures(value) else {
            let shown = form.splitn(3, ' ').nth(2).unwrap_or(form);
            problems.add(
                line,
                &format!("graph {name}: {kind} '{value}' is not '{shown}'"),
                "rasl/graph-type-line",
            );
            return None;
        };
        let node = caps["node"].to_string();
        if !local.contains(node.as_str()) {
            problems.add(
                line,
                &format!("graph {name}: '{node}' is not a node of this graph"),
                "rasl/graph-type-line",
            );
            return None;
        }
        let second = caps
            .name("key")
            .or_else(|| caps.name("port"))
            .map(|m| m.as_str().to_string());
        Some((node, second))
    };

    let mut params = Vec::new();
    let mut outputs = Vec::new();
    let mut param_names: Vec<String> = Vec::new();
    let mut output_names: Vec<String> = Vec::new();
    for line in &lines {
        if line.name() == "param" {
            let values = arg_texts(line);
            if values.first().map(String::as_str) == Some(CLOCK) {
                problems.add(
                    line,
                    &format!(
                        "graph {name}: 'clock' is not a setting name: a node of the type sets its \
                         graph's clock with a 'clock {{ rate <r>; }}' block"
                    ),
                    "rasl/graph-type-line",
                );
                continue;
            }
            if values.len() < 2 || line.block().is_some() {
                problems.add(
                    line,
                    &format!(
                        "graph {name}: param takes a setting and one or more targets, like \
                         'param <setting> <node>.<key> [<node>.<key> ...]'"
                    ),
                    "rasl/graph-type-line",
                );
                continue;
            }
            let mut targets: Vec<ParamTarget> = Vec::new();
            let mut ok = true;
            for value in &values[1..] {
                let Some((node, key)) = pointer(
                    problems,
                    line,
                    "param",
                    "param <setting> <node>.<key>",
                    value,
                    &PARAM_TARGET,
                ) else {
                    ok = false;
                    break;
                };
                let found = ParamTarget {
                    node,
                    key: key.unwrap_or_default(),
                };
                if targets.contains(&found) {
                    problems.add(
                        line,
                        &format!("graph {name}: param '{}' gives '{value}' twice", values[0]),
                        "rasl/graph-type-line",
                    );
                    ok = false;
                    break;
                }
                targets.push(found);
            }
            if ok && unique(problems, line, "param", &mut param_names) {
                params.push(ParamLine {
                    name: values[0].clone(),
                    targets,
                    directive: *line,
                });
            }
        } else if line.name() == "output" {
            let form = "output <port> <node>[.<port>]";
            let values = arg_texts(line);
            if values.len() != 2 || line.block().is_some() {
                problems.add(
                    line,
                    &format!("graph {name}: output takes two values, like '{form}'"),
                    "rasl/graph-type-line",
                );
                continue;
            }
            if values[1].contains('[') {
                problems.add(
                    line,
                    &format!("graph {name}: an output port takes no slice, like '{form}'"),
                    "rasl/graph-type-line",
                );
                continue;
            }
            let Some((node, port)) =
                pointer(problems, line, "output", form, &values[1], &OUTPUT_TARGET)
            else {
                continue;
            };
            if unique(problems, line, "output", &mut output_names) {
                outputs.push(OutputLine {
                    name: values[0].clone(),
                    node,
                    port,
                    directive: *line,
                });
            }
        }
    }
    GraphType {
        name: name.to_string(),
        directive,
        nodes,
        params,
        inputs,
        outputs,
        clock,
    }
}

fn check_types_inside_types(types: &[GraphType<'_>], problems: &mut Problems<'_>) {
    let index = TypeIndex::new(types);
    for graph_type in types {
        for param in &graph_type.params {
            for target in &param.targets {
                let used = graph_type
                    .node(&target.node)
                    .and_then(|inner| index.get(&inner.type_name));
                if let Some(used) = used {
                    if used.params.iter().all(|p| p.name != target.key) {
                        let settings: Vec<&str> =
                            used.params.iter().map(|p| p.name.as_str()).collect();
                        let settings = if settings.is_empty() {
                            "none".to_string()
                        } else {
                            settings.join(", ")
                        };
                        problems.add(
                            &param.directive,
                            &format!(
                                "graph {}: '{}' is a {}, which has no setting '{}' (its settings: {settings})",
                                graph_type.name, target.node, used.name, target.key
                            ),
                            "rasl/graph-type-line",
                        );
                    }
                }
            }
        }
        for output in &graph_type.outputs {
            let Some(used) = graph_type
                .node(&output.node)
                .and_then(|inner| index.get(&inner.type_name))
            else {
                continue;
            };
            let port = output
                .port
                .clone()
                .or_else(|| used.outputs.first().map(|o| o.name.clone()));
            if used.outputs.iter().all(|o| Some(&o.name) != port.as_ref()) {
                let ports: Vec<&str> = used.outputs.iter().map(|o| o.name.as_str()).collect();
                let ports = if ports.is_empty() {
                    "none".to_string()
                } else {
                    ports.join(", ")
                };
                problems.add(
                    &output.directive,
                    &format!(
                        "graph {}: '{}' is a {}, which has no output port '{}' (its outputs: {ports})",
                        graph_type.name,
                        output.node,
                        used.name,
                        port.unwrap_or_default()
                    ),
                    "rasl/graph-type-line",
                );
            }
        }
    }
}

/// Each cycle of types using each other, reported once on the line of its earliest-read type,
/// as `rasl/graph-type-cycle`. A depth-first walk in reading order, with an explicit stack:
/// linear in the type lines, at any depth.
fn check_cycles(types: &[GraphType<'_>], problems: &mut Problems<'_>) {
    let order: HashMap<&str, usize> = types
        .iter()
        .enumerate()
        .map(|(i, t)| (t.name.as_str(), i))
        .collect();
    // Each type's uses of other types: the types it uses, by their index in reading order
    let uses: Vec<Vec<usize>> = types
        .iter()
        .map(|t| {
            t.nodes
                .iter()
                .filter_map(|line| order.get(line.type_name.as_str()).copied())
                .collect()
        })
        .collect();
    let mut done = vec![false; types.len()];
    let mut reported = vec![false; types.len()];
    // The walk's path from its root, each type with the next of its uses to follow, and
    // where each type on the path sits in it
    let mut path: Vec<(usize, usize)> = Vec::new();
    let mut on_path: HashMap<usize, usize> = HashMap::new();

    for root in 0..types.len() {
        if done[root] {
            continue;
        }
        path.push((root, 0));
        on_path.insert(root, 0);
        while let Some((current, next)) = path.last_mut() {
            let current = *current;
            let Some(&used) = uses[current].get(*next) else {
                path.pop();
                on_path.remove(&current);
                done[current] = true;
                continue;
            };
            *next += 1;
            if let Some(&at) = on_path.get(&used) {
                let cycle: Vec<usize> = path[at..].iter().map(|(t, _)| *t).collect();
                report_cycle(&cycle, types, &mut reported, problems);
            } else if !done[used] {
                on_path.insert(used, path.len());
                path.push((used, 0));
            }
        }
    }
}

/// Report the cycle `cycle` (type indexes, in the order the walk met them) from its
/// earliest-read type, unless a type in it is in a cycle already reported.
fn report_cycle(
    cycle: &[usize],
    types: &[GraphType<'_>],
    reported: &mut [bool],
    problems: &mut Problems<'_>,
) {
    if cycle.iter().any(|&t| reported[t]) {
        return;
    }
    let start = (0..cycle.len())
        .min_by_key(|&i| cycle[i])
        .expect("a cycle has a type");
    let cycle: Vec<usize> = cycle[start..]
        .iter()
        .chain(&cycle[..start])
        .copied()
        .collect();
    for &t in &cycle {
        reported[t] = true;
    }
    let first = &types[cycle[0]];
    let chain: Vec<&str> = cycle
        .iter()
        .chain(std::iter::once(&cycle[0]))
        .map(|&t| types[t].name.as_str())
        .collect();
    problems.add(
        &first.directive,
        &format!("graph {} uses itself: {}", first.name, chain.join(" -> ")),
        "rasl/graph-type-cycle",
    );
}
