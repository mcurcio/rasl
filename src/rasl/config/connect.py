"""Connection types, parsing and resolution for the config system.

The grammar of a port reference (``PortRef``, ``parse_port_ref``) is
``rasl.config.structure``'s.

This module provides:
- ConnectionDescriptor: Raw connection info from config (unresolved)
- parse_connect_directive: A ``connect`` directive as a ConnectionDescriptor
- resolve_connections: A node line's descriptors as edges of a GraphBuilder, through
  the names its scope gives (``ConnectScope``; ``rasl.config.expand`` makes each)
"""

from __future__ import annotations

from collections.abc import Sequence
from dataclasses import dataclass
from typing import Protocol

from rasl.config.document import Directive, arg_texts, children
from rasl.config.structure import PortRef, parse_port_ref
from rasl.graph import (
    ConnectKeyError,
    ConnectProblem,
    ConnectValueError,
    Endpoint,
    GraphBuilder,
    Slice,
)
from rasl.graph.node import get_inputs, get_outputs


class ConnectScope(Protocol):
    """The names one node line's ``connect`` lines may use, as plan ids."""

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
        """The receiving plan node and the input port ``port`` names (None: its default).

        For a node of a graph type: the input's plan node and its port ``in``; None names
        the first input.

        Raises:
            ConnectValueError: ``UNKNOWN_PORT``, when a node of a graph type has no input
                ``port`` (or no input at all).
        """
        ...


@dataclass(frozen=True)
class ConnectionDescriptor:
    """Raw connection info from config, before resolution.

    This is what BaseNode produces when parsing connect directives.
    ``resolve_connections`` turns these into edges using the nodes' ports.

    Attributes:
        source: Raw source string (e.g., "upstream", "upstream.port", "upstream[0:100]").
        target: Raw target string (e.g., "pixels", "pixels[0:]"), or None for default.
        repeat: Number of times to repeat this connection.
        repeat_until: If set, repeat the upstream payload until it reaches at least
            this many elements (computed at runtime based on payload shape).
    """

    source: str
    target: str | None
    repeat: int = 1
    repeat_until: int | None = None


def parse_connect_directive(directive: Directive) -> ConnectionDescriptor:
    """Parse a connect directive into a ConnectionDescriptor.

    This is called by BaseNode when processing its config directives.
    The descriptor contains raw strings that will be resolved by Graph.
    A slice the config writes as ``upstream[0~100]`` is the string
    ``"upstream[0:100]"`` there (see ``rasl.config.document.arg_text``).

    Args:
        directive: Connect directive from config.

    Returns:
        ConnectionDescriptor with raw source/target strings and repeat count.

    Raises:
        ValueError: If directive has no arguments.
    """
    args = arg_texts(directive)
    if not args:
        raise ValueError("connect requires at least one argument")

    source = args[0]
    target = args[1] if len(args) > 1 else None

    # Check for repeat in block
    repeat = 1
    for repeat_dir in children(directive, "repeat")[:1]:
        if repeat_dir.values:
            repeat = int(arg_texts(repeat_dir)[0])

    repeat_until: int | None = None
    for repeat_until_dir in children(directive, "repeat_until")[:1]:
        if repeat_until_dir.values:
            repeat_until = int(arg_texts(repeat_until_dir)[0])
            if repeat_until < 0:
                raise ValueError(f"repeat_until must be non-negative, got {repeat_until}")

    if repeat_until is not None and repeat > 1:
        raise ValueError("connect cannot specify both repeat and repeat_until")

    return ConnectionDescriptor(
        source=source,
        target=target,
        repeat=repeat,
        repeat_until=repeat_until,
    )


