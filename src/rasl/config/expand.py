"""Expansion: the running graph's nodes as the plan nodes rasl runs (rasl-e1a.2).

A node of a graph type (``node VideoView left { universe 7; }``, where ``graph VideoView
{ ... }`` is written at the top level) is an ordinary, independent node: it runs as the
nodes of its type's graph, each under the path id ``<node id>/<inner id>`` (``left/smooth``),
with the node's own settings given to the inner settings its type's ``param`` lines name.
A plain node runs as itself, under its written id. The runtime never sees a graph type:
the plan holds plan nodes only.

``expand`` is the one maker of path ids (``path_id``) and of the record of which plan
nodes each node runs as (``Expansion``). It is pure: it reads graph lines
(``rasl.config.structure``) and never builds a node, a plan or a runtime (import-linter
contract in ``pyproject.toml``). Connections are resolved by ``rasl.config.connect``
through each block's ``ConnectScope``, so connect never learns about graph types.

Example:
    >>> lines = read_graph_lines(parse_document(
    ...     "graph V { node Smooth s; output out s; }\\n"
    ...     "graph { node V left; node ConsoleSink sink { connect left; } }"
    ... ))
    >>> [node.path_id for node in expand(lines).nodes]
    ['left/s', 'sink']
"""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass, field
from typing import Final, Protocol

from rasl.config.document import ConfigError, Directive, Rendered, children, config_error
from rasl.config.structure import GraphLines, GraphType, NodeLine, PortRef
from rasl.graph.errors import ConnectKeyError, ConnectProblem, ConnectValueError, Endpoint

PATH_SEPARATOR: Final = "/"
"""What joins a node's id and an inner node's id in a path id (``left/smooth``)."""

_CONNECTION_KEYWORDS: Final = ("connect", "edge")
"""The lines in a node's block that describe routing, not the node's settings."""


def path_id(owner: str, local_id: str) -> str:
    """The plan id of the inner node ``local_id`` of the node ``owner``: the one place
    path ids are made."""
    return f"{owner}{PATH_SEPARATOR}{local_id}"


@dataclass(frozen=True)
class ParamValue:
    """A value a node of a graph type gives one of its inner nodes' settings.

    Attributes:
        key: The inner node's setting key (the ``param`` line's ``<node>.<key>``).
        directive: The setting line, on the node of the graph type, that gives the value;
            a key given by several lines accumulates like a repeated setting.
    """

    key: str
    directive: Directive


@dataclass(frozen=True)
class ExpandedNode:
    """One plan node: what the plan runs.

    Attributes:
        path_id: Its plan id: the written id for a plain node, ``<owner>/<local id>`` for
            an inner one.
        type: A registered node type's name (never a graph type).
        directive: Its own ``node`` line: in the running graph, or in its type's graph.
        params: Values that replace the line's own settings of those keys.
        owner: The running graph's node it belongs to (``path_id`` for a plain node).
        place: Where errors about this plan node go: its own line for a plain node, the
            owner's node line for an inner one.
    """

    path_id: str
    type: str
    directive: Directive
    params: tuple[ParamValue, ...]
    owner: str
    place: Directive


@dataclass(frozen=True)
class OutputTarget:
    """What an output port of a node of a graph type reads.

    Attributes:
        path_id: The inner plan node.
        port: Its output port; None for its default.
    """

    path_id: str
    port: str | None


@dataclass(frozen=True)
class NodeOfType:
    """A node of a graph type, as expanded.

    Attributes:
        id: Its written id.
        type: Its type.
        line: Its node line in the running graph.
        inner: Its inner plan nodes' path ids, in its type's reading order.
        outputs: Its output ports by name, in written order; the first is the default.
    """

    id: str
    type: GraphType
    line: NodeLine
    inner: tuple[str, ...]
    outputs: Mapping[str, OutputTarget]


class ConnectScope(Protocol):
    """The names one block of ``connect`` lines may use, as plan ids."""

    def source(self, ref: PortRef) -> PortRef:
        """A written source (``ref.node`` set) as the plan node and port it reads; the
        slice is kept.

        Raises:
            ConnectKeyError: ``UNKNOWN_NODE``, when the scope has no node ``ref.node``.
            ConnectValueError: ``UNKNOWN_PORT``, when a node of a graph type has no
                output ``ref.port``.
        """
        ...

    def target(self, port: str | None) -> tuple[str, str | None]:
        """The receiving plan node and the input port ``port`` names (None: its default)."""
        ...


