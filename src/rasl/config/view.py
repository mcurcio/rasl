"""The graph as the config files write it, for the graph editor (rasl-6sr.2).

``describe_config`` reads the files (not the running graph) and lists each node and each
``connect`` line with where it is written, whether the editor may change it, and the
node's ports. Ports exist only on a built node (some depend on its settings: an sACN
source's universes, a Compose node's ports), so each node is built on its own; a node
that does not build is listed with its error and no ports, and the rest still are.

It also lists each node type written as a graph (``GraphTypeView``): its settings, ports,
the nodes and ``connect`` lines of its graph by local id, and the running graph's nodes of
that type; what an edit batch sent with the type's name edits (rasl-e1a.6).

Each node names its frame, the included file it is read in, and ``frames`` lists them
(``rasl.config.frames``, rasl-e1a.3): what the editor draws as boxes around nodes.

Each node of a graph type in the running graph carries its own inner graph (``InnerView``):
its inner nodes at every depth by path id, with this node's settings applied, their
``connect`` lines and the ports each node of a graph type reads through. What the editor
shows when it expands that one node in place (rasl-e1a.7); inner nodes are edited only by
editing the type's graph.

The view is what ``rasl.config.edit`` edits: its ``version`` is the one an edit batch
is made against.
"""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Any, Literal

from rasl.config.build import build_plan, connect_lines, make_node
from rasl.config.connect import parse_connect_directive
from rasl.config.document import (
    ConfigError,
    Directive,
    Rendered,
    children,
    include_chain,
    line_of,
    load_written,
    render_written,
    use_origin,
)
from rasl.config.expand import (
    GRAPH_INPUT_PORT,
    ExpandedNode,
    Expansion,
    NodeOfType,
    OutputTarget,
    expand,
    expand_as_written,
    expand_type,
    path_id,
)
from rasl.config.frames import Frame, frame_id, frames_of
from rasl.config.locks import lock_reason, statement_lock, version_of
from rasl.config.node_directive import SuppliedSettingsMissing
from rasl.config.structure import (
    ROUTING_KEYWORDS,
    GraphLines,
    GraphType,
    NodeLine,
    ParamTarget,
    parse_port_ref,
    read_graph_lines,
    required_settings,
)
from rasl.graph import GraphBuilder
from rasl.graph.node import BaseNode, ensure_nodes_loaded, get_inputs, get_outputs


@dataclass(frozen=True)
class PortView:
    """One port of a node.

    Attributes:
        name: The port's name.
        types: The payload type names it takes (an input) or emits (an output).
        min_count: Fewest elements; equal to ``max_count`` for a fixed count; None when
            unbounded below.
        max_count: Most elements; None when unbounded.
        components: Columns per element when known before the graph runs; else None.
        default: True for the node's default port in its group (what a connect line
            that names no port uses).
        refuses: An input's: the names of the types it refuses although ``types`` take them
            (``InputPortSpec.refuses``), each refused type's registered subclasses included;
            empty for an output.
        required_components: An input's own width, which every source of a known width must
            match whatever its type (``InputPortSpec.components``); None for an output or a port
            of any width. ``components`` may also give the width its types fix, which a source
            taken as it is need not have (a 4-wide ``hsbk`` at a generic colour port).
    """

    name: str
    types: tuple[str, ...]
    min_count: int | None
    max_count: int | None
    components: int | None
    default: bool
    refuses: tuple[str, ...]
    required_components: int | None


@dataclass(frozen=True)
class Place:
    """Where a line is written.

    Attributes:
        path: The file's resolved path.
        line: The line (1-indexed).
    """

    path: str
    line: int


@dataclass(frozen=True)
class Definition:
    """Where a setting's one value comes from, when it reads one ``$variable``.

    Attributes:
        kind: ``"variable"`` for a ``@set`` line, ``"parameter"`` for a snippet parameter
            (its value is the ``@use`` line's argument).
        name: The variable's name, without ``$``.
        values: Its values as written there.
        uses: How many lines read it (for a parameter, 1: this ``@use``).
        locked: Why the editor may not change it, or None when it may.
    """

    kind: str
    name: str
    values: str
    uses: int
    locked: str | None


