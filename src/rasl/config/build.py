"""Building an ExecutionPlan from a rendered config.

- the running graph's ``node`` lines are read by ``rasl.config.structure`` (every unnamed
  top-level ``graph`` block, run together), with the node types written as graphs
- they are expanded into plan nodes (``rasl.config.expand``): a node of a graph type runs
  as its type's nodes, under path ids (``left/smooth``), and each of its inputs as a
  ``GraphInputNode`` (``left/a``)
- each plan node becomes a node object (``make_node``, ``rasl.config.node_directive``)
- each ``connect`` directive becomes edges, resolved through its block's scope against
  the ports the nodes declare (``rasl.config.connect``). An input that no outside line
  fills leaves the inner lines that read it unconnected.
"""

from __future__ import annotations

from collections.abc import Mapping
from pathlib import Path
from typing import Any

import structlog

from rasl.config.connect import ConnectionDescriptor, parse_connect_directive, resolve_connections
from rasl.config.document import (
    ConfigError,
    Directive,
    Rendered,
    children,
    config_error,
    config_warning,
    line_of,
    load_document,
    parse_document,
)
from rasl.config.expand import ConnectBlock, ExpandedNode, Expansion, expand
from rasl.config.node_directive import node_config
from rasl.config.structure import parse_port_ref, read_graph_lines
from rasl.graph import ConnectError, ExecutionPlan, GraphBuilder, PortTypeError
from rasl.graph.node import BaseNode, GraphInputNode, ensure_nodes_loaded
from rasl.runtime import pull_rate_of

logger = structlog.get_logger()


def make_node(node: ExpandedNode, tree: Rendered) -> BaseNode:
    """A new node object for one plan node, never started: the one place a plan node
    becomes a node object (the build's loop, the editor's view of each node on its own,
    and its preview of a node not yet written all call it).

    An input of a node of a graph type (``kind`` "input") becomes a ``GraphInputNode``.

    Raises:
        ConfigError: Placed on the node's line or the setting at fault:
            ``rasl/unknown-node``, ``rasl/node-syntax``, ``rasl/invalid-node`` or
            ``rasl/metadata`` (``rasl.config.node_directive.node_config``).
        SuppliedSettingsMissing: The plan node of a type's graph expanded on its own
            (``expand_type``) lacks only settings a ``param`` line feeds.
        ValueError, TypeError: What the node class's constructor raises for settings its
            Config accepted.
    """
    if node.kind == "input":
        return GraphInputNode(GraphInputNode.Config(id=node.path_id))
    node_class, config = node_config(
        node.type, node.path_id, node.directive, tree, node.params, node.supplied
    )
    return node_class(config)


def build_plan(
    tree: Rendered,
    *,
    keep: Mapping[str, Any] | None = None,
    update: Mapping[str, Any] | None = None,
) -> tuple[ExecutionPlan, dict[str, Any]]:
    """Build an ExecutionPlan from a rendered config, reusing running nodes.

    A reload passes the node objects that go on running: the plan holds those
    same objects, with their connections read again from the config.

    Args:
        tree: The rendered config.
        keep: Running nodes, by plan id, whose own settings did not change. They are
            reused as they are; their config is not read.
        update: Running nodes, by plan id, whose settings changed and that take a new
            config in place (``update_config``). They are reused, and the new
            validated config of each is returned for the caller to apply.

    Returns:
        (plan, the new config of each node in ``update``, by plan id).

    Raises:
        ConfigError: If the config is invalid. Reused nodes are left as they were.
    """
    ensure_nodes_loaded()
    keep = keep or {}
    update = update or {}

    expansion = expand(read_graph_lines(tree))
    builder = GraphBuilder()
    places: dict[str, Directive] = {}
    configs: dict[str, Any] = {}

    # First pass: build all plan nodes
    for planned in expansion.nodes:
        node_id = planned.path_id
        if node_id in keep:
            node = keep[node_id]
        elif node_id in update:
            node = update[node_id]
            configs[node_id] = node_config(planned.type, node_id, planned.directive, tree, planned.params)[1]
        else:
            node = make_node(planned, tree)
        builder.add_node(node)
        places[node_id] = planned.place

    # Second pass: each node line's connect directives become edges, now that every
    # node (and so every port) is known
    edge_lines = connect_lines(builder, expansion, tree)

    try:
        plan = builder.build()
    except PortTypeError as e:
        # A pass-through output's type is known only once every edge is: placed on
        # the connect line that made the edge
        index = builder.edges.index(e.edge)
        _, line, block = next(found for found in reversed(edge_lines) if found[0] <= index)
        raise _connect_error(line, block, e, tree) from e
    # A node's rate comes from its settings: check it here, on the node's line
    for node_id, node in plan.nodes.items():
        try:
            pull_rate_of(node_id, node, plan.wiring(node_id))
        except ValueError as e:
            raise config_error(places[node_id], str(e), code="rasl/rate", tree=tree) from e
    _log_plan_warnings(plan, places, tree)
    return plan, configs