@dataclass(frozen=True)
class _RunningScope:
    """The running graph's names: plain nodes as they are, nodes of graph types by their
    output ports."""

    target_id: str
    plain: frozenset[str]
    of_type: Mapping[str, NodeOfType]

    def source(self, ref: PortRef) -> PortRef:
        node = ref.node or ""
        found = self.of_type.get(node)
        if found is None:
            if node not in self.plain:
                raise ConnectKeyError(
                    ConnectProblem.UNKNOWN_NODE,
                    f"Unknown source node '{node}'",
                    source=Endpoint(node, ref.port, ref.slice_),
                    target=Endpoint(self.target_id),
                )
            return ref
        port = ref.port if ref.port is not None else next(iter(found.outputs), None)
        output = found.outputs.get(port) if port is not None else None
        if output is None:
            raise ConnectValueError(
                ConnectProblem.UNKNOWN_PORT,
                f"Node '{node}' has no output port '{port}'. Available: {list(found.outputs)}",
                source=Endpoint(node, port, ref.slice_),
                target=Endpoint(self.target_id),
            )
        return PortRef(node=output.path_id, port=output.port, slice_=ref.slice_)

    def target(self, port: str | None) -> tuple[str, str | None]:
        return self.target_id, port


@dataclass(frozen=True)
class _TypeScope:
    """One node of a graph type's inner names: its type's nodes, under its path ids."""

    owner: str
    target_local: str
    local: frozenset[str]

    def source(self, ref: PortRef) -> PortRef:
        node = ref.node or ""
        if node not in self.local:
            # read_graph_lines refuses it first (rasl/graph-type-scope)
            raise ConnectKeyError(
                ConnectProblem.UNKNOWN_NODE,
                f"Unknown source node '{node}'",
                source=Endpoint(node, ref.port, ref.slice_),
                target=Endpoint(path_id(self.owner, self.target_local)),
            )
        return PortRef(node=path_id(self.owner, node), port=ref.port, slice_=ref.slice_)

    def target(self, port: str | None) -> tuple[str, str | None]:
        return path_id(self.owner, self.target_local), port


@dataclass(frozen=True)
class ConnectBlock:
    """One node line's ``connect`` lines and the names they may use.

    Attributes:
        directive: The node line holding the ``connect`` lines.
        scope: How their names become plan ids.
        place: None: errors go on the ``connect`` line; else on this line (an inner node's
            lines report on the owner's node line).
    """

    directive: Directive
    scope: ConnectScope
    place: Directive | None


@dataclass(frozen=True)
class Expansion:
    """The running graph as the plan nodes it runs, and the record of which node runs as which.

    Attributes:
        lines: The graph lines it was made from.
        nodes: Every plan node, in reading order (a node of a graph type in its place,
            as its inner nodes in its type's order).
        of_type: The nodes of graph types, by written id.
        connect_blocks: Every node line with ``connect`` lines to resolve, with its scope.
    """

    lines: GraphLines
    nodes: tuple[ExpandedNode, ...]
    of_type: Mapping[str, NodeOfType]
    connect_blocks: tuple[ConnectBlock, ...]
    _by_id: dict[str, ExpandedNode] = field(init=False, repr=False, compare=False)

    def __post_init__(self) -> None:
        object.__setattr__(self, "_by_id", {node.path_id: node for node in self.nodes})

    def plan_ids(self, node_id: str) -> tuple[str, ...]:
        """The plan ids the running graph's node ``node_id`` runs as: ``(node_id,)``, or
        its inner path ids for a node of a graph type."""
        found = self.of_type.get(node_id)
        return (node_id,) if found is None else found.inner

    def node(self, plan_id: str) -> ExpandedNode | None:
        """The plan node with id ``plan_id``, or None."""
        return self._by_id.get(plan_id)