@dataclass(frozen=True)
class SettingView:
    """One line of a node's block other than ``connect``.

    Attributes:
        key: The line's name.
        index: Its position among the node's lines of that key (0 for the first).
        values: Its values after variables are filled in, in canonical config text.
        written: Its values as the line writes them (``$rate``).
        locked: Why the editor may not change the line itself, or None when it may.
        definition: Where its value comes from when it reads one ``$variable``; else None.
        has_block: True when the line has a block of its own (``ports { ... }``), which
            the editor shows but does not edit.
    """

    key: str
    index: int
    values: str
    written: str
    locked: str | None
    definition: Definition | None
    has_block: bool


@dataclass(frozen=True)
class NodeView:
    """One node as written.

    Attributes:
        id: The node's id.
        type: Its type name as written.
        place: Where its ``node`` line is.
        locked: Why the editor may not change its line, or None when it may.
        values: The values written after its id (``srgb`` in ``node Color c srgb``).
        use: The ``@snippet`` whose ``@use`` made it, or None; such a node can be
            detached (``rasl.config.edit.Detach``).
        settings: Its block's lines other than ``connect``.
        inputs: Its input ports; empty when it does not build. For a node of a graph
            type, one per ``input`` line of its type (the first is the default).
        outputs: Its output ports; empty when it does not build. For a node of a graph
            type, one per ``output`` line of its type (the first is the default), with
            the types and counts of the inner port it reads.
        error: Why it does not build on its own, or None. For a node of a graph type,
            the first inner node's error, prefixed with that inner node's path id.
        plan_nodes: The plan ids it runs as (``rasl.config.expand``): ``(id,)`` for a
            plain node, every plan id under it for a node of a graph type (its inputs'
            and inner nodes', at every depth). What its live values and errors roll up from.
        frame: The id of the frame its line is read in (``rasl.config.frames``), or None
            in the root file and in a type's graph (a type's inner nodes are never framed).
        within: For an inner node (``InnerView.nodes``), the path id of the node of a
            graph type it sits in directly; else None.
        inner: For a node of a graph type in the running graph, its inner graph; else None.
    """

    id: str
    type: str
    place: Place
    locked: str | None
    values: str
    use: str | None
    settings: tuple[SettingView, ...]
    inputs: tuple[PortView, ...]
    outputs: tuple[PortView, ...]
    error: str | None
    plan_nodes: tuple[str, ...]
    frame: str | None = None
    within: str | None = None
    inner: InnerView | None = None


@dataclass(frozen=True)
class EdgeView:
    """One ``connect`` line.

    Attributes:
        target: The id of the node whose block holds the line (the receiver).
        source: The line's source, in config notation (``hue.out[0~3]``).
        port: The line's target port, in config notation, or None for the default.
        source_node: The node the source names; None when the text does not parse.
        source_port: The output port read: as written, else the source node's default;
            None when unknown.
        target_port: The input port written: as written, else the target's default;
            None when unknown.
        repeat: The line's ``repeat``, or None.
        repeat_until: The line's ``repeat_until``, or None.
        place: Where the line is.
        locked: Why the editor may not change the line, or None when it may.
    """

    target: str
    source: str
    port: str | None
    source_node: str | None
    source_port: str | None
    target_port: str | None
    repeat: int | None
    repeat_until: int | None
    place: Place
    locked: str | None


@dataclass(frozen=True)
class InnerPortView:
    """A port of a node of a graph type, and the inner node it goes through.

    Attributes:
        within: The path id of the node of a graph type the port belongs to.
        kind: ``"input"`` or ``"output"``.
        name: The port's name.
        node: The inner path id it goes through: an input's own plan node
            (``<node>/<input>``), or the inner node an output reads (itself perhaps a node
            of a graph type, whose own port ``port`` then leads further in).
        port: That inner node's port: ``in`` for an input, the output read for an output
            (its default when the ``output`` line names none); None when unknown.
    """

    within: str
    kind: Literal["input", "output"]
    name: str
    node: str
    port: str | None


@dataclass(frozen=True)
class InnerView:
    """The inner graph of one node of a graph type, as that node runs it.

    Lists are flat, not nested: one read reaches every depth.

    Attributes:
        nodes: Every inner node at every depth, by path id (``detail/smooth``): each
            input's plan node (type ``input``), each plain inner node with this node's
            settings applied, and each inner node of a graph type; ``within`` names the
            node each sits in directly. All are locked: they change only by editing the
            type's graph.
        edges: The inner ``connect`` lines, their ends by path id.
        ports: The ports of this node and of each inner node of a graph type, with the
            inner node each goes through.
    """

    nodes: tuple[NodeView, ...]
    edges: tuple[EdgeView, ...]
    ports: tuple[InnerPortView, ...]


