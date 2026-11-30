"""The one reader of graph lines (rasl-e1a.1): which directives make the graph, and their names.

A config's graph is written in ``graph`` blocks at the top level of its files. This module
is the only one that reads them; building (``rasl.config.build``), reloading
(``rasl.config.reload``), the editor's view (``rasl.config.view``) and its edits
(``rasl.config.edit``) all take the lines from here.

- Every unnamed top-level ``graph { ... }`` block is part of the one running graph: the
  blocks run together, in reading order, and a node id used twice in them is an error
  naming both places (``rasl/duplicate-id``).
- A named ``graph Name { ... }`` at the top level defines a node type (``GraphType``): its
  ``node`` lines (the type's graph), its settings (``param`` lines) and its output ports
  (``output`` lines). A ``node Name id { ... }`` line in the running graph is a node of
  that type: an ordinary node, expanded at build (``rasl.config.expand``).
- Inside a running graph block only ``node`` lines are allowed, inside a type's graph only
  ``node``, ``param`` and ``output`` lines; any other directive is an error placed on its
  line (``rasl/unknown-directive``), never dropped.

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
    arg_texts,
    children,
    config_error,
    line_of,
)
from rasl.graph.slices import Slice

GRAPH: Final = "graph"
"""The keyword of a graph block: unnamed, the running graph; named, a node type."""

RUNNING_GRAPH_DIRECTIVES: Final[frozenset[str]] = frozenset({"node"})
"""What a running graph block may hold; anything else is ``rasl/unknown-directive``."""

TYPE_GRAPH_DIRECTIVES: Final[frozenset[str]] = frozenset({"node", "param", "output"})
"""What a type's graph (a named ``graph Name { ... }``) may hold; ``input`` is
``rasl/not-supported`` in this version, anything else ``rasl/unknown-directive``."""

ID_PATTERN: Final = r"[A-Za-z_][A-Za-z0-9_]*"
"""A name a graph line writes (a node id, a port): letters, digits and ``_``, not first a
digit. The web editor keeps its own copy (``js/packages/web/src/model.ts``)."""

WRITTEN_ID: Final[re.Pattern[str]] = re.compile(rf"^{ID_PATTERN}$")
"""What a node id a new edit writes may be: what a ``connect`` line can name."""

_PARAM_TARGET: Final[re.Pattern[str]] = re.compile(rf"^(?P<node>{ID_PATTERN})\.(?P<key>{ID_PATTERN})$")
"""What a ``param`` line points at: ``<inner node>.<setting key>``."""

_OUTPUT_TARGET: Final[re.Pattern[str]] = re.compile(rf"^(?P<node>{ID_PATTERN})(?:\.(?P<port>{ID_PATTERN}))?$")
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
    r"$"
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
class ParamLine:
    """One ``param <setting> <inner node>.<key>;`` line of a type's graph: a setting of the type.

    A node of the type that writes ``<setting> <values>;`` gives those values to the inner
    node's ``<key>`` in place of the type's graph's own (``rasl.config.expand.ParamValue``).

    Attributes:
        name: The setting name a node of the type writes.
        node: The inner node's id, as the type's graph writes it (local).
        key: That inner node's setting key.
        directive: The ``param`` line.
    """

    name: str
    node: str
    key: str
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
        outputs: Its output ports (``output`` lines), in reading order; the first is the
            default one.
    """

    name: str
    directive: Directive
    nodes: tuple[NodeLine, ...]
    params: tuple[ParamLine, ...]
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
            - ``rasl/type-name-clash``: two named graphs with one name; placed on the
              second, its message naming the first's file and line;
            - ``rasl/unknown-directive``: a directive a block may not hold
              (``RUNNING_GRAPH_DIRECTIVES``, ``TYPE_GRAPH_DIRECTIVES``);
            - ``rasl/not-supported``: an ``input`` line in a type's graph, or a node line
              there whose type is itself a graph type (neither is built yet);
            - ``rasl/graph-type-line``: a ``param`` or ``output`` line that does not read
              (``_read_type``);
            - ``rasl/graph-type-scope``: a ``connect`` line in a type's graph whose source
              is not one of that graph's nodes;
            - ``rasl/node-syntax``: a ``node`` line with no id or no type (``node_spec``);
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
            earlier = named.get(name)
            if earlier is not None:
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

    types = {
        name: _read_type(name, directive, named.keys(), tree, problem, problems)
        for name, directive in named.items()
    }
    nodes = _read_nodes(
        (child for block in blocks for child in children(block)),
        RUNNING_GRAPH_DIRECTIVES,
        "a graph block: it holds only 'node' lines",
        tree,
        problem,
        problems,
    )

    if problems:
        diagnostics = tuple(d for error in problems for d in error.diagnostics)
        raise ConfigError.from_diagnostics(diagnostics, tree.graph)
    return GraphLines(tree=tree, blocks=tuple(blocks), nodes=tuple(nodes), types=types)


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

    A directive not in ``allowed`` is ``rasl/unknown-directive`` (``where`` says what holds
    it); a directive in ``allowed`` other than ``node`` is skipped, for the caller to read.
    """
    nodes: list[NodeLine] = []
    first: dict[str, NodeLine] = {}
    for directive in directives:
        if directive.name not in allowed:
            problem(
                directive,
                f"Unknown directive '{directive.name}' in {where}",
                "rasl/unknown-directive",
            )
            continue
        if directive.name != "node":
            continue
        try:
            node_type, node_id = node_spec(directive, tree)
        except ConfigError as error:
            problems.append(error)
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
    type_names: Iterable[str],
    tree: Rendered,
    problem: _Problem,
    problems: list[ConfigError],
) -> GraphType:
    """One named ``graph Name { ... }`` as a ``GraphType``, its problems recorded.

    Checked once per type, whatever number of nodes use it: each ``param`` line is
    ``<setting> <inner node>.<key>``, each ``output`` line ``<port> <inner node>[.<port>]``
    (no slice), each name given once, each inner node one of the type's; a ``connect``
    line's source is one of the type's nodes (``rasl/graph-type-scope``).
    """
    lines = children(directive)
    for line in lines:
        if line.name == "input":
            problem(
                line,
                f"graph {name}: input ports on a node type are not supported yet",
                "rasl/not-supported",
            )
    nodes = _read_nodes(
        (line for line in lines if line.name != "input"),
        TYPE_GRAPH_DIRECTIVES,
        f"graph {name}: a node type's graph holds only 'node', 'param' and 'output' lines",
        tree,
        problem,
        problems,
    )
    local = {line.id for line in nodes}
    graph_types = set(type_names)
    for line in nodes:
        if line.type in graph_types:
            problem(
                line.directive,
                f"graph {name}: a node of a graph type ({line.type}) inside a node type's graph is not supported yet",
                "rasl/not-supported",
            )
        for connect in children(line.directive, "connect"):
            source = arg_texts(connect)[:1]
            try:
                ref = parse_port_ref(source[0]) if source else None
            except ValueError:
                ref = None  # the build reports a source that does not read
            if ref is not None and ref.node is not None and ref.node not in local:
                problem(
                    connect,
                    f"graph {name}: '{ref.node}' is not a node of this graph; a node type's graph "
                    f"connects only its own nodes ({', '.join(sorted(local)) or 'none'})",
                    "rasl/graph-type-scope",
                )

    def target(line: Directive, kind: str, form: str, pattern: re.Pattern[str]) -> re.Match[str] | None:
        values = arg_texts(line)
        if len(values) != 2 or line.block is not None:
            problem(line, f"graph {name}: {kind} takes two values, like '{form}'", "rasl/graph-type-line")
            return None
        if kind == "output" and "[" in values[1]:
            problem(line, f"graph {name}: an output port takes no slice, like '{form}'", "rasl/graph-type-line")
            return None
        match = pattern.match(values[1])
        if match is None:
            problem(line, f"graph {name}: {kind} '{values[1]}' is not '{form.split(' ', 2)[2]}'", "rasl/graph-type-line")
            return None
        if match.group("node") not in local:
            problem(
                line,
                f"graph {name}: '{match.group('node')}' is not a node of this graph",
                "rasl/graph-type-line",
            )
            return None
        return match

    def unique(line: Directive, kind: str, names: set[str]) -> bool:
        written = arg_texts(line)[0]
        if written in names:
            problem(line, f"graph {name}: {kind} '{written}' is given twice", "rasl/graph-type-line")
            return False
        names.add(written)
        return True

    params: list[ParamLine] = []
    outputs: list[OutputLine] = []
    param_names: set[str] = set()
    output_names: set[str] = set()
    for line in lines:
        if line.name == "param":
            match = target(line, "param", "param <setting> <node>.<key>", _PARAM_TARGET)
            if match is not None and unique(line, "param", param_names):
                params.append(ParamLine(arg_texts(line)[0], match.group("node"), match.group("key"), line))
        elif line.name == "output":
            match = target(line, "output", "output <port> <node>[.<port>]", _OUTPUT_TARGET)
            if match is not None and unique(line, "output", output_names):
                outputs.append(OutputLine(arg_texts(line)[0], match.group("node"), match.group("port"), line))
    return GraphType(name=name, directive=directive, nodes=tuple(nodes), params=tuple(params), outputs=tuple(outputs))
