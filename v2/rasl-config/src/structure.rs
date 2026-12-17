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
//! - A `clock <id> { rate <r>; ... }` block names a show clock and holds the `node` and nested
//!   `clock` lines that run on it ([`ClockLine`]). Clocks and nodes share one namespace; a
//!   connect line inside a clock block names nodes as it would one level up.
//! - The types are checked once each: their place, their lines, the names a `connect` line in
//!   them may use, that no type uses itself, and that no type has a registered node type's name.
//!
//! It also holds the grammar of the names a graph line writes ([`ID_PATTERN`], [`PortRef`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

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

/// The keyword of a show clock's block.
pub const CLOCK: &str = "clock";

/// What a clock block may hold; anything else is `rasl/unknown-directive`.
pub const CLOCK_DIRECTIVES: &[&str] = &["rate", "connect", "node", CLOCK];

/// A name a graph line writes (a node id, a port): letters, digits and `_`, not first a digit.
pub const ID_PATTERN: &str = r"[A-Za-z_][A-Za-z0-9_]*";

/// What joins a node's id and an inner node's id in a path id (`left/smooth`): never in a
/// written id.
pub const PATH_SEPARATOR: &str = "/";

/// The lines in a node's block that describe routing, not the node's settings.
pub const ROUTING_KEYWORDS: &[&str] = &["connect", "edge"];

/// The lines in a node's block that are not its settings: routing, and a nested graph's
/// `clock` settings block. The one list [`written_settings`] and a nested graph's settings
/// skip (from the graph-owned clocks' first slice).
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
        r"\A(?P<node>{ID_PATTERN})(?:\.(?P<port>{ID_PATTERN}))?\z"
    ))
    .expect("valid")
});

static PORT_REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\A(?P<node>{ID_PATTERN})?(?:\[(?P<s1s>[0-9]*):?(?P<s1e>[0-9]*)\])?(?:\.(?P<port>{ID_PATTERN}))?(?:\[(?P<s2s>[0-9]*):?(?P<s2e>[0-9]*)\])?\z"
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
    /// The `clock` wrapper block it is written in (that clock's id in the same graph);
    /// `None` when it runs on its graph's own clock. Deleted with the wrapper block by the
    /// graph-owned clocks' first slice.
    pub in_clock_block: Option<String>,
    /// Its `clock { rate <r>; connect <node>[.<port>]; }` settings block: on a node of a
    /// graph type (a nested graph), that graph's clock; refused on any other node
    /// (`rasl/clock-place`). Read by the graph-owned clocks' first slice; `None` until then.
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

/// One `clock <id> { rate <r>; ... }` block of a graph: a show clock.
#[derive(Debug, Clone, PartialEq)]
pub struct ClockLine<'t> {
    /// The clock's id as written (unique in its graph, among nodes and clocks).
    pub id: String,
    /// The clock block it is written in (id); `None` for its graph's own clock.
    pub parent: Option<String>,
    /// Its `rate` line: show seconds per second of its parent, 0 or more, finite; 1 when it
    /// has none.
    pub rate: f64,
    /// Its `connect <node>[.<port>];` line, if its rate follows a node's output live.
    pub input: Option<ClockSource<'t>>,
    /// The `clock` directive.
    pub directive: Directive<'t>,
}