@dataclass(frozen=True)
class ParamView:
    """One setting of a graph type: its ``param <name> <node>.<key> [<node>.<key> ...];`` line.

    Attributes:
        name: The setting's name, what a node of the type writes.
        targets: The inner settings it gives its value to (local ids), in written order.
        place: Where the line is.
        locked: Why the editor may not change the line, or None when it may.
        required: True when a node of the type must write it: a target feeds a setting
            its inner node's type requires and the type's graph gives none
            (``rasl.config.structure.required_settings``).
    """

    name: str
    targets: tuple[ParamTarget, ...]
    place: Place
    locked: str | None
    required: bool


@dataclass(frozen=True)
class GraphTypeView:
    """A node type written as a graph (``graph Name { ... }``), as the editor edits it.

    Attributes:
        name: The type's name.
        place: Where its ``graph`` line is.
        locked: Why the editor may not change its ``graph`` line, or None when it may.
        params: Its settings (``param`` lines), in written order.
        inputs: Its input ports, in written order (the first is the default). An input's
            types are those of the first inner port that reads it; none when nothing
            reads it or that node does not build.
        outputs: Its output ports, in written order (the first is the default), with the
            types and counts of the inner port each reads; none when that node does not
            build.
        nodes: Its graph's nodes by local id, with their settings as the type's graph
            writes them, from its graph expanded on its own (``expand_type``) and each plan
            node built on its own for its ports (no ``plan_nodes``: they run only as the
            inner nodes of each node of the type).
        edges: Its graph's ``connect`` lines; one reading an input has ``source_node``
            the input's name.
        used_by: The running graph's ids of the nodes of this type, and of types whose
            graph holds one (``GraphLines.used_by``).
        error: The first problem expanding its graph (a setting a node of another graph
            type in it does not have), else the first inner node's error prefixed with its
            local id, or None.
    """

    name: str
    place: Place
    locked: str | None
    params: tuple[ParamView, ...]
    inputs: tuple[PortView, ...]
    outputs: tuple[PortView, ...]
    nodes: tuple[NodeView, ...]
    edges: tuple[EdgeView, ...]
    used_by: tuple[str, ...]
    error: str | None


@dataclass(frozen=True)
class ConfigView:
    """The graph as the files write it.

    Attributes:
        path: The root config file.
        version: The files' version (``ConfigEditor.version``).
        nodes: Every node, in the order the graph lists them.
        edges: Every ``connect`` line, in the same order by node, then line.
        error: Why the whole config does not build, or None when it does (it is what
            would keep a reload from applying it). When the graph's lines themselves are
            wrong (``rasl.config.structure.read_graph_lines``), ``nodes``, ``edges`` and
            ``graph_types`` are empty.
        graph_types: Every node type written as a graph, in reading order.
        frames: The included files that hold the running graph's nodes, each after the
            frame it sits in (``rasl.config.frames``); the nodes name theirs.
    """

    path: str
    version: str
    nodes: tuple[NodeView, ...]
    edges: tuple[EdgeView, ...]
    error: ConfigError | None
    graph_types: tuple[GraphTypeView, ...] = ()
    frames: tuple[Frame, ...] = ()


def _place(directive: Directive) -> Place:
    return Place(str(directive.origin.place.resolved_path), line_of(directive))


_Shape = tuple[type | None, int | None]
"""An output port's payload type and width as the graph's connections resolve them (None where unknown)."""

_Shapes = Mapping[str, Mapping[str, _Shape]]
"""The shapes of each plan node's output ports, by plan id, then port name."""


def _shapes(
    builds: Mapping[str, tuple[BaseNode | None, str | None]], expansion: Expansion, tree: Rendered
) -> _Shapes:
    """Each built plan node's output ports through the graph's connections (``GraphBuilder.output_shapes``): the
    type and width a pass-through output carries (``PadRows``, ``Smooth``, a graph type's input), a width an
    ``output_counts`` hook gives. Lines that do not connect are left out; none when the graph cannot be followed."""
    builder = GraphBuilder()
    for node, _ in builds.values():
        if node is not None:
            builder.add_node(node)
    try:
        connect_lines(builder, expansion, tree, skip_errors=True)
        found = builder.output_shapes()
    except (ConfigError, KeyError, ValueError, TypeError):
        return {}
    shapes: dict[str, dict[str, _Shape]] = {}
    for (node_id, port), shape in found.items():
        shapes.setdefault(node_id, {})[port] = shape
    return shapes