def resolve_connections(
    builder: GraphBuilder,
    descriptors: Sequence[ConnectionDescriptor],
    scope: ConnectScope,
) -> None:
    """Turn one node line's connect descriptors into edges of the graph.

    Called once every node has been added. The node owns its ports; the
    loader owns its connections: port names left out are the node's default
    ports, and a repeat becomes one edge per copy. ``scope`` turns the names the
    lines write into plan ids (``rasl.config.expand``): connect never learns about
    graph types.

    For repeat connections:
    - If source has no slice, uses source port's channel count as slice length
    - Target slices are offset by (repeat_index * slice_length)

    Args:
        builder: The graph being assembled, with every node already added.
        descriptors: What the node line's ``connect`` directives said.
        scope: The names those lines may use, and the plan node and port each line's
            target names.

    Raises:
        KeyError: If target or source node not found.
        ValueError: If port resolution fails.
        TypeError: If the graph refuses the connection's types.
    """
    nodes = builder.nodes

    for desc in descriptors:
        # The receiving plan node and port: a node of a graph type receives on the plan
        # node of the input the line names (its first input by default)
        written_port: str | None = None
        target_slice_base = None
        if desc.target:
            target_ref = parse_port_ref(desc.target)
            # Could be port name (no dot) parsed as node
            written_port = target_ref.node
            target_slice_base = target_ref.slice_
        target_node_id, resolved_port = scope.target(written_port)
        if target_node_id not in nodes:
            raise ConnectKeyError(
                ConnectProblem.UNKNOWN_NODE,
                f"Unknown target node '{target_node_id}'",
                source=Endpoint(""),
                target=Endpoint(target_node_id),
            )
        tgt_inputs = get_inputs(nodes[target_node_id])

        # Parse source reference
        target_end = Endpoint(target_node_id)
        try:
            source_ref = parse_port_ref(desc.source)
        except ValueError as error:
            raise ConnectValueError(
                ConnectProblem.BAD_REFERENCE, str(error), source=Endpoint(desc.source), target=target_end
            ) from error
        if not source_ref.node:
            raise ConnectValueError(
                ConnectProblem.BAD_REFERENCE,
                f"Source must specify a node: {desc.source}",
                source=Endpoint(desc.source),
                target=target_end,
            )

        # The written source as the plan node and port it reads
        source_ref = scope.source(source_ref)
        source_node_id = source_ref.node
        assert source_node_id is not None  # a scope keeps the node set
        source_end = Endpoint(source_node_id, source_ref.port, source_ref.slice_)
        if source_node_id not in nodes:
            raise ConnectKeyError(
                ConnectProblem.UNKNOWN_NODE,
                f"Unknown source node '{source_node_id}'",
                source=source_end,
                target=target_end,
            )

        source_node = nodes[source_node_id]
        src_outputs = get_outputs(source_node)

        # Resolve source port (use default if not specified)
        if source_ref.port:
            source_port = source_ref.port
        else:
            source_port, _ = src_outputs.get_default()
        source_end = Endpoint(source_node_id, source_port, source_ref.slice_)

        # Get source port spec for channel info
        src_spec = src_outputs.get(source_port)
        if src_spec is None:
            # The graph's own wording (GraphBuilder.connect), raised here because the
            # spec is read below, before the graph would see the port
            raise ConnectValueError(
                ConnectProblem.UNKNOWN_PORT,
                f"Node '{source_node_id}' has no output port '{source_port}'. "
                f"Available: {src_outputs.names}",
                source=source_end,
                target=target_end,
            )

        # Resolve target port (use default if not specified)
        if resolved_port is None:
            target_port, _ = tgt_inputs.get_default()
        else:
            target_port = resolved_port

        # If repeat is specified without explicit source/target slicing, treat it as
        # an implicit repeat of the entire upstream frame. The runtime will expand
        # the payload based on its (channels, elements) at runtime.
        if (
            (desc.repeat > 1 or desc.repeat_until is not None)
            and source_ref.slice_ is None
            and target_slice_base is None
        ):
            builder.connect(
                source_node_id,
                source_port,
                target_node_id,
                target_port,
                None,
                None,
                repeat=desc.repeat,
                repeat_until=desc.repeat_until,
            )
            continue

        target_end = Endpoint(target_node_id, target_port, target_slice_base)
        if desc.repeat_until is not None:
            raise ConnectValueError(
                ConnectProblem.BAD_REFERENCE,
                "repeat_until is only supported for implicit repeat connections "
                "(no source or target slicing)",
                source=source_end,
                target=target_end,
            )

        # A repeat with no target slice, or an open one, is one edge: the graph repeats the source slice and
        # sizes the copies from the source's count once every count is resolved (rasl-00l)
        source_slice = source_ref.slice_
        count = src_spec.spec.fixed_count
        if source_slice is not None and count is not None and source_slice.start >= count:
            raise ConnectValueError(
                ConnectProblem.SLICE_RANGE,
                f"Slice [{source_slice.start}:{'' if source_slice.end is None else source_slice.end}] "
                f"is out of range for port {source_node_id}.{source_port}, which has {count} elements",
                source=source_end,
                target=target_end,
            )
        if desc.repeat > 1 and (target_slice_base is None or target_slice_base.end is None):
            # An open target slice only says where the copies start
            builder.connect(
                source_node_id,
                source_port,
                target_node_id,
                target_port,
                source_slice,
                target_slice_base,
                repeat=desc.repeat,
            )
            continue

        # Determine source slice and length for repeat
        if source_slice and source_slice.end is not None:
            slice_length = source_slice.end - source_slice.start
        elif count is not None:
            # No end: the slice (or the whole port) runs to the port's last element. Keep
            # its start (rasl-pd0.11: [2~] of 4 elements is 2 elements from 2, not all 4)
            start = source_slice.start if source_slice is not None else 0
            slice_length = count - start
            if desc.repeat > 1:
                source_slice = Slice(start, count)
        else:
            slice_length = None

        if desc.repeat > 1 and slice_length is None:
            # Each copy would land on the same rows (rasl-pd0.10: overlapping edges
            # are refused), so say what is missing instead
            raise ConnectValueError(
                ConnectProblem.BAD_REFERENCE,
                f"repeat {desc.repeat} needs the length of {desc.source}: give the source "
                f"a slice with an end, or connect a port with a fixed count",
                source=source_end,
                target=target_end,
            )

        # Create edges (possibly multiple for repeat)
        for i in range(desc.repeat):
            # Calculate target slice with offset
            if desc.repeat > 1 and slice_length is not None:
                if target_slice_base is not None:
                    offset = i * slice_length
                    start = target_slice_base.start + offset
                    end = start + slice_length if target_slice_base.end is not None else None
                    target_slice = Slice(start=start, end=end)
                else:
                    # No target slice base - create one starting at offset
                    offset = i * slice_length
                    target_slice = Slice(start=offset, end=offset + slice_length)
            else:
                target_slice = target_slice_base

            builder.connect(
                source_node_id,
                source_port,
                target_node_id,
                target_port,
                source_slice,
                target_slice,
                repeat=1,
            )

