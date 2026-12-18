"""The one reader of graph lines (rasl-e1a.1): which directives make the graph, and their names.

A config's graph is written in ``graph`` blocks at the top level of its files. This module
is the only one that reads them; building (``rasl.config.build``), reloading
(``rasl.config.reload``), the editor's view (``rasl.config.view``) and its edits
(``rasl.config.edit``) all take the lines from here.

- Every unnamed top-level ``graph { ... }`` block is part of the one running graph: the
  blocks run together, in reading order, and a node id used twice in them is an error
  naming both places (``rasl/duplicate-id``).
- A named ``graph Name { ... }`` at the top level defines a node type (``GraphType``): its
  ``node`` lines (the type's graph), its settings (``param`` lines), its input ports
  (``input`` lines) and its output ports (``output`` lines). A ``node Name id { ... }``
  line, in the running graph or in another type's graph, is a node of that type: an
  ordinary node, expanded at build (``rasl.config.expand``).
- Inside a running graph block only ``node`` lines are allowed, inside a type's graph only
  ``node``, ``param``, ``input`` and ``output`` lines; any other directive is an error
  placed on its line (``rasl/unknown-directive``), never dropped.
- The types are checked once each, whatever number of nodes use them: their place, their
  lines, the names a ``connect`` line in them may use, that no type uses itself, and that
  no type has the name of a registered node type (``ensure_type_names_free``).

It also holds the grammar of the names a graph line writes: what a node id may be
(``ID_PATTERN``, ``WRITTEN_ID``) and what a ``connect`` line's source or port reference may
be (``PortRef``, ``parse_port_ref``).

This module never imports knobly (only ``rasl.config.document`` does), nor the graph
builder, the plan or the runtime (import-linter contracts in ``pyproject.toml``).

Example:
    >>> lines = read_graph_lines(parse_document("graph { node Waveform wave; }"))
    >>> [(line.id, line.type) for line in lines.nodes]
    [('wave', 'Waveform')]
"""

from __future__ import annotations

import re
from collections.abc import Callable, Iterable, Mapping
from dataclasses import dataclass, field
from typing import Final

from rasl.config.document import (
    ConfigError,
    Directive,
    Rendered,
    StepKind,
    arg_texts,
    children,
    config_error,
    line_of,
)
from rasl.graph.node import ensure_nodes_loaded, get_node_class, get_node_registry
from rasl.graph.slices import Slice

GRAPH: Final = "graph"
"""The keyword of a graph block: unnamed, the running graph; named, a node type."""

CLOCK: Final[str] = "clock"
"""The keyword of a clock settings block, written in a graph's body or in a node's block. Only
the Rust runtime runs show clocks: Python reads the line wherever it is written so that it can
refuse it as ``rasl/clock-unsupported``, never run a config at the wrong speed."""

RUNNING_GRAPH_DIRECTIVES: Final[frozenset[str]] = frozenset({"node", CLOCK})
"""What a running graph block may hold; anything else is ``rasl/unknown-directive``."""

TYPE_GRAPH_DIRECTIVES: Final[frozenset[str]] = frozenset({"node", CLOCK, "param", "input", "output"})
"""What a type's graph (a named ``graph Name { ... }``) may hold; anything else is
``rasl/unknown-directive``."""

ID_PATTERN: Final = r"[A-Za-z_][A-Za-z0-9_]*"
"""A name a graph line writes (a node id, a port): letters, digits and ``_``, not first a
digit. The web editor keeps its own copy (``js/packages/web/src/model.ts``), kept equal
by ``tests/config/test_id_pattern.py``."""

WRITTEN_ID: Final[re.Pattern[str]] = re.compile(rf"^{ID_PATTERN}\Z")
"""What a node id a new edit writes may be: what a ``connect`` line can name. Every
pattern here ends with ``\\Z``, not ``$``, which also matches before a trailing newline."""

PATH_SEPARATOR: Final = "/"
"""What joins a node's id and an inner node's id in a path id (``left/smooth``,
``rasl.config.expand.path_id``): never in a written id."""

ROUTING_KEYWORDS: Final[frozenset[str]] = frozenset({"connect", "edge"})
"""The lines in a node's block that describe routing, not the node's settings."""