def _ports(group: Any, shapes: Mapping[str, _Shape] | None = None) -> tuple[PortView, ...]:
    """The ports of ``group``; an output's type and width as ``shapes`` (its node's, by port) resolve them, where
    they do, else as its spec declares."""
    try:
        default = group.get_default()[0]
    except ValueError:
        default = None
    views = []
    for port in group:
        spec = port.spec
        if hasattr(spec, "produces"):
            resolved_out = spec.resolve_payload_types()
            types = (type_name(resolved_out[0]),) if resolved_out else (spec.type_name,)
            components = spec.known_components
            carried, width = (shapes or {}).get(port.name, (None, None))
            if carried is not None:
                types = (type_name(carried),)
            if width is not None:
                components = width
            refuses: tuple[str, ...] = ()
            required = None
        else:
            types = tuple(type_name(t) for t in spec.resolve_payload_types())
            components = spec.known_components
            refuses = _refused_names(spec.refuses)
            required = spec.components
        views.append(
            PortView(
                name=port.name,
                types=types,
                min_count=spec.min_count if spec.fixed_count is None else spec.fixed_count,
                max_count=spec.max_count if spec.fixed_count is None else spec.fixed_count,
                components=components,
                default=port.name == default,
                refuses=refuses,
                required_components=required,
            )
        )
    return tuple(views)


def _refused_names(refused: tuple[Any, ...]) -> tuple[str, ...]:
    """The registered names of the types in ``refused`` and of their subclasses, sorted (a port
    refuses a type's subclasses with it, ``InputPortSpec._refused``)."""
    if not refused:
        return ()
    from rasl.signal import get_payload_registry

    return tuple(
        sorted(
            name for name, cls in get_payload_registry().items() if any(issubclass(cls, r) for r in refused)
        )
    )


def _definition(line: Directive) -> Definition | None:
    """Where ``line``'s one value comes from, when it reads one ``$variable``."""
    if len(line.values) != 1 or not line.values[0].chain:
        return None
    resolution = line.values[0].chain[0]
    winner = resolution.winner
    if winner is None or winner.kind not in ("set", "parameter"):
        return None
    if winner.kind == "set":
        return Definition(
            kind="variable",
            name=winner.name,
            values=" ".join(value.text for value in winner.line.values),
            uses=len(winner.references()),
            locked=statement_lock(winner.line),
        )
    return Definition(
        kind="parameter",
        name=winner.name,
        values=" ".join(value.text for value in resolution.values),
        uses=1,
        locked=None,
    )


def _settings(directive: Directive) -> tuple[SettingView, ...]:
    """The node's block lines other than ``connect``, each with where its value comes from."""
    seen: dict[str, int] = {}
    views = []
    for child in children(directive):
        if child.name in ROUTING_KEYWORDS:
            continue
        index = seen.get(child.name, 0)
        seen[child.name] = index + 1
        written = child.written
        views.append(
            SettingView(
                key=child.name,
                index=index,
                values=" ".join(value.text for value in child.values),
                written=" ".join(value.text for value in written.values),
                locked=lock_reason(child),
                definition=_definition(child),
                has_block=child.block is not None,
            )
        )
    return tuple(views)


def _default_port(ports: tuple[PortView, ...]) -> str | None:
    return next((port.name for port in ports if port.default), None)


def _built(node: ExpandedNode, tree: Rendered) -> tuple[BaseNode | None, str | None]:
    """A plan node built on its own (never started), or why it does not build; neither for
    one of a type's graph that lacks only settings a ``param`` line feeds."""
    try:
        return make_node(node, tree), None
    except SuppliedSettingsMissing:
        return None, None
    except (ConfigError, ValueError, TypeError) as caught:
        return None, getattr(caught, "message", None) or str(caught)


def _node_view(
    line: NodeLine,
    inputs: tuple[PortView, ...],
    outputs: tuple[PortView, ...],
    error: str | None,
    plan_nodes: tuple[str, ...],
) -> NodeView:
    """One node line as the editor shows it, with its ports and error."""
    directive = line.directive
    origin = use_origin(directive.origin.via)
    return NodeView(
        id=line.id,
        type=line.type,
        place=_place(directive),
        locked=lock_reason(directive),
        values=" ".join(value.text for value in directive.values[2:]),
        use=origin.snippet if origin is not None else None,
        settings=_settings(directive),
        inputs=inputs,
        outputs=outputs,
        error=error,
        plan_nodes=plan_nodes,
    )