/// A clock's live rate input: `connect <node>[.<port>];` in its block. The first value of
/// that output, read each tick, is the clock's rate relative to its parent from the next
/// tick on (time model T7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockSource<'t> {
    /// The node, as written in the clock's graph.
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
    /// Its graph's clock blocks, parents before the clocks they hold.
    pub clocks: Vec<ClockLine<'t>>,
    /// Its body's `clock { rate <r>; }` block: the default rate of every node of the type.
    /// Read by the graph-owned clocks' first slice; `None` until then.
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
    /// Every clock block of the running graph, parents before the clocks they hold.
    pub clocks: Vec<ClockLine<'t>>,
    /// The running graph's `clock { rate <r>; }` block (the show's clock), from whichever
    /// running graph block writes it; a second is `rasl/duplicate-clock`. Read by the
    /// graph-owned clocks' first slice; `None` until then.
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
    pub fn used_by(&self, name: &str) -> Vec<String> {
        let mut holds: HashMap<String, bool> = HashMap::new();
        fn reaches(
            types: &[GraphType<'_>],
            type_name: &str,
            name: &str,
            holds: &mut HashMap<String, bool>,
        ) -> bool {
            if type_name == name {
                return true;
            }
            let Some(graph_type) = find_type(types, type_name) else {
                return false;
            };
            if let Some(&known) = holds.get(type_name) {
                return known;
            }
            holds.insert(type_name.to_string(), false);
            let found = graph_type
                .nodes
                .iter()
                .any(|line| reaches(types, &line.type_name, name, holds));
            holds.insert(type_name.to_string(), found);
            found
        }
        self.nodes
            .iter()
            .filter(|line| reaches(&self.types, &line.type_name, name, &mut holds))
            .map(|line| line.id.clone())
            .collect()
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
/// `graph` block, directly or inside its clock blocks.
pub fn in_running_graph(directive: &Directive<'_>) -> bool {
    if directive.name() != "node" {
        return false;
    }
    let mut parent = directive.parent();
    while let Some(p) = parent {
        if p.name() != CLOCK {
            return is_running_block(&p);
        }
        parent = p.parent();
    }
    false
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
            if let Some((_, earlier)) = named.iter().find(|(n, _)| *n == name) {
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
    let (nodes, clocks) = read_nodes(
        &running,
        RUNNING_GRAPH_DIRECTIVES,
        "a graph block: it holds only 'node' and 'clock' lines",
        tree,
        &mut problems,
    );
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
        clocks,
        clock: None,
    })
}

/// The registered node type `name` names (an alias included), or `None`: a name a graph type
/// may not have.
pub fn built_in_type(name: &str) -> Option<&'static NodeType> {
    get_node_type(name)
}