_PARAM_TARGET: Final[re.Pattern[str]] = re.compile(rf"^(?P<node>{ID_PATTERN})\.(?P<key>{ID_PATTERN})\Z")
"""What a ``param`` line points at: ``<inner node>.<setting key>``."""

_OUTPUT_TARGET: Final[re.Pattern[str]] = re.compile(rf"^(?P<node>{ID_PATTERN})(?:\.(?P<port>{ID_PATTERN}))?\Z")
"""What an ``output`` line points at: ``<inner node>`` or ``<inner node>.<output port>``."""


@dataclass(frozen=True)
class PortRef:
    """Parsed port reference from connect syntax.

    Attributes:
        node: Node name (required for source, None for target port-only).
        port: Port name, or None for default.
        slice_: Channel slice, or None for full port.
    """

    node: str | None
    port: str | None
    slice_: Slice | None


# Pattern for parsing port references: node[start:end].port or node.port[start:end]
_PORT_REF_PATTERN = re.compile(
    r"^"
    rf"(?P<node>{ID_PATTERN})?"  # Optional node name
    r"(?:\[(?P<slice1_start>\d*):?(?P<slice1_end>\d*)\])?"  # Optional [start:end] after node
    rf"(?:\.(?P<port>{ID_PATTERN}))?"  # Optional .port
    r"(?:\[(?P<slice2_start>\d*):?(?P<slice2_end>\d*)\])?"  # Optional [start:end] after port
    r"\Z"
)


def parse_port_ref(ref: str) -> PortRef:
    """Parse a port reference string.

    Syntax variations:
        node           -> PortRef(node="node", port=None, slice_=None)
        node.port      -> PortRef(node="node", port="port", slice_=None)
        node[0:100]    -> PortRef(node="node", port=None, slice_=(0,100))
        node[0:].port  -> PortRef(node="node", port="port", slice_=(0,None))
        node.port[0:]  -> PortRef(node="node", port="port", slice_=(0,None))
        port           -> PortRef(node=None, port="port", slice_=None)

    Args:
        ref: Port reference string.

    Returns:
        Parsed PortRef.

    Raises:
        ValueError: If ref doesn't match expected syntax.
    """
    if not ref:
        return PortRef(node=None, port=None, slice_=None)

    match = _PORT_REF_PATTERN.match(ref)
    if not match:
        raise ValueError(f"Invalid port reference: {ref!r}")

    node = match.group("node")
    port = match.group("port")

    # Check both slice positions (after node or after port)
    slice1_start = match.group("slice1_start")
    slice1_end = match.group("slice1_end")
    slice2_start = match.group("slice2_start")
    slice2_end = match.group("slice2_end")

    # Determine which slice is present (prefer slice after port if both somehow exist)
    slice_val: Slice | None = None

    if slice2_start is not None or slice2_end is not None:
        # Slice after port: node.port[start:end]
        start = int(slice2_start) if slice2_start else 0
        end = int(slice2_end) if slice2_end else None
        slice_val = Slice(start=start, end=end)
    elif slice1_start is not None or slice1_end is not None:
        # Slice after node: node[start:end] or node[start:end].port
        start = int(slice1_start) if slice1_start else 0
        end = int(slice1_end) if slice1_end else None
        slice_val = Slice(start=start, end=end)

    return PortRef(node=node, port=port, slice_=slice_val)


def node_id_of(directive: Directive) -> str | None:
    """The id a ``node`` directive gives its node, or None when it has no values.

    ``node <id> { type <Type>; }`` names it first; every other form
    (``node <Type> <id> ...``) names it second.
    """
    args = arg_texts(directive)
    if not args:
        return None
    return args[0] if len(args) == 1 else args[1]


def node_spec(directive: Directive, tree: Rendered) -> tuple[str, str]:
    """A ``node`` directive's type name and id.

    Two forms: ``node <Type> <id> [values...] { ... }`` and
    ``node <id> { type <Type>; ... }``. Values after the id belong to the node
    type (``BaseNodeConfig.from_positional``).

    Raises:
        ConfigError: If the directive is neither form.
    """

    def node_error(at: Directive, message: str) -> ConfigError:
        return config_error(at, message, code="rasl/node-syntax", tree=tree)

    args = arg_texts(directive)
    if not args:
        raise node_error(directive, "Node directive requires a name")

    if len(args) == 1:
        node_id = args[0]
        type_args = [arg_texts(d) for d in children(directive, "type")[:1]]
        if not type_args or not type_args[0]:
            raise node_error(directive, f"Node '{node_id}' requires 'type' directive")
        return type_args[0][0], node_id
    return args[0], args[1]