_Build = tuple[BaseNode | None, str | None]
"""A plan node built on its own: the node, or why it does not build."""

_Builds = dict[str, _Build]
"""Plan nodes built on their own, by plan id."""


def _built_view(
    line: NodeLine, build: _Build, plan_nodes: tuple[str, ...], shapes: Mapping[str, _Shape] | None = None
) -> NodeView:
    """A plain node's line as the editor shows it, with the ports of its plan node ``build`` (its outputs as
    ``shapes`` resolve them)."""
    built, error = build
    inputs = _ports(get_inputs(built)) if built is not None else ()
    outputs = _ports(get_outputs(built), shapes) if built is not None else ()
    return _node_view(line, inputs, outputs, error, plan_nodes)


def _plain_view(line: NodeLine, node: ExpandedNode, tree: Rendered) -> NodeView:
    """A plain node, built on its own for its ports."""
    return _built_view(line, _built(node, tree), (node.path_id,))


def _type_view(found: NodeOfType, builds: _Builds, shapes: _Shapes) -> NodeView:
    """A node of a graph type: an ordinary node with its type's inputs and outputs, from
    the plan nodes under it (``builds``) for the ports they read and for errors. Its error
    is the first required setting it misses, else the first of the plan nodes under it."""
    built: dict[str, BaseNode] = {}
    error: str | None = found.missing[0].message if found.missing else None
    for inner_id in found.inner:
        node, inner_error = builds[inner_id]
        if node is not None:
            built[inner_id] = node
        elif error is None and inner_error is not None:
            error = f"{inner_id}: {inner_error}"
    inputs: list[PortView] = []
    for index, (name, input_id) in enumerate(found.inputs.items()):
        node = built.get(input_id)
        port = next(iter(_ports(get_inputs(node))), None) if node is not None else None
        if port is not None:
            inputs.append(replace(port, name=name, default=index == 0))
    outputs = _output_ports(found.outputs, built, shapes, keep_unknown=False)
    return _node_view(found.line, tuple(inputs), outputs, error, found.inner)


def _output_ports(
    outputs: Mapping[str, OutputTarget], built: Mapping[str, BaseNode], shapes: _Shapes, *, keep_unknown: bool
) -> tuple[PortView, ...]:
    """The output ports of a node of a graph type, or of the type itself, by name in
    written order (the first is the default): each with the types and counts of the plan
    node's port it reads (``expand``'s ``OutputTarget``). One whose plan node does not
    build is kept with no types (``_unknown_port``) when ``keep_unknown``, else left out."""
    ports: list[PortView] = []
    for index, (name, target) in enumerate(outputs.items()):
        node = built.get(target.path_id)
        found = None
        if node is not None:
            read = _ports(get_outputs(node), shapes.get(target.path_id))
            port_name = target.port if target.port is not None else _default_port(read)
            found = next((p for p in read if p.name == port_name), None)
        if found is None and not keep_unknown:
            continue
        ports.append(replace(found or _unknown_port(name), name=name, default=index == 0))
    return tuple(ports)


def _inner_lock(within: str, type_name: str) -> str:
    """Why an inner node, or its line, cannot be edited where it is shown."""
    return f"is inside {within} (graph type {type_name}): edit the type's graph"


def _applied_settings(node: ExpandedNode, locked: str) -> tuple[SettingView, ...]:
    """An inner node's settings as it runs: its lines in the type's graph, with the values
    the node of a graph type gives (its ``param`` settings) in place of those keys."""
    given = {value.key for value in node.params}
    views = [replace(view, locked=locked) for view in _settings(node.directive) if view.key not in given]
    seen: dict[str, int] = {}
    for value in node.params:
        index = seen.get(value.key, 0)
        seen[value.key] = index + 1
        views.append(
            SettingView(
                key=value.key,
                index=index,
                values=" ".join(v.text for v in value.directive.values),
                written=" ".join(v.text for v in value.directive.written.values),
                locked=locked,
                definition=None,
                has_block=False,
            )
        )
    return tuple(views)


