"""Live reload: turn a change to the config files into an update of the running plan.

A ``ConfigSession`` keeps the config as last loaded, and each plan node's print: its
line, its settings (with what a node of a graph type gives them) and its connections
(the plan node, port and rows each ``connect`` line reads), all printed (``NodePrint``).
``reload()`` loads the files again, prints every plan node of the new config
(``rasl.config.expand``) and compares the prints by plan id; that one comparison
decides what happens to each plan node:

- a plan node only in the new config is **added**; one only in the old is **removed**;
- a plan node whose own line changed (its type or positional values), or whose
  settings changed and that cannot take them in place (no ``update_config``, or a
  changed setting its class lists in ``restart_on_change``), is **restarted**: the
  running object is stopped and a new one is built and started;
- a plan node whose settings changed and whose class defines ``update_config`` is
  **updated** in place: it keeps running and is handed its new config;
- a plan node whose connections alone changed is **rerouted**: it keeps running
  and only the routing around it is rebuilt. Connections are compared as resolved,
  so moving a graph type's ``output`` line to another inner node reroutes every
  node that reads that output, and an outside ``connect`` into a node of a graph type
  counts as a connection of the input's plan node it fills;
- a node whose class sets ``restart_on_wiring_change`` and whose wiring (which of
  its ports have edges) changed, by its own ``connect`` lines or another node's,
  is **restarted**;
- every other node is untouched and keeps running.

A plan node is known by its plan id, so moving its lines around (or a graph type's
block to another file) changes nothing, and a changed ``@set`` variable or included
file shows up as changes to the nodes that read it. knobly's diff of the two renders
is only for people (``PlanUpdate.changes``, ``ignored``). A reload that fails for any reason changes nothing: the session keeps
the last good config, and the caller keeps the running plan.

``reload()`` only works the update out. The session goes on describing what is
running until the caller, having applied the update, says so with ``commit()``.

Example:
    >>> session = ConfigSession("config.conf")
    >>> runtime = Runtime(session.plan)
    >>> # ... later, after config.conf was edited:
    >>> update = session.reload()
    >>> if update is not None:
    ...     await runtime.request_update(update).wait()
    ...     if runtime.plan is update.plan:
    ...         session.commit(update)
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import Any

import structlog

from rasl.config.build import build_plan
from rasl.config.connect import ConnectScope, parse_connect_directive
from rasl.config.document import ConfigError, Directive, Rendered, children, load_document, print_directive
from rasl.config.expand import ConnectBlock, ExpandedNode, Expansion, expand
from rasl.config.node_directive import node_config
from rasl.config.settings import RuntimeSettings, UiSettings, runtime_settings, ui_settings
from rasl.config.structure import (
    GRAPH,
    ROUTING_KEYWORDS,
    in_running_graph,
    node_id_of,
    parse_port_ref,
    read_graph_lines,
)
from rasl.graph import ExecutionPlan
from rasl.graph.node import get_node_class
from rasl.runtime.plan_update import PlanUpdate

logger = structlog.get_logger()


@dataclass(frozen=True)
class ConnectionPrint:
    """One ``connect`` line of a plan node, as resolved.

    Attributes:
        source: The plan id its source resolves to (through a graph type's outputs).
        source_port: The source's output port as resolved; None for its default.
        rows: The source's slice as written (``[0~3]``), or "".
        rest: The line printed without its first value: target port, rows, repeat.
    """

    source: str
    source_port: str | None
    rows: str
    rest: str


@dataclass(frozen=True)
class NodePrint:
    """A plan node, printed: what a reload compares.

    Attributes:
        head: Its type and the values after its id (the id itself left out).
        settings: Its setting lines, printed with a node of a graph type's values in
            place of the inner lines they replace, in order.
        connections: Its ``connect`` lines, resolved, in order.
    """

    head: str
    settings: tuple[str, ...]
    connections: tuple[ConnectionPrint, ...]


def _node_key(directive: Directive) -> str | None:
    """knobly's key rule for rasl: a running graph's node is known by its id."""
    return node_id_of(directive) if in_running_graph(directive) else None


def _in_graph(directive: Directive) -> bool:
    """True for a line in a top-level ``graph`` block, unnamed or named, or such a block."""
    return directive.closest(lambda d: d.name == GRAPH and d.parent is None) is not None


def _renamed(directive: Directive, key: str) -> str:
    """``directive`` printed as if its name were ``key``."""
    return key + print_directive(directive)[len(directive.name) :]


def _connection(line: Directive, scope: ConnectScope) -> ConnectionPrint:
    """One ``connect`` line, as resolved through ``scope``. A line that does not resolve
    is printed as written; building the plan reports it."""
    first = line.values[0].text if line.values else ""
    rest = line.name + print_directive(line)[len(line.name) + 1 + len(first) :]
    try:
        ref = scope.source(parse_port_ref(parse_connect_directive(line).source))
    except (KeyError, ValueError):
        return ConnectionPrint(source=first, source_port=None, rows="", rest=rest)
    rows = ""
    if ref.slice_ is not None:
        rows = f"[{ref.slice_.start}~{'' if ref.slice_.end is None else ref.slice_.end}]"
    return ConnectionPrint(source=ref.node or "", source_port=ref.port, rows=rows, rest=rest)


def _receiver(line: Directive, block: ConnectBlock) -> str:
    """The plan node a ``connect`` line fills: its node, or, for a node of a graph type,
    the plan node of the input it names. A line whose target does not resolve is kept
    with its node (building the plan reports it)."""
    try:
        target = parse_connect_directive(line).target
        port = parse_port_ref(target).node if target else None
        return block.scope.target(port)[0]
    except (KeyError, ValueError):
        return block.node


def node_prints(expansion: Expansion) -> dict[str, NodePrint]:
    """Every plan node of ``expansion``, printed, by plan id."""
    connections: dict[str, list[ConnectionPrint]] = {}
    for block in expansion.connect_blocks:
        for line in children(block.directive, "connect"):
            connections.setdefault(_receiver(line, block), []).append(_connection(line, block.scope))
    prints: dict[str, NodePrint] = {}
    for node in expansion.nodes:
        directive = node.directive
        replaced = {param.key for param in node.params}
        settings = [
            print_directive(child)
            for child in children(directive)
            if child.name not in ROUTING_KEYWORDS and child.name not in replaced
        ]
        settings.extend(_renamed(param.directive, param.key) for param in node.params)
        prints[node.path_id] = NodePrint(
            head=" ".join([node.type, *(value.text for value in directive.values[2:])]),
            settings=tuple(settings),
            connections=tuple(connections.get(node.path_id, ())),
        )
    return prints


@dataclass(frozen=True)
class ReloadOutcome:
    """How the last attempt to reload the config ended.

    Attributes:
        ok: True if the config was reloaded and what changed now runs (or nothing a
            program reads had changed); False if the reload failed and the graph
            kept running as it was.
        at: When the attempt ended, in Unix seconds.
        error: Why it failed, as a message; None when ``ok``.
    """

    ok: bool
    at: float
    error: str | None = None


class ConfigSession:
    """A config file as last loaded, and the plan built from it.

    Attributes:
        path: The root config file.
        tree: The render of it that is running (knobly's rendered tree).
        plan: The plan built from that render.
        last_reload: How the last reload attempt ended, set by whatever reloads the
            session (``watch_config``); None until one is attempted.
        ui: The ``ui`` block's settings, as loaded (a change takes a restart).
        runtime: The ``runtime`` block's settings, as loaded (a change takes a restart).
    """

    def __init__(self, path: str | Path) -> None:
        """Load the config and build its plan.

        Raises:
            ConfigError: If the config is invalid.
            FileNotFoundError: If the file doesn't exist.
        """
        self.path = Path(path)
        self.tree: Rendered = load_document(self.path)
        self.ui: UiSettings = ui_settings(self.tree)
        self.runtime: RuntimeSettings = runtime_settings(self.tree)
        if self.runtime.transition:
            # Only the Rust runtime fades a reload; the setting is read so configs load in both
            logger.warning(
                "transition_not_supported",
                transition=str(self.runtime.transition),
                detail="this runtime applies every reload at once",
            )
        self.plan: ExecutionPlan = build_plan(self.tree)[0]
        self._prints = node_prints(expand(read_graph_lines(self.tree)))
        self._pending: tuple[Rendered, dict[str, NodePrint]] | None = None
        self._attempted: tuple[str, ...] = ()
        self.last_reload: ReloadOutcome | None = None

    @property
    def documents(self) -> tuple[str, ...]:
        """Every file of the running config: the root and the files it includes."""
        return tuple(self.tree.graph.documents)

    @property
    def watched(self) -> tuple[str, ...]:
        """The files whose change calls for a reload: the running config's, and
        those the last ``reload()`` read, which may include new or broken files
        that the running config does not."""
        return tuple(dict.fromkeys((*self.documents, *self._attempted)))

    def commit(self, update: PlanUpdate) -> None:
        """Record that ``update`` is now what runs.

        Call it once the runtime has applied the update. Until then the session
        describes the old config, so an update that was never applied is worked
        out again by the next ``reload()``.
        """
        pending = self._pending
        if pending is not None and pending[0] is update.tree:
            self._prints = pending[1]
        else:
            self._prints = node_prints(expand(read_graph_lines(update.tree)))
        self.tree = update.tree
        self.plan = update.plan

    def reload(self) -> PlanUpdate | None:
        """Load the files again and work out how the plan changes.

        The session itself is not changed (see ``commit``).

        Returns:
            The update to hand to the runtime, or None when knobly finds no change and
            every plan node prints as before (a comment, the layout, a quote style).
            An update with the running plan when only lines outside the graphs changed,
            or lines that print the same (a graph type's block moved to another file).

        Raises:
            ConfigError: If the config is now invalid.
            Exception: Whatever else building the new plan raises (an unknown
                node in a ``connect``, a duplicate id, ...). In every case the
                session, the plan and the running nodes are left as they were.
        """
        try:
            tree = load_document(self.path)
        except ConfigError as error:
            self._attempted = error.documents
            raise
        self._attempted = tuple(tree.graph.documents)
        # A bad settings block fails the reload, so the edit is reported now; the
        # settings themselves apply at the next restart
        ui_settings(tree)
        runtime_settings(tree)
        changes = self.tree.diff(tree, key=_node_key)
        expansion = expand(read_graph_lines(tree))
        prints = node_prints(expansion)
        old_prints = self._prints
        if not changes and prints == old_prints:
            self.tree = tree  # the same directives, at their new places in the files
            return None
        self._pending = (tree, prints)
        log = tuple(f"{change.kind} {change.address}" for change in changes)
        ignored = tuple(
            f"{change.kind} {change.address}"
            for change in changes
            if not _in_graph(change.before if change.kind in ("removed", "unknown") else change.after)
        )

        old_nodes = self.plan.nodes
        added = prints.keys() - old_prints.keys()
        removed = old_prints.keys() - prints.keys()
        restarted: set[str] = set()
        update: dict[str, Any] = {}
        rerouted: set[str] = set()
        old_expansion: list[Expansion] = []  # expanded once, if a node lists restart_on_change

        def rebuilt(node_id: str, running: Any, planned: ExpandedNode) -> bool:
            """Whether a setting ``running``'s class cannot take in place changed (``restart_on_change``)."""
            fixed = getattr(running, "restart_on_change", frozenset())
            if not fixed:
                return False
            if not old_expansion:
                old_expansion.append(expand(read_graph_lines(self.tree)))
            before = old_expansion[0].node(node_id)
            assert before is not None  # a print of the running config
            old = node_config(before.type, node_id, before.directive, self.tree, before.params)[1]
            new = node_config(planned.type, node_id, planned.directive, tree, planned.params)[1]
            return any(getattr(old, name) != getattr(new, name) for name in fixed)

        for node_id in prints.keys() & old_prints.keys():
            new, old = prints[node_id], old_prints[node_id]
            if new.head != old.head:
                restarted.add(node_id)
            elif new.settings != old.settings:
                running = old_nodes[node_id]
                planned = expansion.node(node_id)
                assert planned is not None  # every print is of a plan node
                if (
                    hasattr(running, "update_config")
                    and get_node_class(planned.type) is type(running)
                    and not rebuilt(node_id, running, planned)
                ):
                    update[node_id] = running
                else:
                    restarted.add(node_id)
            elif new.connections != old.connections:
                rerouted.add(node_id)

        if not (added or removed or restarted or update or rerouted):
            # Nothing a node reads changed: the running plan stands
            return PlanUpdate(plan=self.plan, tree=tree, changes=log, ignored=ignored)

        keep = {
            node_id: node
            for node_id, node in old_nodes.items()
            if node_id not in removed | restarted | update.keys()
        }

        plan, configs = build_plan(tree, keep=keep, update=update)
        # A node whose behaviour follows its wiring is restarted when its wiring
        # changed, whoever's connect line changed it (restart_on_wiring_change)
        rewired = {
            node_id
            for node_id, node in {**keep, **update}.items()
            if getattr(node, "restart_on_wiring_change", False)
            and self.plan.wiring(node_id) != plan.wiring(node_id)
        }
        if rewired:
            restarted |= rewired
            for node_id in rewired:
                keep.pop(node_id, None)
                update.pop(node_id, None)
            plan, configs = build_plan(tree, keep=keep, update=update)

        return PlanUpdate(
            plan=plan,
            tree=tree,
            added=tuple(sorted(added)),
            removed=tuple(sorted(removed)),
            restarted=tuple(sorted(restarted)),
            updated=configs,
            rerouted=tuple(sorted(rerouted - restarted - update.keys())),
            changes=log,
            ignored=ignored,
        )