@dataclass(frozen=True)
class NodeLine:
    """One ``node`` line of the running graph, as rasl reads it.

    Attributes:
        id: The node's id as written (unique in the running graph).
        type: Its type name as written (``node_spec``).
        directive: The rendered ``node`` directive: its block holds the node's settings
            and ``connect`` lines, its origin where it is written.
    """

    id: str
    type: str
    directive: Directive


@dataclass(frozen=True)
class ParamTarget:
    """One ``<node>.<key>`` of a ``param`` line: an inner node (local id) and its setting key.

    Attributes:
        node: The inner node's id, as the type's graph writes it (local).
        key: That inner node's setting key; for an inner node of a graph type, one of
            that type's settings.
    """

    node: str
    key: str


@dataclass(frozen=True)
class ParamLine:
    """One ``param <setting> <node>.<key> [<node>.<key> ...];`` line: a setting of the type that gives its values to every target.

    A node of the type that writes ``<setting> <values>;`` gives those same values to each
    target's inner node ``<key>``, in place of the type's graph's own (``ParamValue``).

    Attributes:
        name: The setting name a node of the type writes.
        targets: The inner settings it feeds: one or more, distinct, in written order.
        directive: The ``param`` line.
    """

    name: str
    targets: tuple[ParamTarget, ...]
    directive: Directive


@dataclass(frozen=True)
class ParamValue:
    """A value a node of a graph type gives one of its inner nodes' settings.

    Attributes:
        key: The inner node's setting key (a ``param`` line's target ``<node>.<key>``); for an
            inner node that is itself of a graph type, one of its type's settings.
        directive: The setting line, on the node of the graph type, that gives the value;
            a key given by several lines accumulates like a repeated setting.
    """

    key: str
    directive: Directive


@dataclass(frozen=True)
class InputLine:
    """One ``input <port>;`` line of a type's graph: an input port with its own rows.

    The outside ``connect`` lines into the port fill it (slices and repeats included);
    the type's inner lines read it by its name.

    Attributes:
        name: The port's name on a node of the type; never an inner node's id.
        directive: The ``input`` line.
    """

    name: str
    directive: Directive


@dataclass(frozen=True)
class OutputLine:
    """One ``output <port> <inner node>[.<port>];`` line of a type's graph: an output port.

    Attributes:
        name: The port's name on a node of the type.
        node: The inner node it reads, as the type's graph writes it (local).
        port: That inner node's output port; None for its default.
        directive: The ``output`` line.
    """

    name: str
    node: str
    port: str | None
    directive: Directive


@dataclass(frozen=True)
class GraphType:
    """A node type written as a graph: a named top-level ``graph Name { ... }``.

    Attributes:
        name: The type's name, what a ``node Name id { ... }`` line writes.
        directive: The ``graph Name { ... }`` line.
        nodes: The type's graph's ``node`` lines, by local id, in reading order.
        params: Its settings (``param`` lines), in reading order.
        inputs: Its input ports (``input`` lines), in reading order; the first is the
            default one.
        outputs: Its output ports (``output`` lines), in reading order; the first is the
            default one.
    """

    name: str
    directive: Directive
    nodes: tuple[NodeLine, ...]
    params: tuple[ParamLine, ...]
    inputs: tuple[InputLine, ...]
    outputs: tuple[OutputLine, ...]

    def node(self, local_id: str) -> NodeLine | None:
        """The type's graph's node line with id ``local_id``, or None when it has none."""
        return next((line for line in self.nodes if line.id == local_id), None)