def _inner_view(found: NodeOfType, expansion: Expansion, builds: _Builds, shapes: _Shapes) -> InnerView:
    """The inner graph of the running graph's node of a graph type ``found``: every depth,
    by path id, from the plan nodes under it (``builds``)."""
    nodes: list[NodeView] = []
    edges: list[EdgeView] = []
    ports: list[InnerPortView] = []

    def built_ports(plan_id: str) -> tuple[tuple[PortView, ...], tuple[PortView, ...], str | None]:
        node, error = builds[plan_id]
        if node is None:
            return (), (), error
        return _ports(get_inputs(node)), _ports(get_outputs(node), shapes.get(plan_id)), None

    def walk(record: NodeOfType) -> None:
        locked = _inner_lock(record.id, record.type.name)
        local: list[NodeView] = []
        input_views: dict[str, NodeView] = {}
        for name, input_id in record.inputs.items():
            inputs, outputs, error = built_ports(input_id)
            planned = expansion.node(input_id)
            assert planned is not None  # the record names plan nodes
            input_views[name] = NodeView(
                id=input_id,
                type="input",
                place=_place(planned.directive),
                locked=locked,
                values="",
                use=None,
                settings=(),
                inputs=inputs,
                outputs=outputs,
                error=error,
                plan_nodes=(input_id,),
                within=record.id,
            )
            nodes.append(input_views[name])
            ports.append(InnerPortView(record.id, "input", name, input_id, GRAPH_INPUT_PORT))
        for line in record.type.nodes:
            inner_id = path_id(record.id, line.id)
            nested = expansion.of_type.get(inner_id)
            if nested is not None:
                view = replace(
                    _type_view(nested, builds, shapes),
                    id=inner_id,
                    locked=locked,
                    settings=tuple(replace(s, locked=locked) for s in _settings(line.directive)),
                    within=record.id,
                )
            else:
                planned = expansion.node(inner_id)
                assert planned is not None  # a plain inner node is a plan node
                inputs, outputs, error = built_ports(inner_id)
                view = replace(
                    _node_view(line, inputs, outputs, error, (inner_id,)),
                    id=inner_id,
                    locked=locked,
                    settings=_applied_settings(planned, locked),
                    within=record.id,
                )
            local.append(replace(view, id=line.id))
            nodes.append(view)
            if nested is not None:
                walk(nested)
        by_local = {view.id: view for view in local}
        for edge in _edges(local, record.type.nodes):
            source_port = edge.source_port
            if edge.source_node in input_views:
                source_port = _default_port(input_views[edge.source_node].outputs)
            edges.append(
                replace(
                    edge,
                    target=path_id(record.id, edge.target),
                    source_node=None if edge.source_node is None else path_id(record.id, edge.source_node),
                    source_port=source_port,
                    locked=locked,
                )
            )
        for output in record.type.outputs:
            port = output.port
            reader = by_local.get(output.node)
            if port is None and reader is not None:
                port = _default_port(reader.outputs)
            ports.append(
                InnerPortView(record.id, "output", output.name, path_id(record.id, output.node), port)
            )

    walk(found)
    return InnerView(nodes=tuple(nodes), edges=tuple(edges), ports=tuple(ports))


def describe_config(path: str | Path) -> ConfigView:
    """The graph as the files at ``path`` write it.

    Raises:
        ConfigError: If the files do not render (a syntax error): there is no graph to
            show. A config that renders but whose graph lines are wrong (an unknown
            directive, an id written twice) is described with no nodes and that
            ``error``; one that does not build is described, with ``error``.
        FileNotFoundError: If the file doesn't exist.
    """
    ensure_nodes_loaded()
    graph = load_written(path)
    tree = render_written(graph)
    version = version_of(graph)
    try:
        lines = read_graph_lines(tree)
        expansion = expand_as_written(lines)
    except ConfigError as caught:
        return ConfigView(path=str(Path(path)), version=version, nodes=(), edges=(), error=caught)

    builds: _Builds = {node.path_id: _built(node, tree) for node in expansion.nodes}
    shapes = _shapes(builds, expansion, tree)
    nodes = []
    chains = []
    for line in lines.nodes:
        found = expansion.of_type.get(line.id)
        if found is not None:
            view = replace(
                _type_view(found, builds, shapes), inner=_inner_view(found, expansion, builds, shapes)
            )
        else:
            assert expansion.node(line.id) is not None  # a plain node is its own plan node
            view = _built_view(line, builds[line.id], (line.id,), shapes.get(line.id))
        chain = include_chain(line.directive)
        chains.append(chain)
        nodes.append(replace(view, frame=frame_id(chain)))
    edges = _edges(nodes, lines.nodes)

    graph_types = tuple(_graph_type_view(graph_type, lines, tree) for graph_type in lines.types.values())

    try:
        build_plan(tree)
        whole_error = None
    except ConfigError as caught:
        whole_error = caught

    return ConfigView(
        path=str(Path(path)),
        version=version,
        nodes=tuple(nodes),
        edges=edges,
        error=whole_error,
        graph_types=graph_types,
        frames=frames_of(chains),
    )


