//! `connect` directives: parsing them, and resolving them to edges. A port of Python's
//! `rasl.config.connect`.
//!
//! The grammar of a port reference ([`PortRef`], [`parse_port_ref`]) is
//! [`crate::structure`]'s. A line's names become plan ids through its scope
//! ([`ConnectScope`], made by [`crate::expand`]), so connecting never learns about graph types.

use rasl_graph::{InputPortSpec, Node, OutputPortSpec, PortSpecs, Slice};

use crate::document::{arg_texts, children};
use crate::expand::ConnectScope;
use crate::py::repr_list;
use crate::structure::{parse_port_ref, PortRef};
use crate::tree::Directive;
use rasl_graph::errors::{ConnectError, ConnectProblem, Endpoint, ErrorClass};

/// An end at a node, a port when known, and rows.
pub(crate) fn end(node: &str, port: Option<String>, slice: Option<Slice>) -> Endpoint {
    Endpoint {
        node: node.to_string(),
        port,
        slice,
    }
}

/// An end that names a node only.
pub(crate) fn node_end(node: &str) -> Endpoint {
    end(node, None, None)
}

/// An end not known yet (Python's `Endpoint("")`).
pub(crate) fn no_end() -> Endpoint {
    node_end("")
}

/// A `connect` line before it is resolved (Python's `ConnectionDescriptor`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ConnectionDescriptor {
    /// The source as written (`upstream`, `upstream.port`, `upstream[0:100]`).
    pub source: String,
    /// The target as written (`pixels`, `pixels[0:]`), or `None` for the default.
    pub target: Option<String>,
    /// How many times to repeat the connection.
    pub repeat: usize,
    /// Repeat the upstream payload until it has at least this many elements.
    pub repeat_until: Option<usize>,
}

/// A `connect` line that does not read (Python's `ValueError` from `parse_connect_directive`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ConnectSyntaxError(pub String);

fn python_int(text: &str) -> Result<i64, ConnectSyntaxError> {
    text.trim().replace('_', "").parse::<i64>().map_err(|_| {
        ConnectSyntaxError(format!(
            "invalid literal for int() with base 10: {}",
            crate::py::repr(text)
        ))
    })
}

/// A `connect` directive as a [`ConnectionDescriptor`]. A slice the config writes as
/// `upstream[0~100]` is the string `upstream[0:100]` here ([`crate::document::arg_text`]).
///
/// # Errors
/// [`ConnectSyntaxError`] if the directive has no values, a repeat is not a whole number,
/// `repeat_until` is negative, or both `repeat` and `repeat_until` are given.
pub fn parse_connect_directive(
    directive: &Directive<'_>,
) -> Result<ConnectionDescriptor, ConnectSyntaxError> {
    let args = arg_texts(directive);
    let Some(source) = args.first() else {
        return Err(ConnectSyntaxError(
            "connect requires at least one argument".into(),
        ));
    };
    let mut repeat: i64 = 1;
    if let Some(found) = children(directive, Some("repeat")).first() {
        if let Some(text) = arg_texts(found).first() {
            repeat = python_int(text)?;
        }
    }
    let mut repeat_until = None;
    if let Some(found) = children(directive, Some("repeat_until")).first() {
        if let Some(text) = arg_texts(found).first() {
            let value = python_int(text)?;
            if value < 0 {
                return Err(ConnectSyntaxError(format!(
                    "repeat_until must be non-negative, got {value}"
                )));
            }
            repeat_until = Some(value as usize);
        }
    }
    if repeat_until.is_some() && repeat > 1 {
        return Err(ConnectSyntaxError(
            "connect cannot specify both repeat and repeat_until".into(),
        ));
    }
    Ok(ConnectionDescriptor {
        source: source.clone(),
        target: args.get(1).cloned(),
        // A repeat below 1 makes no edge, as Python's range(repeat) does.
        repeat: repeat.max(0) as usize,
        repeat_until,
    })
}

/// The graph being assembled, as connecting needs it: the nodes added so far, and a way to
/// add an edge. The graph builder of `rasl_graph` (stream S4) implements it.
pub trait Assembly {
    /// The node with plan id `id`.
    fn node(&self, id: &str) -> Option<&dyn Node>;

