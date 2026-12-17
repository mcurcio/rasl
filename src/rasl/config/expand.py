"""Expansion: the running graph's nodes as the plan nodes rasl runs (rasl-e1a.2, rasl-e1a.4).

A node of a graph type (``node VideoView left { universe 7; }``, where ``graph VideoView
{ ... }`` is written at the top level) is an ordinary, independent node: it runs as the
nodes of its type's graph, each under the path id ``<node id>/<inner id>`` (``left/smooth``),
with the node's own settings given to the inner settings its type's ``param`` lines name.
Each of its type's ``input`` ports runs as one more plan node, ``<node id>/<input>``
(``GraphInputNode``): what the outside ``connect`` lines fill and the inner lines read. A
node of a graph type inside a type's graph expands the same way, one level deeper
(``room/left/mix``). A plain node runs as itself, under its written id. The runtime never
sees a graph type: the plan holds plan nodes only.

``expand`` is the one maker of path ids (``path_id``) and of the record of which plan
nodes each node runs as (``Expansion``). It is pure: it reads graph lines
(``rasl.config.structure``, which has refused a type that uses itself) and never builds a
node, a plan or a runtime (import-linter contract in ``pyproject.toml``). Connections are
resolved by ``rasl.config.connect`` through each node line's ``ConnectScope``, so connect
never learns about graph types.

Example:
    >>> lines = read_graph_lines(parse_document(
    ...     "graph V { input a; node Smooth s { connect a; } output out s; }\\n"
    ...     "graph { node Waveform w; node V left { connect w; } node ConsoleSink sink { connect left; } }"
    ... ))
    >>> [node.path_id for node in expand(lines).nodes]
    ['w', 'left/a', 'left/s', 'sink']
"""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from typing import Final, Literal

from rasl.config.connect import ConnectScope
from rasl.config.document import ConfigError, Directive, children, config_error
from rasl.config.structure import (
    PATH_SEPARATOR,
    ROUTING_KEYWORDS,
    GraphLines,
    GraphType,
    NodeLine,
    ParamValue,
    PortRef,
    required_settings,
)
from rasl.graph.errors import ConnectKeyError, ConnectProblem, ConnectValueError, Endpoint

GRAPH_INPUT_PORT: Final = "in"
"""The input port of an input's plan node (``GraphInputNode``): what an outside ``connect``
into the input fills."""


def path_id(owner: str, local_id: str) -> str:
    """The plan id of the inner node ``local_id`` of the node ``owner``: the one place
    path ids are made."""
    return f"{owner}{PATH_SEPARATOR}{local_id}"


@dataclass(frozen=True)
class ExpandedNode:
    """One plan node: what the plan runs.

    Attributes:
        path_id: Its plan id: the written id for a plain node, ``<owner>/<local id>`` for
            an inner one (``room/left/mix`` one level deeper).
        type: A registered node type's name (never a graph type); "" for an input.
        directive: Its own line: its ``node`` line (in the running graph or in its type's
            graph), or the ``input`` line of an input.
        params: Values that replace the line's own settings of those keys.
        owner: The running graph's node it belongs to (``path_id`` for a plain node).
        place: Where errors about this plan node go: its own line for a plain node, the
            running graph's node line it belongs to for an inner one.
        kind: ``"node"``, or ``"input"`` for an input port of a node of a graph type:
            the build makes a ``GraphInputNode`` for it.
        supplied: Its settings that a ``param`` line of the type being expanded on its
            own (``expand_type``) feeds, though nothing gives them a value there: a node
            of the type would; or, in ``expand``, fed by a required setting a node of a
            graph type misses, which is reported on that node instead. Never missing.
    """

    path_id: str
    type: str
    directive: Directive
    params: tuple[ParamValue, ...]
    owner: str
    place: Directive
    kind: Literal["node", "input"] = "node"
    supplied: frozenset[str] = frozenset()


@dataclass(frozen=True)
class OutputTarget:
    """What an output port of a node of a graph type reads.

    Attributes:
        path_id: The inner plan node (followed through inner nodes of graph types).
        port: Its output port; None for its default.
    """

    path_id: str
    port: str | None