/// The settings a node line gives itself: its block's setting lines (not `connect`, nor the
/// `type` line of `node <id> { type <Type>; }`) and, for a registered type, what the values
/// after its id give (its positional reader; values it refuses give none).
pub fn written_settings(line: &NodeLine<'_>) -> BTreeSet<String> {
    let directive = line.directive;
    let mut keys: BTreeSet<String> = children(&directive, None)
        .iter()
        .filter(|child| {
            !ROUTING_KEYWORDS.contains(&child.name())
                && !(child.name() == "type" && directive.values().len() == 1)
        })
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
    fn of(
        name: &str,
        types: &[GraphType<'_>],
        found: &mut HashMap<String, BTreeSet<String>>,
    ) -> BTreeSet<String> {
        if let Some(known) = found.get(name) {
            return known.clone();
        }
        let result = match find_type(types, name) {
            None => get_node_type(name)
                .map(registered_required)
                .unwrap_or_default(),
            Some(graph_type) => graph_type
                .params
                .iter()
                .filter(|param| {
                    param.targets.iter().any(|target| {
                        graph_type.node(&target.node).is_some_and(|inner| {
                            of(&inner.type_name, types, found).contains(&target.key)
                                && !written_settings(inner).contains(&target.key)
                        })
                    })
                })
                .map(|param| param.name.clone())
                .collect(),
        };
        found.insert(name.to_string(), result.clone());
        result
    }
    of(type_name, types, &mut HashMap::new())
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

/// A graph's `node` lines and clock blocks, at any depth of clock blocks.
fn read_nodes<'t>(
    directives: &[Directive<'t>],
    allowed: &[&str],
    place: &str,
    tree: &'t Rendered,
    problems: &mut Problems<'t>,
) -> (Vec<NodeLine<'t>>, Vec<ClockLine<'t>>) {
    let mut nodes: Vec<NodeLine<'t>> = Vec::new();
    let mut clocks: Vec<ClockLine<'t>> = Vec::new();
    read_lines(
        directives,
        allowed,
        place,
        None,
        tree,
        problems,
        &mut nodes,
        &mut clocks,
    );
    (nodes, clocks)
}

#[allow(clippy::too_many_arguments)]
fn read_lines<'t>(
    directives: &[Directive<'t>],
    allowed: &[&str],
    place: &str,
    clock: Option<&str>,
    tree: &'t Rendered,
    problems: &mut Problems<'t>,
    nodes: &mut Vec<NodeLine<'t>>,
    clocks: &mut Vec<ClockLine<'t>>,
) {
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
        if directive.name() == CLOCK {
            read_clock(directive, clock, tree, problems, nodes, clocks);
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
        if let Some(earlier) = written_at(nodes, clocks, &node_id) {
            let message = format!("Node id '{node_id}' is also written at {earlier}");
            problems.add(&directive, &message, "rasl/duplicate-id");
            continue;
        }
        nodes.push(NodeLine {
            id: node_id,
            type_name,
            directive,
            in_clock_block: clock.map(String::from),
            clock: None,
        });
    }
}

/// Where a node or clock with id `id` is already written in this graph.
fn written_at(nodes: &[NodeLine<'_>], clocks: &[ClockLine<'_>], id: &str) -> Option<String> {
    nodes
        .iter()
        .find(|line| line.id == id)
        .map(|line| place_text(&line.directive))
        .or_else(|| {
            clocks
                .iter()
                .find(|line| line.id == id)
                .map(|line| place_text(&line.directive))
        })
}

/// One `clock <id> { ... }` block, written inside the clock `parent` (or its graph's own
/// clock), and the lines it holds.
fn read_clock<'t>(
    directive: Directive<'t>,
    parent: Option<&str>,
    tree: &'t Rendered,
    problems: &mut Problems<'t>,
    nodes: &mut Vec<NodeLine<'t>>,
    clocks: &mut Vec<ClockLine<'t>>,
) {
    let args = arg_texts(&directive);
    if directive.block().is_none() || args.len() != 1 {
        problems.add(
            &directive,
            "A 'clock' line takes one id and a block: 'clock <id> { rate <r>; node ...; }'",
            "rasl/clock-syntax",
        );
        return;
    }
    let id = args[0].clone();
    if !WRITTEN_ID.is_match(&id) {
        problems.add(
            &directive,
            &format!("Clock id '{id}' is not a name: letters, digits and '_', not first a digit"),
            "rasl/clock-syntax",
        );
        return;
    }
    if let Some(earlier) = written_at(nodes, clocks, &id) {
        let message = format!("Clock id '{id}' is also written at {earlier}");
        problems.add(&directive, &message, "rasl/duplicate-id");
        return;
    }
    let lines = children(&directive, None);
    let mut rate = 1.0;
    let rates: Vec<&Directive<'t>> = lines.iter().filter(|l| l.name() == "rate").collect();
    for (index, line) in rates.iter().enumerate() {
        if index > 0 {
            problems.add(
                *line,
                &format!("clock {id}: 'rate' is given twice"),
                "rasl/clock-syntax",
            );
            continue;
        }
        let values = line.values();
        let read = match values {
            [value] if value.kind == crate::tree::ValueKind::Word => value.text.parse::<f64>().ok(),
            _ => None,
        };
        match read {
            Some(r) if r.is_finite() && r >= 0.0 => rate = r,
            _ => problems.add(
                *line,
                &format!(
                    "clock {id}: 'rate' takes one number, 0 or more (show seconds per second of \
                     the clock it runs in); a negative rate is not supported"
                ),
                "rasl/clock-rate",
            ),
        }
    }
    let mut input = None;
    for (index, line) in lines.iter().filter(|l| l.name() == "connect").enumerate() {
        let source = match arg_texts(line).as_slice() {
            [one] if index == 0 => parse_port_ref(one).ok().filter(|r| r.slice.is_none()),
            _ => None,
        };
        match source.and_then(|r| r.node.map(|node| (node, r.port))) {
            Some((node, port)) => {
                input = Some(ClockSource {
                    node,
                    port,
                    directive: *line,
                });
            }
            None => problems.add(
                line,
                &format!(
                    "clock {id}: a clock takes one live rate input, 'connect <node>[.<port>];' \
                     with no slice"
                ),
                "rasl/clock-input",
            ),
        }
    }
    let first = clocks.len();
    clocks.push(ClockLine {
        id: id.clone(),
        parent: parent.map(String::from),
        rate,
        input,
        directive,
    });
    let body: Vec<Directive<'t>> = lines
        .into_iter()
        .filter(|l| l.name() != "rate" && l.name() != "connect")
        .collect();
    read_lines(
        &body,
        CLOCK_DIRECTIVES,
        &format!("clock {id}: it holds only 'rate', 'node' and 'clock' lines"),
        Some(&id),
        tree,
        problems,
        nodes,
        clocks,
    );
    let holds_clocks = clocks[first + 1..]
        .iter()
        .any(|c| c.parent.as_deref() == Some(id.as_str()));
    if clocks[first].input.is_some() && holds_clocks {
        problems.add(
            &directive,
            &format!(
                "clock {id} follows a live rate input, so it cannot hold other clocks: its time is \
                 integrated tick by tick"
            ),
            "rasl/clock-input",
        );
    }
}

fn read_type<'t>(
    name: &str,
    directive: Directive<'t>,
    tree: &'t Rendered,
    problems: &mut Problems<'t>,
) -> GraphType<'t> {
    let lines = children(&directive, None);
    let (nodes, clocks) = read_nodes(
        &lines,
        TYPE_GRAPH_DIRECTIVES,
        &format!(
            "graph {name}: a node type's graph holds only 'node', 'clock', 'param', 'input' and \
             'output' lines"
        ),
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
        for connect in children(&line.directive, Some("connect")) {
            let source = arg_texts(&connect);
            let reference = source.first().and_then(|s| parse_port_ref(s).ok());
            if let Some(node) = reference.and_then(|r| r.node) {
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
        clocks,
        clock: None,
    }
}

fn check_types_inside_types(types: &[GraphType<'_>], problems: &mut Problems<'_>) {
    for graph_type in types {
        for param in &graph_type.params {
            for target in &param.targets {
                let used = graph_type
                    .node(&target.node)
                    .and_then(|inner| find_type(types, &inner.type_name));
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
                .and_then(|inner| find_type(types, &inner.type_name))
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

fn check_cycles(types: &[GraphType<'_>], problems: &mut Problems<'_>) {
    let names: Vec<&str> = types.iter().map(|t| t.name.as_str()).collect();
    let order: BTreeMap<&str, usize> = names.iter().enumerate().map(|(i, n)| (*n, i)).collect();
    let uses: BTreeMap<&str, Vec<&str>> = types
        .iter()
        .map(|t| {
            (
                t.name.as_str(),
                t.nodes
                    .iter()
                    .map(|line| line.type_name.as_str())
                    .filter(|ty| order.contains_key(ty))
                    .collect(),
            )
        })
        .collect();
    let mut done: HashSet<&str> = HashSet::new();
    let mut reported: HashSet<&str> = HashSet::new();

    #[allow(clippy::too_many_arguments)]
    fn visit<'a>(
        name: &'a str,
        path: &mut Vec<&'a str>,
        uses: &BTreeMap<&'a str, Vec<&'a str>>,
        order: &BTreeMap<&'a str, usize>,
        done: &mut HashSet<&'a str>,
        reported: &mut HashSet<&'a str>,
        types: &[GraphType<'_>],
        problems: &mut Problems<'_>,
    ) {
        if let Some(at) = path.iter().position(|p| *p == name) {
            let cycle = &path[at..];
            let start = (0..cycle.len())
                .min_by_key(|&i| order[cycle[i]])
                .expect("a cycle has a type");
            let cycle: Vec<&str> = cycle[start..]
                .iter()
                .chain(&cycle[..start])
                .copied()
                .collect();
            if !cycle.iter().any(|c| reported.contains(c)) {
                reported.extend(cycle.iter().copied());
                let first = cycle[0];
                let mut chain = cycle.clone();
                chain.push(first);
                let graph_type = find_type(types, first).expect("a known type");
                problems.add(
                    &graph_type.directive,
                    &format!("graph {first} uses itself: {}", chain.join(" -> ")),
                    "rasl/graph-type-cycle",
                );
            }
            return;
        }
        if done.contains(name) {
            return;
        }
        path.push(name);
        for used in &uses[name] {
            visit(used, path, uses, order, done, reported, types, problems);
        }
        path.pop();
        done.insert(name);
    }

    for name in &names {
        visit(
            name,
            &mut Vec::new(),
            &uses,
            &order,
            &mut done,
            &mut reported,
            types,
            problems,
        );
    }
}