    /// Add an edge (Python's `GraphBuilder.connect`).
    ///
    /// # Errors
    /// The graph's [`ConnectError`] when it refuses the edge.
    #[allow(clippy::too_many_arguments)]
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
    ) -> Result<(), ConnectError>;
}

/// The default port of a group, as Python's `PortGroup.get_default` picks it: the one named
/// default, else the sole port.
fn default_port<S>(ports: &PortSpecs<S>) -> Result<(&str, &S), String> {
    if let Some(found) = ports.get_default() {
        return Ok(found);
    }
    match ports.len() {
        0 => Err("Empty port group has no default".into()),
        1 => Ok(ports.iter().next().expect("one port")),
        n => Err(format!("No default port: group has {n} ports")),
    }
}

fn bad_reference(message: String, source: Endpoint, target: Endpoint) -> ConnectError {
    ConnectError::new(
        ConnectProblem::BadReference,
        ErrorClass::Value,
        message,
        source,
        target,
    )
}

/// A port group that has no default, as Python's `ValueError` from `get_default`.
fn no_default(message: String, source: Endpoint, target: Endpoint) -> ConnectError {
    bad_reference(message, source, target)
}

fn slice_text(slice: &Slice) -> String {
    format!(
        "[{}:{}]",
        slice.start,
        slice.end.map(|e| e.to_string()).unwrap_or_default()
    )
}