@dataclass(frozen=True)
class NodeOfType:
    """A node of a graph type, as expanded.

    Attributes:
        id: Its path id: its written id in the running graph, ``<owner>/<id>`` inside a
            type's graph (``room/left``).
        type: Its type.
        line: Its node line, in the running graph or in the type's graph it is written in.
        inner: Every plan id it runs as, at every depth: its inputs' and its inner nodes',
            in its type's reading order.
        outputs: Its output ports by name, in written order; the first is the default.
        inputs: Its input ports by name, each the path id of the input's plan node, in
            written order; the first is the default.
        missing: One error on its line for each required setting of its type it does not
            write, nor is given or ``supplied`` (``_Expander.type_settings``).
    """

    id: str
    type: GraphType
    line: NodeLine
    inner: tuple[str, ...]
    outputs: Mapping[str, OutputTarget]
    inputs: Mapping[str, str]
    missing: tuple[ConfigError, ...]


@dataclass(frozen=True)
class _Names:
    """One graph's names as plan ids: the running graph's, or those of the type's graph
    of one node of a graph type (its inner nodes and its inputs)."""

    plain: dict[str, str] = field(default_factory=dict)
    of_type: dict[str, NodeOfType] = field(default_factory=dict)
    inputs: Mapping[str, str] = field(default_factory=dict)


@dataclass(frozen=True)
class _Scope:
    """One node line's scope: the names of the graph it is written in."""

    names: _Names
    local: str
    node: str

    def source(self, ref: PortRef) -> PortRef:
        node = ref.node or ""
        names = self.names
        if node in names.inputs:
            return PortRef(node=names.inputs[node], port=ref.port, slice_=ref.slice_)
        found = names.of_type.get(node)
        if found is not None:
            port = ref.port if ref.port is not None else next(iter(found.outputs), None)
            output = found.outputs.get(port) if port is not None else None
            if output is None:
                raise ConnectValueError(
                    ConnectProblem.UNKNOWN_PORT,
                    f"Node '{node}' has no output port '{port}'. Available: {list(found.outputs)}"
                    if port is not None
                    else f"Node '{node}' has no output ports: {found.type.name} has no 'output' line",
                    source=Endpoint(node, port, ref.slice_),
                    target=Endpoint(self.node),
                )
            return PortRef(node=output.path_id, port=output.port, slice_=ref.slice_)
        if node in names.plain:
            return PortRef(node=names.plain[node], port=ref.port, slice_=ref.slice_)
        raise ConnectKeyError(
            ConnectProblem.UNKNOWN_NODE,
            f"Unknown source node '{node}'",
            source=Endpoint(node, ref.port, ref.slice_),
            target=Endpoint(self.node),
        )

    def target(self, port: str | None) -> tuple[str, str | None]:
        found = self.names.of_type.get(self.local)
        if found is None:
            return self.node, port
        name = port if port is not None else next(iter(found.inputs), None)
        plan_id = found.inputs.get(name) if name is not None else None
        if plan_id is None:
            available = list(found.inputs)
            raise ConnectValueError(
                ConnectProblem.UNKNOWN_PORT,
                f"{found.type.name} has no input port '{name}'. Available: {available}"
                if available
                else f"{found.type.name} has no input ports",
                source=Endpoint(""),
                target=Endpoint(self.node, port),
            )
        return plan_id, GRAPH_INPUT_PORT


@dataclass(frozen=True)
class ConnectBlock:
    """One node line's ``connect`` lines and the names they may use.

    Attributes:
        directive: The node line holding the ``connect`` lines.
        scope: How their names become plan ids.
        place: None: errors go on the ``connect`` line; else on this line (an inner node's
            lines report on the running graph's node line they belong to).
        node: The line's node, by plan id or (for a node of a graph type) path id: what
            error messages name.
    """

    directive: Directive
    scope: ConnectScope
    place: Directive | None
    node: str