def _log_plan_warnings(plan: ExecutionPlan, places: dict[str, Directive], tree: Rendered) -> None:
    """Log each node class's ``plan_warnings`` on its node's line, as ``config.warning``."""
    by_class: dict[type, list[str]] = {}
    for node_id, node in plan.nodes.items():
        by_class.setdefault(type(node), []).append(node_id)
    for node_class, node_ids in by_class.items():
        finder = getattr(node_class, "plan_warnings", None)
        if finder is None:
            continue
        # A warning hook must never stop a valid config from loading
        try:
            found = list(finder(plan, node_ids))
        except Exception as e:
            logger.error("plan_warnings_failed", node_class=node_class.__name__, error=repr(e))
            continue
        for warning in found:
            try:
                node_id, code, message = warning
                config_warning(places[node_id], message, code=code, tree=tree)
            except Exception as e:
                logger.error(
                    "plan_warnings_failed",
                    node_class=node_class.__name__,
                    warning=repr(warning),
                    error=repr(e),
                    expected="PlanWarning(node_id of one of its nodes, 'rasl/<name>', message)",
                )


EdgeLines = list[tuple[int, Directive, ConnectBlock]]
"""Where each connect line's edges start in ``GraphBuilder.edges``: (first edge index, the line, its block)."""


def connect_lines(
    builder: GraphBuilder, expansion: Expansion, tree: Rendered, *, skip_errors: bool = False
) -> EdgeLines:
    """Every node line's ``connect`` directives of ``expansion`` as edges of ``builder``, whose plan nodes are added.

    An error is placed on the connect line that asks for the connection (or, for an inner node's, on its owner's
    node line), and carries the graph's ConnectError. A line that reads an input of a node of a graph type waits
    until the lines filling that input are in: an input nothing fills leaves its readers unconnected.

    Args:
        builder: The graph being assembled, with every plan node of ``expansion`` added (``skip_errors``: those
            that build).
        expansion: The expanded graph lines.
        tree: The rendered config, for errors.
        skip_errors: Leave out a line that fails instead of raising, as an editor's view of a config that may not
            build does.

    Returns:
        Where each line's edges start in ``builder.edges``, in the order they were added.

    Raises:
        ConfigError: A connect line that does not parse or resolve (never with ``skip_errors``).
    """
    edge_lines: EdgeLines = []
    inputs = {node.path_id for node in expansion.nodes if node.kind == "input"}
    waiting: list[tuple[str, Directive, ConnectBlock, ConnectionDescriptor]] = []

    def add_edges(line: Directive, block: ConnectBlock, descriptor: ConnectionDescriptor) -> None:
        try:
            edge_lines.append((len(builder.edges), line, block))
            resolve_connections(builder, [descriptor], block.scope)
        except (KeyError, ValueError, TypeError) as e:
            if not skip_errors:
                raise _connect_error(line, block, e, tree) from e

    for block in expansion.connect_blocks:
        for line in children(block.directive, "connect"):
            try:
                descriptor = parse_connect_directive(line)
                source = _input_source(descriptor, block, inputs)
            except (KeyError, ValueError, TypeError) as e:
                if skip_errors:
                    continue
                raise _connect_error(line, block, e, tree) from e
            if source is None:
                add_edges(line, block, descriptor)
            else:
                waiting.append((source, line, block, descriptor))
    filled = True
    while filled:
        filled = False
        for entry in list(waiting):
            source, line, block, descriptor = entry
            if any(edge.target == source for edge in builder.edges):
                waiting.remove(entry)
                add_edges(line, block, descriptor)
                filled = True
    return edge_lines


def _input_source(descriptor: ConnectionDescriptor, block: ConnectBlock, inputs: set[str]) -> str | None:
    """The plan id of the input of a node of a graph type a connect line reads, or None
    when it reads anything else (or its source does not resolve: adding its edges says why)."""
    try:
        ref = parse_port_ref(descriptor.source)
        source = block.scope.source(ref).node if ref.node else None
    except (KeyError, ValueError):
        return None
    return source if source in inputs else None


def _connect_error(line: Directive, block: ConnectBlock, error: Exception, tree: Rendered) -> ConfigError:
    """A connect line's error, with the graph's ``ConnectError``: placed on that line, or,
    for an inner node's line, on its owner's node line, naming the inner line's place."""
    node_id = block.node
    message = error.args[0] if isinstance(error, KeyError) and error.args else str(error)
    if block.place is not None:
        message = f"{message} (at {line.origin.place.resolved_path}:{line_of(line)})"
    return config_error(
        block.place or line,
        f"Node '{node_id}': {message}",
        code="rasl/connect",
        tree=tree,
        connection=error if isinstance(error, ConnectError) else None,
    )


def parse_config(config_text: str) -> ExecutionPlan:
    """Parse config text and build an ExecutionPlan.

    Args:
        config_text: Configuration in knobly syntax.

    Returns:
        Compiled ExecutionPlan ready for Runtime.

    Raises:
        ConfigError: If parsing fails or config is invalid.
    """
    return build_plan(parse_document(config_text))[0]


def load_config(config_path: str | Path) -> ExecutionPlan:
    """Load config from file and build an ExecutionPlan.

    Args:
        config_path: Path to the configuration file.

    Returns:
        Compiled ExecutionPlan ready for Runtime.

    Raises:
        ConfigError: If loading or parsing fails.
        FileNotFoundError: If config file doesn't exist.
    """
    return build_plan(load_document(config_path))[0]