def _type_settings(
    line: NodeLine, graph_type: GraphType, tree: Rendered, problems: list[ConfigError]
) -> list[tuple[str, ParamValue]]:
    """A node of a graph type's own setting lines as the values they give its inner nodes:
    (inner node's local id, value), in written order. Each line that is not a setting of
    the type is recorded in ``problems``."""
    directive = line.directive
    if len(directive.values) > 2:
        problems.append(
            config_error(
                directive,
                f"Node '{line.id}' of type {graph_type.name} takes no values after its id; "
                "write its settings in its block",
                code="rasl/node-syntax",
                tree=tree,
            )
        )
    by_name = {param.name: param for param in graph_type.params}
    given: list[tuple[str, ParamValue]] = []
    for child in children(directive):
        if child.name in _CONNECTION_KEYWORDS:
            problems.append(
                config_error(
                    child,
                    f"Node '{line.id}': {graph_type.name} has no input ports",
                    code="rasl/connect",
                    tree=tree,
                )
            )
            continue
        if child.name == "type" and len(directive.values) == 1:
            continue  # ``node <id> { type <Type>; }`` names the type there
        param = by_name.get(child.name)
        if param is None:
            settings = ", ".join(by_name) or "none"
            problems.append(
                config_error(
                    child,
                    f"Invalid config for node '{line.id}': {graph_type.name} has no setting "
                    f"'{child.name}' (its settings: {settings})",
                    code="rasl/invalid-node",
                    tree=tree,
                )
            )
            continue
        given.append((param.node, ParamValue(key=param.key, directive=child)))
    return given


def expand(lines: GraphLines) -> Expansion:
    """The plan nodes the running graph runs, and the record of nodes of graph types.

    Raises:
        ConfigError: Every problem with a node of a graph type, each on its line:
            ``rasl/node-syntax`` (values after its id), ``rasl/invalid-node`` (a setting
            its type has no ``param`` line for), ``rasl/connect`` (a ``connect`` line:
            a graph type has no input ports in this version).
    """
    tree = lines.tree
    problems: list[ConfigError] = []
    nodes: list[ExpandedNode] = []
    of_type: dict[str, NodeOfType] = {}
    plain = frozenset(line.id for line in lines.nodes if line.type not in lines.types)
    pending: list[tuple[NodeLine, str | None, frozenset[str] | None]] = []

    for line in lines.nodes:
        graph_type = lines.types.get(line.type)
        if graph_type is None:
            nodes.append(
                ExpandedNode(
                    path_id=line.id,
                    type=line.type,
                    directive=line.directive,
                    params=(),
                    owner=line.id,
                    place=line.directive,
                )
            )
            pending.append((line, None, None))
            continue
        given = _type_settings(line, graph_type, tree, problems)
        local = frozenset(inner.id for inner in graph_type.nodes)
        inner_ids: list[str] = []
        for inner in graph_type.nodes:
            inner_id = path_id(line.id, inner.id)
            inner_ids.append(inner_id)
            nodes.append(
                ExpandedNode(
                    path_id=inner_id,
                    type=inner.type,
                    directive=inner.directive,
                    params=tuple(value for node, value in given if node == inner.id),
                    owner=line.id,
                    place=line.directive,
                )
            )
            pending.append((inner, line.id, local))
        of_type[line.id] = NodeOfType(
            id=line.id,
            type=graph_type,
            line=line,
            inner=tuple(inner_ids),
            outputs={
                output.name: OutputTarget(path_id(line.id, output.node), output.port)
                for output in graph_type.outputs
            },
        )

    if problems:
        diagnostics = tuple(d for error in problems for d in error.diagnostics)
        raise ConfigError.from_diagnostics(diagnostics, tree.graph)

    blocks: list[ConnectBlock] = []
    owners = {node.path_id: node for node in nodes}
    for line, owner, local in pending:
        if owner is None or local is None:
            blocks.append(ConnectBlock(line.directive, _RunningScope(line.id, plain, of_type), None))
        else:
            place = owners[path_id(owner, line.id)].place
            blocks.append(ConnectBlock(line.directive, _TypeScope(owner, line.id, local), place))
    return Expansion(lines=lines, nodes=tuple(nodes), of_type=of_type, connect_blocks=tuple(blocks))