@dataclass(frozen=True)
class Expansion:
    """The running graph as the plan nodes it runs, and the record of which node runs as which.

    Attributes:
        lines: The graph lines it was made from.
        nodes: Every plan node, in reading order (a node of a graph type in its place,
            as its inputs and then its inner nodes, in its type's order).
        of_type: The nodes of graph types at every depth, by path id (``room``,
            ``room/left``).
        connect_blocks: Every node line, with the scope its ``connect`` lines resolve in.
    """

    lines: GraphLines
    nodes: tuple[ExpandedNode, ...]
    of_type: Mapping[str, NodeOfType]
    connect_blocks: tuple[ConnectBlock, ...]
    _by_id: dict[str, ExpandedNode] = field(init=False, repr=False, compare=False)

    def __post_init__(self) -> None:
        object.__setattr__(self, "_by_id", {node.path_id: node for node in self.nodes})

    def plan_ids(self, node_id: str) -> tuple[str, ...]:
        """The plan ids the node ``node_id`` (a written id, or a path id of a node of a
        graph type) runs as: ``(node_id,)``, or every plan id under it."""
        found = self.of_type.get(node_id)
        return (node_id,) if found is None else found.inner

    def node(self, plan_id: str) -> ExpandedNode | None:
        """The plan node with id ``plan_id``, or None."""
        return self._by_id.get(plan_id)