@dataclass(frozen=True)
class GraphLines:
    """The config's graph lines: the running graph's blocks and node lines, and the node
    types written as graphs.

    Made only by ``read_graph_lines``, which has checked them: every block holds only
    the lines it may, every node line has a type and an id, and no id is used twice in
    the running graph nor in one type's graph.

    Attributes:
        tree: The rendered config the lines were read from (what errors are placed in).
        blocks: Every unnamed top-level ``graph`` block, in reading order; never empty.
            A new node an edit places with no neighbour goes at the end of the first.
        nodes: Every ``node`` line of those blocks, in reading order.
        types: Every named top-level ``graph Name { ... }``, by name, in reading order.
    """

    tree: Rendered
    blocks: tuple[Directive, ...]
    nodes: tuple[NodeLine, ...]
    types: Mapping[str, GraphType]
    _by_id: dict[str, NodeLine] = field(init=False, repr=False, compare=False)

    def __post_init__(self) -> None:
        object.__setattr__(self, "_by_id", {line.id: line for line in self.nodes})

    def node(self, node_id: str) -> NodeLine | None:
        """The node line with id ``node_id``, or None when the running graph has none."""
        return self._by_id.get(node_id)

    def used_by(self, name: str) -> tuple[str, ...]:
        """The running graph's ids of the nodes of graph type ``name``, in reading order:
        nodes of that type, and nodes of a type whose graph holds one, at any depth."""
        holds: dict[str, bool] = {}

        def reaches(type_name: str) -> bool:
            if type_name == name:
                return True
            graph_type = self.types.get(type_name)
            if graph_type is None:
                return False
            if type_name not in holds:
                holds[type_name] = False  # read_graph_lines refused cycles; this only guards
                holds[type_name] = any(reaches(line.type) for line in graph_type.nodes)
            return holds[type_name]

        return tuple(line.id for line in self.nodes if reaches(line.type))


def _is_running_block(directive: Directive) -> bool:
    """True for an unnamed ``graph`` block at the top level of the config."""
    return (
        directive.name == GRAPH
        and not directive.values
        and directive.block is not None
        and directive.parent is None
    )


def in_running_graph(directive: Directive) -> bool:
    """True for a ``node`` directive written directly in an unnamed top-level ``graph`` block.

    What knobly's diff keys by node id (``rasl.config.reload``), and what the editor's
    lookups accept as a node of the running graph.
    """
    parent = directive.parent
    return directive.name == "node" and parent is not None and _is_running_block(parent)


