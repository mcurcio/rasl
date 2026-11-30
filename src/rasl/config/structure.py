"""The one reader of graph lines (rasl-e1a.1): which directives make the graph, and their names.

A config's graph is written in ``graph`` blocks at the top level of its files. This module
is the only one that reads them; building (``rasl.config.build``), reloading
(``rasl.config.reload``), the editor's view (``rasl.config.view``) and its edits
(``rasl.config.edit``) all take the lines from here.

- Every unnamed top-level ``graph { ... }`` block is part of the one running graph: the
  blocks run together, in reading order, and a node id used twice in them is an error
  naming both places (``rasl/duplicate-id``).
- A named ``graph Name { ... }`` at the top level defines a node type. This version of
  rasl does not build one yet: it is an error (``rasl/not-supported``), never ignored.
- Inside a running graph block only ``node`` lines are allowed; any other directive is an
  error placed on its line (``rasl/unknown-directive``), never dropped.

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
"""The keyword of a graph block: unnamed, the running graph; named, a node type (later)."""

RUNNING_GRAPH_DIRECTIVES: Final[frozenset[str]] = frozenset({"node"})
"""What a running graph block may hold; anything else is ``rasl/unknown-directive``."""

ID_PATTERN: Final = r"[A-Za-z_][A-Za-z0-9_]*"
"""A name a graph line writes (a node id, a port): letters, digits and ``_``, not first a
digit. The web editor keeps its own copy (``js/packages/web/src/model.ts``)."""

WRITTEN_ID: Final[re.Pattern[str]] = re.compile(rf"^{ID_PATTERN}$")
"""What a node id a new edit writes may be: what a ``connect`` line can name."""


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
class GraphLines:
    """The config's graph lines: the running graph's blocks and its node lines.

    Made only by ``read_graph_lines``, which has checked them: every block holds only
    ``node`` lines, every node line has a type and an id, and no id is used twice.

    Attributes:
        tree: The rendered config the lines were read from (what errors are placed in).
        blocks: Every unnamed top-level ``graph`` block, in reading order; never empty.
            A new node an edit places with no neighbour goes at the end of the first.
        nodes: Every ``node`` line of those blocks, in reading order.
    """

    tree: Rendered
    blocks: tuple[Directive, ...]
    nodes: tuple[NodeLine, ...]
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
    """Read the running graph's lines from a rendered config.

    Every unnamed top-level ``graph`` block joins the one running graph, in reading order.

    Raises:
        ConfigError: Every problem found, each placed on its line (one error, several
            diagnostics):

            - ``rasl/no-graph``: no unnamed top-level ``graph`` block (placed on the config);
            - ``rasl/graph-syntax``: a top-level ``graph`` line with no block, or with more
              than one value;
            - ``rasl/not-supported``: a named ``graph Name { ... }`` (a node type), which
              this version does not build;
            - ``rasl/unknown-directive``: a directive other than ``node`` in a running graph
              block;
            - ``rasl/node-syntax``: a ``node`` line with no id or no type (``node_spec``);
            - ``rasl/duplicate-id``: a node id written twice in the running graph, in one
              block or two; placed on the second, its message naming the first's file and
              line.
    """
    problems: list[ConfigError] = []

    def problem(at: Rendered | Directive, message: str, code: str) -> None:
        problems.append(config_error(at, message, code=code, tree=tree))

    blocks: list[Directive] = []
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
            problem(
                directive,
                f"graph {name} defines a node type; this version of rasl does not build node types yet",
                "rasl/not-supported",
            )
        else:
            blocks.append(directive)
    if not blocks:
        problem(tree, "No 'graph' block found in configuration", "rasl/no-graph")

    nodes: list[NodeLine] = []
    first: dict[str, NodeLine] = {}
    for block in blocks:
        for directive in children(block):
            if directive.name not in RUNNING_GRAPH_DIRECTIVES:
                problem(
                    directive,
                    f"Unknown directive '{directive.name}' in a graph block: it holds only 'node' lines",
                    "rasl/unknown-directive",
                )
                continue
            try:
                node_type, node_id = node_spec(directive, tree)
            except ConfigError as error:
                problems.append(error)
                continue
            line = NodeLine(id=node_id, type=node_type, directive=directive)
            earlier = first.get(node_id)
            if earlier is not None:
                place = earlier.directive.origin.place
                problem(
                    directive,
                    f"Node id '{node_id}' is also written at {place.resolved_path}:{line_of(earlier.directive)}",
                    "rasl/duplicate-id",
                )
                continue
            first[node_id] = line
            nodes.append(line)

    if problems:
        diagnostics = tuple(d for error in problems for d in error.diagnostics)
        raise ConfigError.from_diagnostics(diagnostics, tree.graph)
    return GraphLines(tree=tree, blocks=tuple(blocks), nodes=tuple(nodes))