class _Expander:
    """An expansion under way: the plan nodes, records and connect blocks made so far, and
    the problems found, each on its line."""

    def __init__(self, lines: GraphLines) -> None:
        self.lines = lines
        self.problems: list[ConfigError] = []
        self.missing: list[ConfigError] = []
        """The problems that are required settings a node of a graph type misses."""
        self.nodes: list[ExpandedNode] = []
        self.of_type: dict[str, NodeOfType] = {}
        self.blocks: list[ConnectBlock] = []

    def type_settings(
        self,
        line: NodeLine,
        node_id: str,
        graph_type: GraphType,
        given: Sequence[ParamValue],
        supplied: frozenset[str],
    ) -> tuple[dict[str, list[ParamValue]], dict[str, frozenset[str]], tuple[ConfigError, ...]]:
        """A node of a graph type's settings as the values they give its inner nodes, and
        what it passes on of ``supplied``.

        Its own setting lines count, except those whose key ``given`` holds: what the
        type's graph it is written in gives it (a ``param`` line naming it). Each own line
        that is not a setting of the type, and each required setting of the type
        (``required_settings``) it neither writes, is given, nor is ``supplied`` (fed by a
        param of the type being expanded on its own), is recorded in ``problems``.

        Returns:
            (the values by inner node's local id, in written order; the inner settings
            its ``supplied`` and missing settings feed, by inner node's local id; one
            error for each missing setting, also in ``problems`` and ``missing``).
        """
        tree = self.lines.tree
        directive = line.directive
        if len(directive.values) > 2:
            self.problems.append(
                config_error(
                    directive,
                    f"Node '{node_id}' of type {graph_type.name} takes no values after its id; "
                    "write its settings in its block",
                    code="rasl/node-syntax",
                    tree=tree,
                )
            )
        by_name = {param.name: param for param in graph_type.params}
        overridden = {value.key for value in given}
        written = set(overridden)
        settings: dict[str, list[ParamValue]] = {}
        for child in children(directive):
            if child.name in ROUTING_KEYWORDS:
                continue
            if child.name == "type" and len(directive.values) == 1:
                continue  # ``node <id> { type <Type>; }`` names the type there
            param = by_name.get(child.name)
            if param is None:
                names = ", ".join(by_name) or "none"
                self.problems.append(
                    config_error(
                        child,
                        f"Invalid config for node '{node_id}': {graph_type.name} has no setting "
                        f"'{child.name}' (its settings: {names})",
                        code="rasl/invalid-node",
                        tree=tree,
                    )
                )
                continue
            written.add(child.name)
            if child.name not in overridden:
                for target in param.targets:
                    settings.setdefault(target.node, []).append(ParamValue(key=target.key, directive=child))
        for value in given:
            param = by_name.get(value.key)
            if param is not None:  # read_graph_lines checked the param line's key
                for target in param.targets:
                    settings.setdefault(target.node, []).append(
                        ParamValue(key=target.key, directive=value.directive)
                    )
        missing = required_settings(graph_type.name, self.lines.types) - written - supplied
        errors = tuple(
            config_error(
                directive,
                f"Node '{node_id}' of type {graph_type.name} is missing required setting '{name}'",
                code="rasl/invalid-node",
                tree=tree,
            )
            for name in sorted(missing)
        )
        self.problems.extend(errors)
        self.missing.extend(errors)
        passed: dict[str, frozenset[str]] = {}
        for param in graph_type.params:  # a missing one is reported here, not again inside
            if param.name in supplied | missing and param.name not in written:
                for target in param.targets:
                    passed[target.node] = passed.get(target.node, frozenset()) | {target.key}
        return settings, passed, errors

    def graph(
        self,
        node_lines: Sequence[NodeLine],
        prefix: str | None,
        inputs: Mapping[str, str],
        top: NodeLine | None,
        given: Mapping[str, Sequence[ParamValue]],
        supplied: Mapping[str, frozenset[str]],
    ) -> _Names:
        """One graph's node lines as plan nodes: a graph whose ids are plan ids (``prefix``
        None: the running graph, or a type's graph on its own) or the type's graph of the
        node of a graph type at path id ``prefix``. ``given`` and ``supplied`` are by local
        id: the values a node of the type gives, and the settings fed with no value
        (``ExpandedNode.supplied``)."""
        names = _Names(inputs=inputs)
        for line in node_lines:
            node_id = line.id if prefix is None else path_id(prefix, line.id)
            owner = top or line
            graph_type = self.lines.types.get(line.type)
            if graph_type is None:
                names.plain[line.id] = node_id
                self.nodes.append(
                    ExpandedNode(
                        path_id=node_id,
                        type=line.type,
                        directive=line.directive,
                        params=tuple(given.get(line.id, ())),
                        owner=owner.id,
                        place=owner.directive,
                        supplied=supplied.get(line.id, frozenset()),
                    )
                )
            else:
                settings, passed, missing = self.type_settings(
                    line, node_id, graph_type, given.get(line.id, ()), supplied.get(line.id, frozenset())
                )
                names.of_type[line.id] = self.node_of_type(
                    line, node_id, graph_type, owner, settings, passed, missing
                )
            self.blocks.append(
                ConnectBlock(
                    directive=line.directive,
                    scope=_Scope(names, line.id, node_id),
                    place=None if top is None else top.directive,
                    node=node_id,
                )
            )
        return names

    def inputs(self, graph_type: GraphType, prefix: str | None, owner: NodeLine | None) -> dict[str, str]:
        """A plan node for each input port of ``graph_type``, under ``prefix`` (None: at the
        port's name); the plan ids by port name. Errors about one go on ``owner``'s line
        (None: the ``input`` line)."""
        own_inputs: dict[str, str] = {}
        for port in graph_type.inputs:
            plan_id = port.name if prefix is None else path_id(prefix, port.name)
            own_inputs[port.name] = plan_id
            self.nodes.append(
                ExpandedNode(
                    path_id=plan_id,
                    type="",
                    directive=port.directive,
                    params=(),
                    owner=plan_id if owner is None else owner.id,
                    place=port.directive if owner is None else owner.directive,
                    kind="input",
                )
            )
        return own_inputs

    def node_of_type(
        self,
        line: NodeLine,
        node_id: str,
        graph_type: GraphType,
        owner: NodeLine,
        settings: Mapping[str, Sequence[ParamValue]],
        supplied: Mapping[str, frozenset[str]],
        missing: tuple[ConfigError, ...],
    ) -> NodeOfType:
        """The node of a graph type ``line`` at path id ``node_id``: its inputs' and inner
        nodes' plan nodes, and its record (``missing``: its errors for required settings
        it misses)."""
        start = len(self.nodes)
        own_inputs = self.inputs(graph_type, node_id, owner)
        inner = self.graph(graph_type.nodes, node_id, own_inputs, owner, settings, supplied)
        record = NodeOfType(
            id=node_id,
            type=graph_type,
            line=line,
            inner=tuple(node.path_id for node in self.nodes[start:]),
            outputs=_outputs(graph_type, inner),
            inputs=own_inputs,
            missing=missing,
        )
        self.of_type[node_id] = record
        return record

    def expansion(self) -> Expansion:
        """What was expanded, as an ``Expansion``."""
        return Expansion(
            lines=self.lines, nodes=tuple(self.nodes), of_type=self.of_type, connect_blocks=tuple(self.blocks)
        )

    def raise_problems(self, *, missing: bool = True) -> None:
        """Raise every problem found, as one ``ConfigError``; nothing when there is none.
        ``missing`` False leaves out the required settings nodes miss (``self.missing``)."""
        left_out = set() if missing else {id(error) for error in self.missing}
        problems = [error for error in self.problems if id(error) not in left_out]
        if problems:
            diagnostics = tuple(d for error in problems for d in error.diagnostics)
            raise ConfigError.from_diagnostics(diagnostics, self.lines.tree.graph)