def read_graph_lines(tree: Rendered) -> GraphLines:
    """Read the running graph's lines and the node types written as graphs.

    Every unnamed top-level ``graph`` block joins the one running graph, in reading order;
    every named one (``graph Name { ... }``) is a node type (``GraphType``).

    Raises:
        ConfigError: Every problem found, each placed on its line (one error, several
            diagnostics):

            - ``rasl/no-graph``: no unnamed top-level ``graph`` block (placed on the config);
            - ``rasl/graph-syntax``: a top-level ``graph`` line with no block, or with more
              than one value;
            - ``rasl/graph-type-place``: a named graph that is not at the top level of the
              root file or of a file included once: made by a ``@use`` of a snippet, read
              twice (its file included twice), or written inside another graph;
            - ``rasl/type-name-clash``: two named graphs with one name (placed on the
              second, its message naming the first's file and line), or a named graph
              with the name of a registered node type (``ensure_type_names_free``);
            - ``rasl/unknown-directive``: a directive a block may not hold
              (``RUNNING_GRAPH_DIRECTIVES``, ``TYPE_GRAPH_DIRECTIVES``);
            - ``rasl/clock-unsupported``: a ``clock`` block in a graph's body (the running
              graph's or a type's) or in a node's block, which only the Rust runtime runs;
            - ``rasl/graph-type-line``: a ``param``, ``input`` or ``output`` line that does
              not read (``_read_type``), or that names a setting or output port a node of
              a graph type in the type's graph does not have;
            - ``rasl/graph-type-scope``: a ``connect`` line in a type's graph whose source
              is not one of that graph's nodes or inputs;
            - ``rasl/graph-type-cycle``: a type that uses itself, directly or through
              other types (placed on the graph line of the first type in the cycle);
            - ``rasl/node-syntax``: a ``node`` line with no id or no type (``node_spec``);
            - ``rasl/node-id``: a written node id holding ``/``, which rasl keeps for
              the path ids of inner nodes;
            - ``rasl/duplicate-id``: a node id written twice in the running graph (in one
              block or two) or in one type's graph; placed on the second, its message
              naming the first's file and line.
    """
    problems: list[ConfigError] = []

    def problem(at: Rendered | Directive, message: str, code: str) -> None:
        problems.append(config_error(at, message, code=code, tree=tree))

    blocks: list[Directive] = []
    named: dict[str, Directive] = {}
    for directive in tree.block:
        if directive.name != GRAPH:
            continue
        if directive.block is None or len(directive.values) > 1:
            problem(
                directive,
                "A 'graph' line takes a block, and at most one name: 'graph { ... }' or 'graph Name { ... }'",
                "rasl/graph-syntax",
            )
        elif directive.values:
            name = directive.values[0].text
            if any(step.kind is StepKind.USE for step in directive.origin.via):
                problem(
                    directive,
                    f"graph {name} is made by a @use of a snippet; a named graph is written at the "
                    "top level of the root file or of a file included once",
                    "rasl/graph-type-place",
                )
                continue
            earlier = named.get(name)
            if earlier is not None:
                if earlier.origin.place == directive.origin.place:
                    problem(
                        directive,
                        f"graph {name} is read twice: its file "
                        f"{directive.origin.place.resolved_path} is included more than once; a "
                        "named graph is written in the root file or in a file included once",
                        "rasl/graph-type-place",
                    )
                else:
                    problem(
                        directive,
                        f"graph {name} is also written at {_place_text(earlier)}",
                        "rasl/type-name-clash",
                    )
                continue
            named[name] = directive
        else:
            blocks.append(directive)
    if not blocks:
        problem(tree, "No 'graph' block found in configuration", "rasl/no-graph")

    types = {name: _read_type(name, directive, tree, problem, problems) for name, directive in named.items()}
    nodes = _read_nodes(
        (child for block in blocks for child in children(block)),
        RUNNING_GRAPH_DIRECTIVES,
        "a graph block: it holds only 'node' and 'clock' lines",
        tree,
        problem,
        problems,
    )
    _check_types_inside_types(types, problem)
    _check_cycles(types, problem)
    try:
        ensure_type_names_free(types, tree)
    except ConfigError as error:
        problems.append(error)

    if problems:
        diagnostics = tuple(d for error in problems for d in error.diagnostics)
        raise ConfigError.from_diagnostics(diagnostics, tree.graph)
    return GraphLines(tree=tree, blocks=tuple(blocks), nodes=tuple(nodes), types=types)


def built_in_type(name: str) -> type | None:
    """The registered node class ``name`` names (an alias included), or None: a name a
    graph type may not have. Loads the node types once (``ensure_nodes_loaded``)."""
    ensure_nodes_loaded()
    return get_node_registry().get(name)


def written_settings(line: NodeLine) -> frozenset[str]:
    """The settings a node line gives itself: its block's setting lines (not ``connect``,
    nor the ``type`` line of ``node <id> { type <Type>; }``) and, for a registered type,
    what the values after its id give (``from_positional``; values it refuses give none,
    the build reports them)."""
    directive = line.directive
    keys = {
        child.name
        for child in children(directive)
        if child.name not in ROUTING_KEYWORDS and not (child.name == "type" and len(directive.values) == 1)
    }
    config = getattr(get_node_class(line.type), "Config", None)
    words = arg_texts(directive)[2:]
    if words and config is not None:
        try:
            keys.update(config.from_positional(words, [value.text for value in directive.values[2:]]))
        except ValueError:
            pass
    return frozenset(keys)


def required_settings(type_name: str, types: Mapping[str, GraphType]) -> frozenset[str]:
    """The settings a node of type ``type_name`` must write: the one home of that rule
    (rasl-e1a.13), which the build, the expansion and the editor's view all read.

    A registered type's are its Config's required fields (by the name a config writes),
    but ``id``, which rasl gives every node. A graph type's are its required ``param``
    lines: each with any target that feeds a setting its inner node's type requires
    (through a node of another graph type, that type's required setting) and that the
    inner node's own line does not give. An unknown type has none (the build reports it). ``types`` comes from
    ``read_graph_lines``, which has refused a type that uses itself.

    Each type's are worked out once per call, so the cost grows with the number of types
    and params, not with the number of paths through nested types (nesting has no cap).
    """
    found: dict[str, frozenset[str]] = {}

    def of(name: str) -> frozenset[str]:
        known = found.get(name)
        if known is None:
            known = found[name] = _required_settings(name, types, of)
        return known

    return of(type_name)