def _graph_type_view(graph_type: GraphType, lines: GraphLines, tree: Rendered) -> GraphTypeView:
    """One graph type as the editor edits it: its graph expanded on its own
    (``expand_type``), each plan node built on its own for its ports and errors.

    Its graph's nodes keep their local ids and their settings as the type's graph writes
    them (no node of the type gives any); a node of another graph type in it shows that
    type's ports and the first error under it.
    """
    expanded = expand_type(lines, graph_type)
    expansion = expanded.expansion
    builds: _Builds = {node.path_id: _built(node, tree) for node in expansion.nodes}
    shapes = _shapes(builds, expansion, tree)
    nodes: list[NodeView] = []
    for line in graph_type.nodes:
        nested = expansion.of_type.get(line.id)
        if nested is not None:
            nodes.append(replace(_type_view(nested, builds, shapes), plan_nodes=()))
        else:
            nodes.append(_built_view(line, builds[line.id], (), shapes.get(line.id)))
    error = next((problem.message for problem in expanded.problems), None)
    if error is None:
        error = next((f"{node.id}: {node.error}" for node in nodes if node.error is not None), None)
    by_id = {node.id: node for node in nodes}
    edges = _edges(nodes, graph_type.nodes)

    inputs = []
    for index, port in enumerate(graph_type.inputs):
        reader = next((edge for edge in edges if edge.source_node == port.name), None)
        found = None
        if reader is not None and reader.target in by_id:
            found = next((p for p in by_id[reader.target].inputs if p.name == reader.target_port), None)
        inputs.append(replace(found or _unknown_port(port.name), name=port.name, default=index == 0))
    built = {plan_id: node for plan_id, (node, _) in builds.items() if node is not None}
    required = required_settings(graph_type.name, lines.types)

    return GraphTypeView(
        name=graph_type.name,
        place=_place(graph_type.directive),
        locked=lock_reason(graph_type.directive),
        params=tuple(
            ParamView(
                name=param.name,
                targets=param.targets,
                place=_place(param.directive),
                locked=lock_reason(param.directive),
                required=param.name in required,
            )
            for param in graph_type.params
        ),
        inputs=tuple(inputs),
        outputs=_output_ports(expanded.outputs, built, shapes, keep_unknown=True),
        nodes=tuple(nodes),
        edges=edges,
        used_by=lines.used_by(graph_type.name),
        error=error,
    )


def _unknown_port(name: str) -> PortView:
    """A port whose types and counts are not known (nothing built reads or feeds it)."""
    return PortView(
        name=name,
        types=(),
        min_count=None,
        max_count=None,
        components=None,
        default=False,
        refuses=(),
        required_components=None,
    )


def _edges(nodes: Sequence[NodeView], node_lines: Sequence[NodeLine]) -> tuple[EdgeView, ...]:
    """The ``connect`` lines of one graph's nodes (the running graph's or a type's), in
    node order, then line order; ``nodes`` are the views of ``node_lines``, by id."""
    built = {node.id: node for node in nodes}
    by_id = {line.id: line for line in node_lines}
    edges: list[EdgeView] = []
    for node in nodes:
        for line in children(by_id[node.id].directive, "connect"):
            values = [value.text for value in line.values]
            source = values[0] if values else ""
            port = values[1] if len(values) > 1 else None
            try:
                descriptor = parse_connect_directive(line)
                ref = parse_port_ref(descriptor.source)
                source_node = ref.node
                repeat = descriptor.repeat if descriptor.repeat > 1 else None
                repeat_until = descriptor.repeat_until
            except ValueError:
                ref, source_node, repeat, repeat_until = None, None, None, None
            source_port = ref.port if ref is not None else None
            if source_port is None and source_node in built:
                source_port = _default_port(built[source_node].outputs)
            target_port = None
            if port is not None:
                try:
                    target_port = parse_port_ref(port.replace("~", ":")).node
                except ValueError:
                    target_port = None
            else:
                target_port = _default_port(node.inputs)
            edges.append(
                EdgeView(
                    target=node.id,
                    source=source,
                    port=port,
                    source_node=source_node,
                    source_port=source_port,
                    target_port=target_port,
                    repeat=repeat,
                    repeat_until=repeat_until,
                    place=_place(line),
                    locked=lock_reason(line),
                )
            )
    return tuple(edges)