/// Turn one node line's connect descriptors into edges of the graph, once every node is added.
///
/// Port names left out are the node's default ports, and each descriptor becomes one edge,
/// repeated or not. `scope` turns the names the lines write into plan ids.
///
/// # Errors
/// The [`ConnectError`] of the first descriptor that does not resolve, or that the graph refuses.
pub fn resolve_connections(
    builder: &mut dyn Assembly,
    descriptors: &[ConnectionDescriptor],
    scope: &dyn ConnectScope,
) -> Result<(), ConnectError> {
    for desc in descriptors {
        let mut written_port = None;
        let mut target_slice_base = None;
        if let Some(target) = desc.target.as_deref().filter(|t| !t.is_empty()) {
            let target_ref = parse_port_ref(target)
                .map_err(|e| bad_reference(e.to_string(), no_end(), no_end()))?;
            // A target writes a port name, which reads as a node name
            written_port = target_ref.node;
            target_slice_base = target_ref.slice;
        }
        let (target_node_id, resolved_port) = scope.target(written_port.as_deref())?;
        let Some(target_node) = builder.node(&target_node_id) else {
            return Err(ConnectError::new(
                ConnectProblem::UnknownNode,
                ErrorClass::Key,
                format!("Unknown target node '{target_node_id}'"),
                no_end(),
                node_end(&target_node_id),
            ));
        };
        let target_inputs: &PortSpecs<InputPortSpec> = target_node.inputs();
        let target_end = node_end(&target_node_id);

        let source_ref = parse_port_ref(&desc.source).map_err(|e| {
            bad_reference(e.to_string(), node_end(&desc.source), target_end.clone())
        })?;
        if source_ref.node.as_deref().is_none_or(str::is_empty) {
            return Err(bad_reference(
                format!("Source must specify a node: {}", desc.source),
                node_end(&desc.source),
                target_end,
            ));
        }
        let PortRef {
            node: source_node_id,
            port: source_port,
            slice: source_slice,
        } = scope.source(&source_ref)?;
        let source_node_id = source_node_id.expect("a scope keeps the node set");
        let Some(source_node) = builder.node(&source_node_id) else {
            return Err(ConnectError::new(
                ConnectProblem::UnknownNode,
                ErrorClass::Key,
                format!("Unknown source node '{source_node_id}'"),
                end(&source_node_id, source_port, source_slice),
                target_end,
            ));
        };
        let source_outputs: &PortSpecs<OutputPortSpec> = source_node.outputs();
        let source_port = match source_port {
            Some(port) => port,
            None => default_port(source_outputs)
                .map_err(|m| {
                    no_default(
                        m,
                        end(&source_node_id, None, source_slice),
                        target_end.clone(),
                    )
                })?
                .0
                .to_string(),
        };
        let source_end = end(&source_node_id, Some(source_port.clone()), source_slice);
        let Some(source_spec) = source_outputs.get(&source_port) else {
            return Err(ConnectError::new(
                ConnectProblem::UnknownPort,
                ErrorClass::Value,
                format!(
                    "Node '{source_node_id}' has no output port '{source_port}'. Available: {}",
                    python_tuple(source_outputs.names())
                ),
                source_end,
                target_end,
            ));
        };
        let count = source_spec.count.fixed_count();
        let target_port = match resolved_port {
            Some(port) => port,
            None => default_port(target_inputs)
                .map_err(|m| no_default(m, source_end.clone(), target_end.clone()))?
                .0
                .to_string(),
        };

        // A repeat with no slices on either side repeats the whole upstream frame; the
        // runtime expands the payload from its shape.
        if (desc.repeat > 1 || desc.repeat_until.is_some())
            && source_slice.is_none()
            && target_slice_base.is_none()
        {
            builder.connect(
                &source_node_id,
                &source_port,
                &target_node_id,
                &target_port,
                None,
                None,
                desc.repeat,
                desc.repeat_until,
            )?;
            continue;
        }

        let target_end = end(
            &target_node_id,
            Some(target_port.clone()),
            target_slice_base,
        );
        if desc.repeat_until.is_some() {
            return Err(bad_reference(
                "repeat_until is only supported for implicit repeat connections \
                 (no source or target slicing)"
                    .into(),
                source_end,
                target_end,
            ));
        }

        let mut source_slice = source_slice;
        if let (Some(slice), Some(count)) = (source_slice, count) {
            if slice.start >= count {
                return Err(ConnectError::new(
                    ConnectProblem::SliceRange,
                    ErrorClass::Value,
                    format!(
                        "Slice {} is out of range for port {source_node_id}.{source_port}, which has {count} elements",
                        slice_text(&slice)
                    ),
                    source_end,
                    target_end,
                ));
            }
        }
        if desc.repeat > 1 && target_slice_base.is_none_or(|s| s.end.is_none()) {
            // An open target slice only says where the copies start
            builder.connect(
                &source_node_id,
                &source_port,
                &target_node_id,
                &target_port,
                source_slice,
                target_slice_base,
                desc.repeat,
                None,
            )?;
            continue;
        }

        let slice_length = match (source_slice, count) {
            (
                Some(Slice {
                    start,
                    end: Some(end),
                }),
                _,
            ) => Some(end - start),
            (_, Some(count)) => {
                // No end: the slice (or the whole port) runs to the port's last element,
                // keeping its start
                let start = source_slice.map_or(0, |s| s.start);
                if desc.repeat > 1 {
                    source_slice = Some(Slice {
                        start,
                        end: Some(count),
                    });
                }
                Some(count - start)
            }
            _ => None,
        };
        if desc.repeat > 1 && slice_length.is_none() {
            return Err(bad_reference(
                format!(
                    "repeat {} needs the length of {}: give the source a slice with an end, or \
                     connect a port with a fixed count",
                    desc.repeat, desc.source
                ),
                source_end,
                target_end,
            ));
        }
        if desc.repeat == 0 {
            continue;
        }
        // One edge however many copies: they lie back to back from the target slice's start,
        // so its end is the last copy's. The end as written does not bound them (what it
        // should mean is open: rasl-awz)
        let target_slice = match (target_slice_base, slice_length) {
            (Some(base), Some(length)) if desc.repeat > 1 => {
                let Some(end) = length
                    .checked_mul(desc.repeat)
                    .and_then(|rows| rows.checked_add(base.start))
                else {
                    return Err(bad_reference(
                        format!("repeat {} is too large", desc.repeat),
                        source_end,
                        target_end,
                    ));
                };
                Some(Slice {
                    start: base.start,
                    end: Some(end),
                })
            }
            (base, _) => base,
        };
        builder.connect(
            &source_node_id,
            &source_port,
            &target_node_id,
            &target_port,
            source_slice,
            target_slice,
            desc.repeat,
            None,
        )?;
    }
    Ok(())
}

/// Python's `repr` of a tuple of str: `('a', 'b')`, `('a',)`, `()`.
fn python_tuple<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names: Vec<&str> = names.collect();
    if names.len() == 1 {
        format!("({},)", crate::py::repr(names[0]))
    } else {
        let list = repr_list(names);
        format!("({})", &list[1..list.len() - 1])
    }
}