def _required_settings(
    type_name: str, types: Mapping[str, GraphType], of: Callable[[str], frozenset[str]]
) -> frozenset[str]:
    """``required_settings`` of one type, reading the types inside it through ``of``."""
    graph_type = types.get(type_name)
    if graph_type is None:
        ensure_nodes_loaded()
        fields = getattr(getattr(get_node_class(type_name), "Config", None), "model_fields", {})
        return frozenset(field.alias or name for name, field in fields.items() if field.is_required() and name != "id")
    return frozenset(
        param.name
        for param in graph_type.params
        if any(
            (inner := graph_type.node(target.node)) is not None
            and target.key in of(inner.type)
            and target.key not in written_settings(inner)
            for target in param.targets
        )
    )


def ensure_type_names_free(types: Mapping[str, GraphType], tree: Rendered) -> None:
    """Check that no node type written as a graph has the name of a registered node type.

    Every registered name counts, aliases included (``SineSource`` as well as
    ``SineSourceNode``), so a rasl upgrade that adds a node type of a graph's name fails
    the config rather than silently changing what its ``node`` lines mean. Loads the node
    types once (``ensure_nodes_loaded``).

    Raises:
        ConfigError: ``rasl/type-name-clash`` on each such graph line, its message naming
            the graph line's place and the registered class (``module.qualname``).
    """
    problems = [
        config_error(
            graph_type.directive,
            f"graph {name} (at {_place_text(graph_type.directive)}) has the name of a built-in "
            f"node type, {cls.__module__}.{cls.__qualname__}; give the graph another name",
            code="rasl/type-name-clash",
            tree=tree,
        )
        for name, graph_type in types.items()
        if (cls := built_in_type(name)) is not None
    ]
    if problems:
        diagnostics = tuple(d for error in problems for d in error.diagnostics)
        raise ConfigError.from_diagnostics(diagnostics, tree.graph)


_Problem = Callable[[Directive, str, str], None]
"""Records a problem placed on a line: (line, message, code)."""


def _place_text(directive: Directive) -> str:
    """Where a line is written, as ``<file>:<line>`` for a message."""
    return f"{directive.origin.place.resolved_path}:{line_of(directive)}"


def _read_nodes(
    directives: Iterable[Directive],
    allowed: frozenset[str],
    where: str,
    tree: Rendered,
    problem: _Problem,
    problems: list[ConfigError],
) -> list[NodeLine]:
    """The ``node`` lines among ``directives`` (one graph's lines), each id once.

    A named ``graph`` among them is ``rasl/graph-type-place``; any other directive not in
    ``allowed`` is ``rasl/unknown-directive`` (``where`` says what holds it); a directive
    in ``allowed`` other than ``node`` is skipped, for the caller to read. A written id
    holding ``/`` is ``rasl/node-id``. A ``clock`` block, among ``directives`` or in a node
    line's block, is ``rasl/clock-unsupported`` (placed on the ``clock`` line): only the Rust
    runtime runs show clocks. The node line is still read, so its ``clock`` key is reported
    only here, never as an unknown setting.
    """

    def refuse_clock(directive: Directive) -> None:
        problem(
            directive,
            "A 'clock' block (a show clock) runs only in the Rust runtime (rasl v2); the "
            "Python runtime does not run show clocks, so it cannot run this config",
            "rasl/clock-unsupported",
        )

    nodes: list[NodeLine] = []
    first: dict[str, NodeLine] = {}
    for directive in directives:
        if directive.name == GRAPH and directive.values and directive.block is not None:
            problem(
                directive,
                f"graph {directive.values[0].text} is written inside a graph; a named graph is "
                "written at the top level of the root file or of a file included once",
                "rasl/graph-type-place",
            )
            continue
        if directive.name not in allowed:
            problem(
                directive,
                f"Unknown directive '{directive.name}' in {where}",
                "rasl/unknown-directive",
            )
            continue
        if directive.name == CLOCK:
            refuse_clock(directive)
            continue
        if directive.name != "node":
            continue
        for clock in children(directive, CLOCK):
            refuse_clock(clock)
        try:
            node_type, node_id = node_spec(directive, tree)
        except ConfigError as error:
            problems.append(error)
            continue
        if PATH_SEPARATOR in node_id:
            problem(
                directive,
                f"Node id '{node_id}' holds '{PATH_SEPARATOR}': rasl names the nodes inside a node "
                f"of a graph type '<node>{PATH_SEPARATOR}<inner>', so a written id may not hold it",
                "rasl/node-id",
            )
            continue
        line = NodeLine(id=node_id, type=node_type, directive=directive)
        earlier = first.get(node_id)
        if earlier is not None:
            problem(
                directive,
                f"Node id '{node_id}' is also written at {_place_text(earlier.directive)}",
                "rasl/duplicate-id",
            )
            continue
        first[node_id] = line
        nodes.append(line)
    return nodes