@dataclass(frozen=True)
class NodeTypeView:
    """A node type the palette offers.

    Attributes:
        name: The name a ``node`` line uses (the primary one).
        aliases: Other names it is registered under.
        summary: The first line of the class's docstring; empty without one.
        schema: The JSON Schema of its settings (``export_node_schemas``); None when the
            type has no config model.
    """

    name: str
    aliases: tuple[str, ...]
    summary: str
    schema: dict[str, Any] | None


def node_types() -> tuple[NodeTypeView, ...]:
    """Every registered node type, by primary name, sorted by name."""
    from rasl.graph.node.registry import export_node_schemas, get_node_registry

    ensure_nodes_loaded()
    schemas = export_node_schemas()
    names: dict[type, list[str]] = {}
    for name, cls in get_node_registry().items():
        names.setdefault(cls, []).append(name)
    views = []
    for cls, registered in names.items():
        # The name configs write: not the class name ("Color", not "ColorNode")
        primary = next((name for name in registered if not name.endswith("Node")), registered[0])
        schema = next((schemas[name] for name in registered if name in schemas), None)
        doc = (cls.__doc__ or "").strip().splitlines()
        views.append(
            NodeTypeView(
                name=primary,
                aliases=tuple(name for name in registered if name != primary),
                summary=doc[0].strip() if doc else "",
                schema=schema,
            )
        )
    return tuple(sorted(views, key=lambda view: view.name.lower()))


def preview_node(type_name: str, values: str = "", settings: tuple[tuple[str, str], ...] = ()) -> NodeView:
    """A node that is not in the config yet, built on its own to show its ports.

    Takes what ``AddNode`` takes. The node is never started.

    Raises:
        ConfigError: If the text does not parse.
    """
    from rasl.config.document import parse_document

    ensure_nodes_loaded()
    body = "".join(f"{key} {text};" for key, text in settings)
    line = f"node {type_name} preview" + (f" {values}" if values else "") + f" {{ {body} }}"
    tree = parse_document(f"graph {{ {line} }}")
    lines = read_graph_lines(tree)
    view = _plain_view(lines.nodes[0], expand(lines).nodes[0], tree)
    return replace(view, place=Place("", 0), values=values)


@dataclass(frozen=True)
class PayloadTypeView:
    """A registered payload type, and what a port of that type takes.

    Attributes:
        name: The name ports list it by (``PortView.types``).
        components: Columns per element it fixes, or None.
        takes: The names of the types a port of this type takes from an output as they are
            (``FramePayload.is_compatible_with``: itself and its descendants).
        coerces_from: The names of the types a port of this type takes by retyping them (its
            ancestors, ``FramePayload.coerces_from``). A port of several types retypes a source
            only when exactly one of them coerces from it (``InputPortSpec.coercion_target``).
            What the editor's connection hints use, with ``takes`` and ``PortView.refuses``.
    """

    name: str
    components: int | None
    takes: tuple[str, ...]
    coerces_from: tuple[str, ...]


def type_name(cls: Any) -> str:
    """The name a payload class is listed by: its domain when that is registered for it,
    else its first registered name, else its domain or class name."""
    from rasl.signal import get_payload_registry

    registry = get_payload_registry()
    domain = getattr(cls, "domain", None)
    if domain is not None and registry.get(domain) is cls:
        return domain
    for name, registered in registry.items():
        if registered is cls:
            return name
    return domain or getattr(cls, "__name__", str(cls))


def payload_types() -> tuple[PayloadTypeView, ...]:
    """Every registered payload type, with what a port of it takes as is and by retyping, sorted by name."""
    from rasl.signal import get_payload_registry

    ensure_nodes_loaded()
    registry = sorted(get_payload_registry().items())
    views = []
    for name, cls in registry:
        components = getattr(cls, "components", None)
        views.append(
            PayloadTypeView(
                name=name,
                components=components if isinstance(components, int) else None,
                takes=tuple(other_name for other_name, other in registry if cls.is_compatible_with(other)),
                coerces_from=tuple(other_name for other_name, other in registry if cls.coerces_from(other)),
            )
        )
    return tuple(views)