def _outputs(graph_type: GraphType, inner: _Names) -> dict[str, OutputTarget]:
    """What each output port of a node of ``graph_type`` reads, by port name, from the plan
    ids its type's graph was given (``inner``): an inner node of a graph type is followed to
    the plan node its output reads (its first output when the line names no port)."""
    outputs: dict[str, OutputTarget] = {}
    for output in graph_type.outputs:
        nested = inner.of_type.get(output.node)
        if nested is None:
            # read_graph_lines checked that the line names a node of the type's graph
            outputs[output.name] = OutputTarget(inner.plain[output.node], output.port)
            continue
        port_name = output.port if output.port is not None else next(iter(nested.outputs), None)
        target = nested.outputs.get(port_name) if port_name is not None else None
        if target is not None:  # read_graph_lines checked the port
            outputs[output.name] = target
    return outputs


def expand(lines: GraphLines) -> Expansion:
    """The plan nodes the running graph runs, and the record of nodes of graph types.

    Raises:
        ConfigError: Every problem with a node of a graph type, each on its line:
            ``rasl/node-syntax`` (values after its id), ``rasl/invalid-node`` (a setting
            its type has no ``param`` line for, or a required setting of its type it does
            not write, ``required_settings``).
    """
    expander = _Expander(lines)
    expander.graph(lines.nodes, None, {}, None, {}, {})
    expander.raise_problems()
    return expander.expansion()


def expand_as_written(lines: GraphLines) -> Expansion:
    """``expand``, for the editor's view of a config that may not build: a required
    setting a node of a graph type misses is no reason to show no graph, so it is not
    raised but kept on that node's record (``NodeOfType.missing``). The build reads
    ``expand``, which refuses it.

    Raises:
        ConfigError: Every other problem ``expand`` raises.
    """
    expander = _Expander(lines)
    expander.graph(lines.nodes, None, {}, None, {}, {})
    expander.raise_problems(missing=False)
    return expander.expansion()


@dataclass(frozen=True)
class TypeExpansion:
    """A graph type's graph expanded on its own, as the editor describes the type: its
    inner nodes and inputs as plan nodes under their own ids (``smooth``, ``level``), given
    no settings by a node of the type and filled by nothing; the inner settings its
    ``param`` lines feed are ``supplied``, never missing.

    Attributes:
        expansion: Its plan nodes (each input's first, then the inner nodes, in reading
            order; a node of a graph type in it expanded under its path id) and records.
        inputs: Its input ports by name, each the plan id of the input's plan node.
        outputs: What its output ports read, by name, in written order.
        problems: What expanding it found, each on its line (a node of another graph type
            in it given a setting that type does not have, or missing a required one that
            no ``param`` line of this type feeds).
    """

    expansion: Expansion
    inputs: Mapping[str, str]
    outputs: Mapping[str, OutputTarget]
    problems: tuple[ConfigError, ...]


def expand_type(lines: GraphLines, graph_type: GraphType) -> TypeExpansion:
    """``graph_type``'s graph on its own: what the editor builds to show the type's ports,
    its nodes' ports and its errors, by the same rules a node of the type runs by."""
    expander = _Expander(lines)
    inputs = expander.inputs(graph_type, None, None)
    supplied: dict[str, frozenset[str]] = {}
    for param in graph_type.params:  # what a node of the type would give
        for target in param.targets:
            supplied[target.node] = supplied.get(target.node, frozenset()) | {target.key}
    inner = expander.graph(graph_type.nodes, None, inputs, None, {}, supplied)
    return TypeExpansion(
        expansion=expander.expansion(),
        inputs=inputs,
        outputs=_outputs(graph_type, inner),
        problems=tuple(expander.problems),
    )