def _read_type(
    name: str,
    directive: Directive,
    tree: Rendered,
    problem: _Problem,
    problems: list[ConfigError],
) -> GraphType:
    """One named ``graph Name { ... }`` as a ``GraphType``, its problems recorded.

    Checked once per type, whatever number of nodes use it: each ``param`` line is
    ``<setting> <inner node>.<key> [<inner node>.<key> ...]`` (each target once), each ``input`` line ``<port>`` (not an inner node's
    id), each ``output`` line ``<port> <inner node>[.<port>]`` (no slice), each name given
    once, each inner node one of the type's; a ``connect`` line's source is one of the
    type's nodes or inputs (``rasl/graph-type-scope``).
    """
    lines = children(directive)
    nodes = _read_nodes(
        lines,
        TYPE_GRAPH_DIRECTIVES,
        f"graph {name}: a node type's graph holds only 'node', 'clock', 'param', 'input' and "
        "'output' lines",
        tree,
        problem,
        problems,
    )
    local = {line.id for line in nodes}

    def unique(line: Directive, kind: str, names: set[str]) -> bool:
        written = arg_texts(line)[0]
        if written in names:
            problem(line, f"graph {name}: {kind} '{written}' is given twice", "rasl/graph-type-line")
            return False
        names.add(written)
        return True

    inputs: list[InputLine] = []
    input_names: set[str] = set()
    for line in lines:
        if line.name != "input":
            continue
        values = arg_texts(line)
        if len(values) != 1 or line.block is not None or not WRITTEN_ID.match(values[0]):
            problem(line, f"graph {name}: input takes one name, like 'input <port>'", "rasl/graph-type-line")
        elif values[0] in local:
            problem(
                line,
                f"graph {name}: input '{values[0]}' has the id of a node of this graph; "
                "give the input another name",
                "rasl/graph-type-line",
            )
        elif unique(line, "input", input_names):
            inputs.append(InputLine(values[0], line))

    readable = local | input_names
    for line in nodes:
        for connect in children(line.directive, "connect"):
            source = arg_texts(connect)[:1]
            try:
                ref = parse_port_ref(source[0]) if source else None
            except ValueError:
                ref = None  # the build reports a source that does not read
            if ref is not None and ref.node is not None and ref.node not in readable:
                problem(
                    connect,
                    f"graph {name}: '{ref.node}' is not a node or input of this graph; a node "
                    f"type's graph connects only its own nodes and inputs ({', '.join(sorted(readable)) or 'none'})",
                    "rasl/graph-type-scope",
                )

    def pointer(line: Directive, kind: str, form: str, value: str, pattern: re.Pattern[str]) -> re.Match[str] | None:
        match = pattern.match(value)
        if match is None:
            problem(line, f"graph {name}: {kind} '{value}' is not '{form.split(' ', 2)[2]}'", "rasl/graph-type-line")
            return None
        if match.group("node") not in local:
            problem(
                line,
                f"graph {name}: '{match.group('node')}' is not a node of this graph",
                "rasl/graph-type-line",
            )
            return None
        return match

    def param_targets(line: Directive) -> tuple[ParamTarget, ...] | None:
        values = arg_texts(line)
        if len(values) < 2 or line.block is not None:
            problem(
                line,
                f"graph {name}: param takes a setting and one or more targets, "
                "like 'param <setting> <node>.<key> [<node>.<key> ...]'",
                "rasl/graph-type-line",
            )
            return None
        targets: list[ParamTarget] = []
        for value in values[1:]:
            match = pointer(line, "param", "param <setting> <node>.<key>", value, _PARAM_TARGET)
            if match is None:
                return None
            found = ParamTarget(match.group("node"), match.group("key"))
            if found in targets:
                problem(line, f"graph {name}: param '{values[0]}' gives '{value}' twice", "rasl/graph-type-line")
                return None
            targets.append(found)
        return tuple(targets)

    def output_target(line: Directive) -> re.Match[str] | None:
        form = "output <port> <node>[.<port>]"
        values = arg_texts(line)
        if len(values) != 2 or line.block is not None:
            problem(line, f"graph {name}: output takes two values, like '{form}'", "rasl/graph-type-line")
            return None
        if "[" in values[1]:
            problem(line, f"graph {name}: an output port takes no slice, like '{form}'", "rasl/graph-type-line")
            return None
        return pointer(line, "output", form, values[1], _OUTPUT_TARGET)

    params: list[ParamLine] = []
    outputs: list[OutputLine] = []
    param_names: set[str] = set()
    output_names: set[str] = set()
    for line in lines:
        if line.name == "param":
            targets = param_targets(line)
            if targets is not None and unique(line, "param", param_names):
                params.append(ParamLine(arg_texts(line)[0], targets, line))
        elif line.name == "output":
            match = output_target(line)
            if match is not None and unique(line, "output", output_names):
                outputs.append(OutputLine(arg_texts(line)[0], match.group("node"), match.group("port"), line))
    return GraphType(
        name=name,
        directive=directive,
        nodes=tuple(nodes),
        params=tuple(params),
        inputs=tuple(inputs),
        outputs=tuple(outputs),
    )


def _check_types_inside_types(types: Mapping[str, GraphType], problem: _Problem) -> None:
    """Check, once per type, the lines that point into a node of another graph type in its
    graph: each target of a ``param`` line names one of that type's settings, an ``output`` line one of
    its output ports (``rasl/graph-type-line``)."""
    for graph_type in types.values():
        for param in graph_type.params:
            for target in param.targets:
                inner = graph_type.node(target.node)
                used = types.get(inner.type) if inner is not None else None
                if used is not None and all(p.name != target.key for p in used.params):
                    settings = ", ".join(p.name for p in used.params) or "none"
                    problem(
                        param.directive,
                        f"graph {graph_type.name}: '{target.node}' is a {used.name}, which has no setting "
                        f"'{target.key}' (its settings: {settings})",
                        "rasl/graph-type-line",
                    )
        for output in graph_type.outputs:
            inner = graph_type.node(output.node)
            used = types.get(inner.type) if inner is not None else None
            if used is None:
                continue
            port = output.port if output.port is not None else next((o.name for o in used.outputs), None)
            if all(o.name != port for o in used.outputs):
                ports = ", ".join(o.name for o in used.outputs) or "none"
                problem(
                    output.directive,
                    f"graph {graph_type.name}: '{output.node}' is a {used.name}, which has no output "
                    f"port '{port or ''}' (its outputs: {ports})",
                    "rasl/graph-type-line",
                )


def _check_cycles(types: Mapping[str, GraphType], problem: _Problem) -> None:
    """Report each type that uses itself, directly or through others
    (``rasl/graph-type-cycle``): once per cycle, on the graph line of its first type in
    reading order."""
    uses = {
        name: [line.type for line in graph_type.nodes if line.type in types]
        for name, graph_type in types.items()
    }
    order = {name: index for index, name in enumerate(types)}
    done: set[str] = set()
    reported: set[str] = set()

    def visit(name: str, path: list[str]) -> None:
        if name in path:
            cycle = path[path.index(name) :]
            start = min(range(len(cycle)), key=lambda index: order[cycle[index]])
            cycle = cycle[start:] + cycle[:start]
            if not reported & set(cycle):
                reported.update(cycle)
                first = cycle[0]
                problem(
                    types[first].directive,
                    f"graph {first} uses itself: {' -> '.join([*cycle, first])}",
                    "rasl/graph-type-cycle",
                )
            return
        if name in done:
            return
        path.append(name)
        for used in uses[name]:
            visit(used, path)
        path.pop()
        done.add(name)

    for name in types:
        visit(name, [])
