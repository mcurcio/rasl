"""Edit the config files from a program (the web UI's graph editor, rasl-6sr).

The editor changes the files, never the running graph: a batch of edits is applied to
the config as written (comments and layout kept), rendered and built as a dry run, and
saved only when that succeeds. The watcher then sees the files change and the running
graph follows by the usual reload (``rasl.config.reload``), as for an edit in a text
editor.

Edits name what to do, not text:

- ``AddNode``: a ``node`` line, placed next to the nodes it connects to, else in the frame
  it is added in (below);
- ``RemoveNode``: the node's line and every ``connect`` line that reads it
  (owner, 2026-11-16: "remove the connections with it");
- ``RenameNode``: the node's id and every ``connect`` line that reads it;
- ``Connect`` / ``Disconnect``: a ``connect`` line in the receiving node's block, where
  the config writes routing;
- ``SetSetting`` / ``RemoveSetting``: a line of a node's block (rasl-w18), or what it
  reads: its ``$variable``'s ``@set`` line, or the ``@use`` argument a snippet parameter
  takes (rasl-6sr.7, owner 2026-11-16: "change $name (N uses)" or "only here");
- ``SetNodeValues``: the values after a node's id (``node Color rgb srgb``);
- ``Detach``: a node made by ``@use``, written out in place of the ``@use`` line, so its
  lines can be edited one by one (rasl-6sr.7).

A batch edits one graph (rasl-e1a.6): the running graph, or, sent with ``graph_type``, the
graph of a node type written as a graph (``graph Name { ... }``). In a type's graph the
edits above name its nodes by their local ids, and these edit the type itself
(``TYPE_EDITS``, refused in a running-graph batch):

- ``AddPort`` / ``RemovePort`` / ``RenamePort``: an ``input`` or ``output`` line, and the
  ``connect`` lines through the port, outside (in the graphs that hold nodes of the
  type) and inside;
- ``SetParam`` / ``RemoveParam``: a ``param`` line (a setting of the type); removing one
  also removes that setting from every node of the type;
- ``RenameGraphType``: the ``graph`` line and every ``node`` line of the type;
- ``RemoveGraphType``: the ``graph`` line, alone in its batch, once no node is of the type.

Every node of the type follows such an edit: ``EditResult.nodes_of_type`` lists the
running graph's nodes a type batch changes, and the preview shows the lines it rewrites
in other files.

Where a new node goes (owner, 2026-11-16, approved): in the block of the nodes the batch
connects it to; after the last node it reads from, in the order the graph lists them;
else before the first node that reads from it; else at the end of the root file's
``graph`` block (of the type's block, in a type's graph). A node added from an output thus
lands right below that node, and the file reads in the order the signal flows. A node with
no connection goes where the user is working (rasl-e1a.14, owner 2026-11-30: "placed
\"intelligently\" based on the context"): sent with a ``frame``, at the end of the last
unnamed ``graph`` block in that frame's file; with none there (or a frame that names no
file), or no frame, the root file's last one; when that file has none, the first the
config reads.

A line read more than once (a file included twice) or written in a ``@snippet`` is
locked: an edit to it would change every place that reads it. Such edits are refused with the reason
(rasl-6sr.7 decides how they become editable).

Every call loads the files again. ``version`` names their content; an edit sent with
a version that no longer matches is refused (``EditConflict``), and knobly's lost-update
check refuses a save when a file changed between load and write.

Example:
    >>> editor = ConfigEditor("rasl.conf")
    >>> result = editor.apply(
    ...     [AddNode("Smooth", "smooth"), Connect("hue_ramp", "smooth")],
    ...     base_version=editor.version(),
    ... )
    >>> result.ok, result.diff  # doctest: +SKIP
"""

from __future__ import annotations

import difflib
import re
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Final, Literal

from rasl.config.build import build_plan
from rasl.config.document import (
    BadText,
    ConfigError,
    Directive,
    LostUpdate,
    OriginStep,
    Statement,
    UseOrigin,
    WrittenGraph,
    changed_shipped,
    children,
    config_text,
    edit_error,
    include_chain,
    load_written,
    print_directive,
    render_written,
    save_written,
    shipped_spec,
    use_origin,
)
from rasl.config.frames import frame_id
from rasl.config.locks import lock_reason, statement_lock, version_of
from rasl.config.structure import (
    ROUTING_KEYWORDS,
    WRITTEN_ID,
    GraphType,
    NodeLine,
    PortRef,
    built_in_type,
    node_id_of,
    parse_port_ref,
    read_graph_lines,
)


@dataclass(frozen=True)
class AddNode:
    """Add a node: ``node <type> <id> [values];``.

    Attributes:
        type: The node type, as the config names it (``Waveform``, ``Color``).
        id: The new node's id; unique in the graph.
        values: Values after the id, as config text (``"rgb"`` for ``node Color c rgb``);
            empty for none.
        settings: The node's block, as ``(key, values)`` pairs of config text, in order
            (``("fps", "30")`` writes ``fps 30;``).
        frame: The frame (``rasl.config.frames.Frame.id``) the node is added in, for
            placing a node with no connection; None for the root file. Unused in a
            type's graph.
    """

    type: str
    id: str
    values: str = ""
    settings: tuple[tuple[str, str], ...] = ()
    frame: str | None = None


@dataclass(frozen=True)
class RemoveNode:
    """Remove a node's line and every ``connect`` line that reads from it.

    Attributes:
        id: The node to remove.
    """

    id: str


@dataclass(frozen=True)
class RenameNode:
    """Give a node a new id, and rewrite every ``connect`` line that reads from it.

    Attributes:
        id: The node's id now.
        new_id: Its new id; unique in the graph.
    """

    id: str
    new_id: str


@dataclass(frozen=True)
class Connect:
    """Add ``connect <source> [<port>];`` to the target node's block.

    Attributes:
        source: What is read, in config notation: ``node``, ``node.port``,
            ``node[0~3]``, ``node.port[0~3]``.
        target: The id of the node that receives.
        port: The input port, in config notation (``pixels``, ``pixels[0~]``); None for
            the node's default input.
        repeat: Copies of the source written back to back; None for one.
        repeat_until: Rows to fill by repeating the source; None for no fill.
    """

    source: str
    target: str
    port: str | None = None
    repeat: int | None = None
    repeat_until: int | None = None


@dataclass(frozen=True)
class Disconnect:
    """Remove the ``connect`` line in the target's block that reads ``source`` [into ``port``].

    ``source`` and ``port`` match the line's values as the config writes them
    (``hue.out[0~3]``), after variables are filled in.

    Attributes:
        source: The line's first value.
        target: The id of the node whose block holds the line.
        port: The line's second value; None for a line with only a source.
    """

    source: str
    target: str
    port: str | None = None


@dataclass(frozen=True)
class SetSetting:
    """Set a line of a node's block, ``<key> <values>;``, or what that line reads.

    A line is known by its key and, for a key written more than once (``fill``), its
    position among the node's lines of that key.

    Attributes:
        node: The node's id.
        key: The line's name (``fps``).
        values: Its new values, as config text.
        index: Which line of that key (0 for the first). One past the last adds a line
            (before the node's ``connect`` lines).
        scope: ``"line"`` writes ``values`` on the line itself, replacing any
            ``$variable`` it reads with the value ("only here"). ``"definition"`` writes
            them where the line's one value comes from: the ``@set`` line of the
            ``$variable`` (every use changes), or, for a snippet parameter, the ``@use``
            line's argument.
    """

    node: str
    key: str
    values: str
    index: int = 0
    scope: str = "line"


@dataclass(frozen=True)
class RemoveSetting:
    """Remove a line of a node's block.

    Attributes:
        node: The node's id.
        key: The line's name.
        index: Which line of that key (0 for the first).
    """

    node: str
    key: str
    index: int = 0


@dataclass(frozen=True)
class SetNodeValues:
    """Set the values written after a node's id (``rgb`` in ``node Color c rgb``).

    Attributes:
        node: The node's id.
        values: The new values, as config text; empty for none.
    """

    node: str
    values: str


@dataclass(frozen=True)
class Detach:
    """Write out every node a ``@use`` line makes, in place of that line.

    The nodes keep their ids, settings and connections; the ``@use`` line goes, and the
    ``@snippet`` stays. Comments inside the snippet are not copied.

    Attributes:
        node: The id of a node the ``@use`` line makes.
    """

    node: str


@dataclass(frozen=True)
class AddPort:
    """Add a port to the graph type being edited: ``input <name>;`` or
    ``output <name> <source>;``.

    Attributes:
        kind: ``"input"`` or ``"output"``.
        name: The port's name; not one of the type's ports of that kind (nor, for an
            input, one of its graph's node ids).
        source: For an output, what it reads in the type's graph: ``node`` or
            ``node.port``; None for an input.
    """

    kind: Literal["input", "output"]
    name: str
    source: str | None = None


@dataclass(frozen=True)
class RemovePort:
    """Remove a port of the graph type being edited, and every ``connect`` line through it.

    Those are: for an input, the outside lines into it (for the type's default input,
    its first, also the lines that name no port) and the type's inner lines that read
    it; for an output, the outside lines that read ``<node>.<port>`` from a node of the
    type and, for its default output (its first), ``<node>``.

    Attributes:
        name: The port's name.
    """

    name: str


@dataclass(frozen=True)
class RenamePort:
    """Rename a port of the graph type being edited, and every line naming it explicitly:
    outside ``connect`` lines (``connect left.raw``, ``connect x frame``) and ``output``
    lines of other types' graphs, and inside, the lines reading an input.

    Attributes:
        name: The port's name now.
        new_name: Its new name; not one of the type's ports of that kind.
    """

    name: str
    new_name: str


@dataclass(frozen=True)
class SetParam:
    """Add or change a setting of the graph type being edited: ``param <name> <node>.<key>;``.

    An existing ``param`` line of that name is replaced whole, so a fan-out line
    (``param <name> <node>.<key> <node>.<key> ...;``) becomes the one target given; else a
    new one is written. Fan-out lines are written in the config text.

    Attributes:
        name: The setting's name, what a node of the type writes.
        node: The inner node it gives its value to (a local id of the type's graph).
        key: That inner node's setting key.
    """

    name: str
    node: str
    key: str


@dataclass(frozen=True)
class RemoveParam:
    """Remove a setting of the graph type being edited: its ``param`` line, and the
    ``<name> ...;`` line of every node of the type that sets it.

    Attributes:
        name: The setting's name.
    """

    name: str


@dataclass(frozen=True)
class RenameGraphType:
    """Rename the graph type being edited: its ``graph`` line and every ``node <Name> ...``
    line of the type (in the running graph and in other types' graphs).

    Attributes:
        new_name: The type's new name; not another type's, nor a built-in node type's.
    """

    new_name: str


@dataclass(frozen=True)
class RemoveGraphType:
    """Remove the graph type being edited; refused while any node is of this type."""


Edit = (
    AddNode
    | RemoveNode
    | RenameNode
    | Connect
    | Disconnect
    | SetSetting
    | RemoveSetting
    | SetNodeValues
    | Detach
    | AddPort
    | RemovePort
    | RenamePort
    | SetParam
    | RemoveParam
    | RenameGraphType
    | RemoveGraphType
)
"""One edit of a batch."""

TYPE_EDITS: Final[tuple[type, ...]] = (
    AddPort,
    RemovePort,
    RenamePort,
    SetParam,
    RemoveParam,
    RenameGraphType,
    RemoveGraphType,
)
"""The edits of a graph type itself: only in a batch sent with the type's name (``graph_type``)."""


class EditRefused(Exception):
    """An edit that cannot be made: an unknown node, a locked line, bad text.

    Attributes:
        index: Position of the edit in its batch.
        message: Why.
    """

    def __init__(self, index: int, message: str) -> None:
        self.index = index
        self.message = message
        super().__init__(f"Edit {index + 1}: {message}")


class EditConflict(Exception):
    """The files changed since the version the edits were made against."""


@dataclass(frozen=True)
class FileChange:
    """One file an edit batch changes.

    Attributes:
        path: The file's resolved path.
        before: Its text now.
        after: Its text with the batch applied.
    """

    path: str
    before: str
    after: str

    def diff(self) -> str:
        """The change as a unified diff, three lines of context."""
        return "".join(
            difflib.unified_diff(
                self.before.splitlines(keepends=True),
                self.after.splitlines(keepends=True),
                fromfile=self.path,
                tofile=self.path,
            )
        )


@dataclass(frozen=True)
class EditResult:
    """What a batch of edits does, or why it cannot be saved.

    Attributes:
        ok: True when the batch applies and the edited config builds.
        changes: The files the batch changes, in the order the config reads them.
        error: Why the edited config does not build (placed in the edited text);
            None when ``ok``.
        version: The version of the files after the call: the saved files' when
            ``apply`` saved, else the version the batch was made against.
        saved: Paths written; empty for a preview or a refused batch.
        nodes_of_type: For a batch on a graph type's graph, the running graph's ids of
            the nodes of that type (and of types whose graph holds one) the batch
            changes; () for a batch on the running graph, or one that changes nothing.
    """

    ok: bool
    changes: tuple[FileChange, ...]
    error: ConfigError | None
    version: str
    saved: tuple[str, ...] = ()
    nodes_of_type: tuple[str, ...] = ()

    @property
    def diff(self) -> str:
        """Every changed file's unified diff, one after another."""
        return "".join(change.diff() for change in self.changes)


class ConfigEditor:
    """Applies edit batches to the config files at one path.

    Holds no state but the path: every call loads the files again.

    Args:
        path: The root config file (the one ``rasl`` was started with).
    """

    def __init__(self, path: str | Path) -> None:
        self.path = Path(path)

    def version(self) -> str:
        """The version of the files now on disk (a hash of their paths and texts)."""
        return version_of(load_written(self.path))

    def preview(self, edits: Sequence[Edit], base_version: str, graph_type: str | None = None) -> EditResult:
        """Apply ``edits`` to a copy and check it; write nothing.

        ``graph_type`` names the graph the batch edits: None for the running graph, else
        that graph type's graph (``_Batch``).

        Raises:
            EditConflict: If the files are no longer at ``base_version``.
            EditRefused: If an edit cannot be made.
        """
        graph = self._load(base_version)
        changes, error, nodes_of_type = self._apply(graph, edits, graph_type)
        return EditResult(
            ok=error is None, changes=changes, error=error, version=base_version, nodes_of_type=nodes_of_type
        )

    def apply(self, edits: Sequence[Edit], base_version: str, graph_type: str | None = None) -> EditResult:
        """Apply ``edits``, check the result, and save the files when it builds.

        ``graph_type`` names the graph the batch edits, as for ``preview``. Nothing is
        written when the edited config does not build: ``ok`` is False and ``error`` says
        why.

        Raises:
            EditConflict: If the files are no longer at ``base_version``, or changed on
                disk while the batch was being applied.
            EditRefused: If an edit cannot be made.
        """
        graph = self._load(base_version)
        changes, error, nodes_of_type = self._apply(graph, edits, graph_type)
        if error is not None or not changes:
            return EditResult(
                ok=error is None,
                changes=changes,
                error=error,
                version=base_version,
                nodes_of_type=nodes_of_type,
            )
        try:
            saved = save_written(graph)
        except LostUpdate as lost:
            raise EditConflict(f"Changed on disk while saving: {', '.join(lost.paths)}") from lost
        return EditResult(
            ok=True,
            changes=changes,
            error=None,
            version=version_of(graph),
            saved=tuple(saved),
            nodes_of_type=nodes_of_type,
        )

    def _load(self, base_version: str) -> WrittenGraph:
        graph = load_written(self.path)
        if version_of(graph) != base_version:
            raise EditConflict("The config files changed since this edit was made; reload them")
        return graph

    def _apply(
        self, graph: WrittenGraph, edits: Sequence[Edit], graph_type: str | None
    ) -> tuple[tuple[FileChange, ...], ConfigError | None, tuple[str, ...]]:
        removal = next((i for i, edit in enumerate(edits) if isinstance(edit, RemoveGraphType)), None)
        if removal is not None and len(edits) != 1:
            raise EditRefused(removal, "RemoveGraphType is the only edit of its batch")
        nodes_of_type: tuple[str, ...] = ()
        scope = graph_type
        for index, edit in enumerate(edits):
            batch = _Batch(graph, edits, index, scope)
            if index == 0 and graph_type is not None:
                nodes_of_type = batch.lines.used_by(graph_type)
            batch.apply(edit)
            _refuse_shipped_changes(graph, index)
            if isinstance(edit, RenameGraphType):
                scope = edit.new_name
        changes = tuple(
            FileChange(path, document.saved_text, document.text)
            for path, document in graph.documents.items()
            if document.text != document.saved_text
        )
        if not changes:
            nodes_of_type = ()
        try:
            build_plan(render_written(graph))
        except ConfigError as error:
            return changes, error, nodes_of_type
        return changes, None, nodes_of_type


def _refuse_shipped_changes(graph: WrittenGraph, index: int) -> None:
    """Refuse the edit at ``index`` when it changed a graph file shipped with rasl.

    The lock rule (``statement_lock``) refuses most such edits at the line they touch;
    this catches any edit that reaches a shipped file another way.
    """
    shipped = changed_shipped(graph)
    if shipped:
        raise EditRefused(
            index, f"It would change {shipped_spec(shipped[0])}, a graph file shipped with rasl"
        )


class _Batch:
    """One edit applied to the written config, with the batch around it for placement.

    A batch edits one graph: the running graph (``graph_type`` None) or one graph type's
    graph. Node edits name that graph's ids (local ids in a type's graph), a new node is
    placed in that graph's block, and the readers of a node are that graph's ``connect``
    lines.
    """

    def __init__(
        self, graph: WrittenGraph, edits: Sequence[Edit], index: int, graph_type: str | None
    ) -> None:
        self.graph = graph
        self.edits = edits
        self.index = index
        try:
            self.lines = read_graph_lines(render_written(graph))
        except ConfigError as error:
            raise EditRefused(index, f"The config does not load: {error.message}") from error
        self.graph_type: GraphType | None = None
        node_lines = self.lines.nodes
        if graph_type is not None:
            found = self.lines.types.get(graph_type)
            if found is None:
                raise self.refuse(f"No graph type '{graph_type}' in the config")
            self.graph_type = found
            node_lines = found.nodes
        self.nodes: dict[str, Directive] = {line.id: line.directive for line in node_lines}

    @property
    def where(self) -> str:
        """The graph the batch edits, for a message."""
        return "the graph" if self.graph_type is None else f"graph {self.graph_type.name}"

    def refuse(self, message: str) -> EditRefused:
        """An ``EditRefused`` for this edit."""
        return EditRefused(self.index, message)

    def apply(self, edit: Edit) -> None:
        """Apply one edit to the written config."""
        if isinstance(edit, TYPE_EDITS) and self.graph_type is None:
            raise self.refuse(f"{type(edit).__name__} works on a graph type: send it with graphType")
        match edit:
            case AddNode():
                self.add_node(edit)
            case RemoveNode(node_id):
                self.remove_node(node_id)
            case RenameNode(node_id, new_id):
                self.rename_node(node_id, new_id)
            case Connect():
                self.connect(edit)
            case Disconnect():
                self.disconnect(edit)
            case SetSetting():
                self.set_setting(edit)
            case RemoveSetting(node_id, key, index):
                self.remove_setting(node_id, key, index)
            case SetNodeValues(node_id, values):
                self.set_node_values(node_id, values)
            case Detach(node_id):
                self.detach(node_id)
            case AddPort():
                self.add_port(edit)
            case RemovePort(name):
                self.remove_port(name)
            case RenamePort(name, new_name):
                self.rename_port(name, new_name)
            case SetParam():
                self.set_param(edit)
            case RemoveParam(name):
                self.remove_param(name)
            case RenameGraphType(new_name):
                self.rename_graph_type(new_name)
            case RemoveGraphType():
                self.remove_graph_type()

    # -- lookups ---------------------------------------------------------------------

    def node(self, node_id: str) -> Directive:
        """The rendered ``node`` directive of ``node_id`` in the graph the batch edits."""
        if node_id not in self.nodes:
            raise self.refuse(f"No node '{node_id}' in {self.where}")
        return self.nodes[node_id]

    def editable(self, directive: Directive, what: str) -> Statement:
        """The line ``directive`` is written on, when an edit there changes only it."""
        reason = lock_reason(directive)
        if reason is not None:
            raise self.refuse(f"{what} {reason}; it is locked")
        return directive.written

    def readers(self, node_id: str) -> list[Directive]:
        """Every rendered ``connect`` line in the graph that reads from ``node_id``."""
        found = []
        for directive in self.nodes.values():
            for line in children(directive, "connect"):
                if line.values and _source_node(_canonical(line.values[0])) == node_id:
                    found.append(line)
        return found

    def check_new_id(self, node_id: str) -> None:
        """Refuse an id that is malformed or already taken."""
        if not WRITTEN_ID.match(node_id):
            raise self.refuse(f"'{node_id}' is not a node id: letters, digits and _, not first a digit")
        if node_id in self.nodes:
            raise self.refuse(f"A node '{node_id}' already exists")
        if self.graph_type is not None and any(port.name == node_id for port in self.graph_type.inputs):
            raise self.refuse(
                f"graph {self.graph_type.name} has an input '{node_id}'; give the node another id"
            )

    # -- edits -----------------------------------------------------------------------

    def add_node(self, edit: AddNode) -> None:
        self.check_new_id(edit.id)
        head = f"node {edit.type} {edit.id}" + (f" {edit.values}" if edit.values else "")
        if edit.settings:
            body = "".join(f"    {key} {values};\n" for key, values in edit.settings)
            line = f"{head} {{\n{body}}}"
        else:
            line = f"{head};"
        try:
            self.place(edit.id, line, edit.frame)
        except BadText as error:
            raise self.refuse(edit_error(error, line).message) from error

    def place(self, node_id: str, line: str, frame: str | None) -> None:
        """Insert ``line`` by the placement rule (module docstring)."""
        upstream: set[str] = set()
        downstream: set[str] = set()
        for edit in self.edits:
            if isinstance(edit, Connect):
                source = _source_node(edit.source)
                if edit.target == node_id and source is not None:
                    upstream.add(source)
                elif source == node_id:
                    downstream.add(edit.target)
        order = list(self.nodes)
        before = [n for n in order if n in upstream]
        after = [n for n in order if n in downstream]
        if before:
            self.editable(self.nodes[before[-1]], f"Node '{before[-1]}'").insert_after(config_text(line))
        elif after:
            self.editable(self.nodes[after[0]], f"Node '{after[0]}'").insert_before(config_text(line))
        else:
            self.add_to_block(line, frame)

    def add_to_block(self, line: str, frame: str | None = None) -> None:
        """Add ``line`` at the end of the block of the graph the batch edits: the type's
        block, or for the running graph the last unnamed ``graph`` block in ``frame``'s file;
        when that file has none (or ``frame`` is None or names no file), the root file's
        last; when the root file has none either, the first block the config reads."""
        if self.graph_type is None:

            def in_file(wanted: str | None) -> list[Directive]:
                return [block for block in self.lines.blocks if frame_id(include_chain(block)) == wanted]

            found = in_file(frame) or in_file(None)
            block = found[-1] if found else self.lines.blocks[0]
            graph_line = self.editable(block, "The graph block")
        else:
            graph_line = self.editable(self.graph_type.directive, f"The line 'graph {self.graph_type.name}'")
        assert graph_line.block is not None  # a rendered graph block has one
        graph_line.block.add_statements(config_text(line))

    def remove_node(self, node_id: str) -> None:
        if self.graph_type is not None:
            naming = [
                f"setting '{p.name}'"
                for p in self.graph_type.params
                if any(t.node == node_id for t in p.targets)
            ] + [f"output '{o.name}'" for o in self.graph_type.outputs if o.node == node_id]
            if naming:
                raise self.refuse(
                    f"Node '{node_id}' is named by the {', '.join(naming)} of graph {self.graph_type.name}: "
                    "remove the setting or port first"
                )
        statement = self.editable(self.node(node_id), f"Node '{node_id}'")
        lines = [
            self.editable(line, f"The connect line in node '{node_id_of(line.parent)}'")
            for line in self.readers(node_id)
            if line.parent is not None and node_id_of(line.parent) != node_id
        ]
        for line in lines:
            line.remove()
        statement.remove()

    def rename_node(self, node_id: str, new_id: str) -> None:
        self.check_new_id(new_id)
        directive = self.node(node_id)
        self.editable(directive, f"Node '{node_id}'")
        id_value = directive.values[0 if len(directive.values) == 1 else 1]
        values = []
        for line in self.readers(node_id):
            self.editable(line, f"The connect line in node '{node_id_of(line.parent)}'")
            value = line.values[0].written
            if value is None or value.kind == "reference":
                raise self.refuse(f"A connect line reads '{node_id}' through a variable; it is locked")
            values.append(value)
        if self.graph_type is not None:
            # The type's param and output lines name its inner nodes too: <node>.<key> (each
            # target i of a param at value 1 + i), <node>[.<port>]
            for param in self.graph_type.params:
                for index, target in enumerate(param.targets):
                    if target.node == node_id:
                        values.append(self.written_value(param.directive, 1 + index, "The line 'param'"))
            for output in self.graph_type.outputs:
                if output.node == node_id:
                    values.append(self.written_value(output.directive, 1, "The line 'output'"))
        if id_value.written is None or id_value.written.kind == "reference":
            raise self.refuse(f"Node '{node_id}' takes its id from a variable; it is locked")
        id_value.written.set(config_text(new_id))
        for value in values:
            value.set(config_text(re.sub(rf"^{re.escape(node_id)}\b", new_id, value.text)))

    def connect(self, edit: Connect) -> None:
        if edit.repeat is not None and edit.repeat_until is not None:
            raise self.refuse("A connection takes repeat or repeat_until, not both")
        line = f"connect {edit.source}" + (f" {edit.port}" if edit.port else "")
        if edit.repeat is not None:
            line += f" {{\n    repeat {edit.repeat};\n}}"
        elif edit.repeat_until is not None:
            line += f" {{\n    repeat_until {edit.repeat_until};\n}}"
        else:
            line += ";"
        statement = self.editable(self.node(edit.target), f"Node '{edit.target}'")
        try:
            if statement.block is None:
                _add_block(statement, line)
            else:
                statement.block.add_statements(config_text(line))
        except BadText as error:
            raise self.refuse(edit_error(error, line).message) from error

    def disconnect(self, edit: Disconnect) -> None:
        wanted = (edit.source,) if edit.port is None else (edit.source, edit.port)
        for line in children(self.node(edit.target), "connect"):
            if tuple(_canonical(value) for value in line.values) == wanted:
                self.editable(line, f"The connect line in node '{edit.target}'").remove()
                return
        raise self.refuse(f"Node '{edit.target}' has no line 'connect {' '.join(wanted)}'")

    def setting_lines(self, node_id: str, key: str) -> list[Directive]:
        """The node's rendered lines named ``key``, in order (``connect`` is not a setting)."""
        if key in ROUTING_KEYWORDS:
            raise self.refuse("A connection is not a setting: use connect and disconnect")
        return list(children(self.node(node_id), key))

    def set_setting(self, edit: SetSetting) -> None:
        lines = self.setting_lines(edit.node, edit.key)
        values = config_text(edit.values)
        try:
            if edit.index == len(lines):
                if edit.scope != "line":
                    raise self.refuse(
                        f"Node '{edit.node}' has no line '{edit.key}' to follow to a definition"
                    )
                self.add_setting(edit.node, f"{edit.key} {edit.values};")
            elif 0 <= edit.index < len(lines):
                line = lines[edit.index]
                if edit.scope == "line":
                    self.editable(line, f"The line '{edit.key}' of node '{edit.node}'").set(values)
                elif edit.scope == "definition":
                    self.set_definition(edit.node, line, edit.values)
                else:
                    raise self.refuse(f"Unknown scope '{edit.scope}': 'line' or 'definition'")
            else:
                raise self.refuse(
                    f"Node '{edit.node}' has {len(lines)} lines '{edit.key}', no line {edit.index + 1}"
                )
        except BadText as error:
            raise self.refuse(edit_error(error, edit.values).message) from error

    def add_setting(self, node_id: str, line: str) -> None:
        """Add ``line`` to the node's block, before its ``connect`` lines."""
        statement = self.editable(self.node(node_id), f"Node '{node_id}'")
        if statement.block is None:
            _add_block(statement, line)
            return
        connects = [s for s in statement.block if s.kind == "directive" and s.name in ROUTING_KEYWORDS]
        if connects:
            connects[0].insert_before(config_text(line))
        else:
            statement.block.add_statements(config_text(line))

    def set_definition(self, node_id: str, line: Directive, values: str) -> None:
        """Write ``values`` where the line's one value comes from (``SetSetting`` scope)."""
        chain = line.values[0].chain if len(line.values) == 1 else ()
        if not chain:
            raise self.refuse(
                f"The line '{line.name}' of node '{node_id}' does not read one $variable: set the line itself"
            )
        resolution = chain[0]
        winner = resolution.winner
        if winner is None or winner.kind == "override":
            raise self.refuse(f"${resolution.reference.name} is not set in a file: set the line itself")
        if winner.kind == "set":
            set_line = winner.line
            parent = set_line.parent
            while parent is not None:
                if parent.kind == "snippet":
                    raise self.refuse(f"${winner.name} is set in @snippet {parent.name}; it is locked")
                parent = parent.parent
            if len(set_line.copies()) != 1:
                raise self.refuse(
                    f"${winner.name} is set in a file read {len(set_line.copies())} times; it is locked"
                )
            winner.set(config_text(values))
            return
        # A snippet parameter: its value is the @use line's argument at its position
        use = self.use_line_of(resolution.copy.via)
        names = [parameter.name for parameter in use.snippet.parameters] if use.snippet is not None else []
        if winner.name not in names:
            raise self.refuse(f"${winner.name} is not a parameter of @snippet {use.snippet_name}")
        position = names.index(winner.name)
        if position >= len(use.values):
            raise self.refuse(f"@use {use.snippet_name} gives no value for ${winner.name}")
        if len(values.split()) != 1:
            raise self.refuse(f"${winner.name} takes one value from @use {use.snippet_name}")
        use.values[position].set(config_text(values))

    def use_line_of(self, via: Sequence[OriginStep]) -> Statement:
        """The written ``@use`` line of the outermost use step in ``via`` (it must be editable)."""
        origin = use_origin(via)
        if origin is None:
            raise self.refuse("Not made by @use")
        return self.written_use(origin)

    def written_use(self, origin: UseOrigin) -> Statement:
        """The written ``@use`` statement ``origin`` names (it must be editable).

        A statement's place starts at the comments written above it, so the one whose
        text holds the ``@use`` line's start is the one.
        """
        for document in self.graph.documents.values():
            for statement in document.block.walk():
                span = statement.place.span
                if (
                    statement.kind == "use"
                    and str(statement.place.resolved_path) == origin.path
                    and span.start.offset <= origin.offset < span.end.offset
                ):
                    reason = statement_lock(statement)
                    if reason is not None:
                        raise self.refuse(f"The @use line {reason}; it is locked")
                    return statement
        raise self.refuse("The @use line that made this node was not found")

    def remove_setting(self, node_id: str, key: str, index: int) -> None:
        lines = self.setting_lines(node_id, key)
        if not 0 <= index < len(lines):
            raise self.refuse(f"Node '{node_id}' has {len(lines)} lines '{key}', no line {index + 1}")
        self.editable(lines[index], f"The line '{key}' of node '{node_id}'").remove()

    def set_node_values(self, node_id: str, values: str) -> None:
        directive = self.node(node_id)
        statement = self.editable(directive, f"Node '{node_id}'")
        if len(directive.values) < 2:
            raise self.refuse(
                f"Node '{node_id}' is written 'node {node_id} {{ type ...; }}': it has no values after its id"
            )
        head = " ".join(value.text for value in statement.values[:2])
        text = f"{head} {values}".strip()
        try:
            statement.set(config_text(text))
        except BadText as error:
            raise self.refuse(edit_error(error, values).message) from error

    def detach(self, node_id: str) -> None:
        origin = use_origin(self.node(node_id).origin.via)
        if origin is None:
            raise self.refuse("Not made by @use")
        use = self.written_use(origin)
        # The nodes it made are in the graph the batch edits: the running graph or a type's
        made = [directive for directive in self.nodes.values() if use_origin(directive.origin.via) == origin]
        # The comments written above the @use line stay above the nodes that replace it
        above = use.text[: origin.offset - use.place.span.start.offset]
        use.replace_with_text(config_text(above + "\n".join(print_directive(d) for d in made)))

    # -- graph types -----------------------------------------------------------------

    @property
    def edited(self) -> GraphType:
        """The graph type the batch edits (``apply`` refused a type edit without one)."""
        assert self.graph_type is not None
        return self.graph_type

    def written_value(self, line: Directive, position: int, what: str) -> Any:
        """The written value at ``position`` of ``line``, when an edit there changes only it
        (a knobly written value: ``.text``, ``.set``)."""
        self.editable(line, what)
        if position >= len(line.values):
            raise self.refuse(f"{what} has no value {position + 1}")
        value = line.values[position].written
        if value is None or value.kind == "reference":
            raise self.refuse(f"{what} writes it through a variable; it is locked")
        return value

    def nodes_of_edited_type(self) -> list[tuple[GraphType | None, tuple[NodeLine, ...], NodeLine]]:
        """Every node line of the edited type, with the graph it is written in (None for
        the running graph, else that type) and that graph's node lines."""
        name = self.edited.name
        graphs = [(None, self.lines.nodes), *((other, other.nodes) for other in self.lines.types.values())]
        return [(owner, graph, line) for owner, graph in graphs for line in graph if line.type == name]

    def outside_readers(self, port: str, default: bool) -> list[tuple[Directive, PortRef]]:
        """Every ``connect`` line, in any graph, that reads the output ``port`` of a node of
        the edited type: ``<node>.<port>``, and ``<node>`` too when ``port`` is the default."""
        found = []
        seen: set[int] = set()
        for _, graph, line in self.nodes_of_edited_type():
            for reader in graph:
                for connect in children(reader.directive, "connect"):
                    ref = _source_ref(_canonical(connect.values[0])) if connect.values else None
                    if ref is None or ref.node != line.id or id(connect) in seen:
                        continue
                    if ref.port == port or (ref.port is None and default):
                        seen.add(id(connect))
                        found.append((connect, ref))
        return found

    def outside_lines_into(self, port: str, default: bool) -> list[Directive]:
        """Every ``connect`` line in a node of the edited type into its input ``port``
        (also those naming no port, when ``port`` is the default)."""
        found = []
        for _, _, line in self.nodes_of_edited_type():
            for connect in children(line.directive, "connect"):
                target = _target_port(connect)
                if target == port or (target is None and default and len(connect.values) < 2):
                    found.append(connect)
        return found

    def port(self, name: str) -> tuple[str, int]:
        """The edited type's port ``name``: its kind (``input``, ``output``) and position."""
        graph_type = self.edited
        inputs = [port.name for port in graph_type.inputs]
        outputs = [port.name for port in graph_type.outputs]
        if name in inputs and name in outputs:
            raise self.refuse(
                f"graph {graph_type.name} has an input and an output '{name}'; rename one first"
            )
        if name in inputs:
            return "input", inputs.index(name)
        if name in outputs:
            return "output", outputs.index(name)
        raise self.refuse(f"graph {graph_type.name} has no port '{name}'")

    def check_new_port(self, kind: str, name: str) -> None:
        """Refuse a port name that is malformed or already taken."""
        graph_type = self.edited
        if not WRITTEN_ID.match(name):
            raise self.refuse(f"'{name}' is not a port name: letters, digits and _, not first a digit")
        ports = graph_type.inputs if kind == "input" else graph_type.outputs
        if any(port.name == name for port in ports):
            raise self.refuse(f"graph {graph_type.name} already has an {kind} '{name}'")
        if kind == "input" and name in self.nodes:
            raise self.refuse(f"graph {graph_type.name} has a node '{name}'; give the input another name")

    def add_type_line(self, kind: str, line: str) -> None:
        """Add a ``param``, ``input`` or ``output`` line to the edited type's graph: after
        its last line of that kind; else ``param`` and ``input`` lines at the top of the
        block (inputs after the params), ``output`` lines at its end."""
        lines = children(self.edited.directive)
        same = [d for d in lines if d.name == kind]
        if not same and kind == "input":
            same = [d for d in lines if d.name == "param"]
        if same:
            self.editable(same[-1], f"The line '{same[-1].name}'").insert_after(config_text(line))
        elif kind != "output" and lines:
            self.editable(lines[0], f"The line '{lines[0].name}'").insert_before(config_text(line))
        else:
            self.add_to_block(line)

    def add_port(self, edit: AddPort) -> None:
        self.check_new_port(edit.kind, edit.name)
        if edit.kind == "input":
            if edit.source is not None:
                raise self.refuse("An input reads nothing in the type's graph: give it no source")
            line = f"input {edit.name};"
        elif edit.kind == "output":
            ref = _source_ref(edit.source or "")
            if ref is None or ref.node is None or ref.slice_ is not None:
                raise self.refuse(
                    f"An output reads 'node' or 'node.port' of {self.where}, not '{edit.source}'"
                )
            if ref.node not in self.nodes:
                raise self.refuse(f"No node '{ref.node}' in {self.where}")
            line = f"output {edit.name} {edit.source};"
        else:
            raise self.refuse(f"Unknown port kind '{edit.kind}': 'input' or 'output'")
        try:
            self.add_type_line(edit.kind, line)
        except BadText as error:
            raise self.refuse(edit_error(error, line).message) from error

    def remove_port(self, name: str) -> None:
        kind, position = self.port(name)
        graph_type = self.edited
        ports = graph_type.inputs if kind == "input" else graph_type.outputs
        doomed: list[Directive] = [ports[position].directive]
        if kind == "input":
            doomed += self.readers(name)
            doomed += self.outside_lines_into(name, default=position == 0)
        else:
            doomed += [line for line, _ in self.outside_readers(name, default=position == 0)]
        statements = [self.editable(line, _line_name(line)) for line in doomed]
        for statement in statements:
            statement.remove()

    def rename_port(self, name: str, new_name: str) -> None:
        kind, position = self.port(name)
        self.check_new_port(kind, new_name)
        graph_type = self.edited
        ports = graph_type.inputs if kind == "input" else graph_type.outputs
        changes = [
            (
                self.written_value(ports[position].directive, 0, f"The {kind} '{name}'"),
                rf"^{name}\b",
                new_name,
            )
        ]
        if kind == "input":
            for line in self.readers(name):
                changes.append((self.written_value(line, 0, _line_name(line)), rf"^{name}\b", new_name))
            for line in self.outside_lines_into(name, default=False):
                changes.append((self.written_value(line, 1, _line_name(line)), rf"^{name}\b", new_name))
        else:
            for line, _ in self.outside_readers(name, default=False):
                changes.append(
                    (self.written_value(line, 0, _line_name(line)), rf"\.{name}\b", f".{new_name}")
                )
            # Another type's output line can read the port of a node of this type: `output x left.raw`
            for other in self.lines.types.values():
                ids = {line.id for line in other.nodes if line.type == graph_type.name}
                for output in other.outputs:
                    if output.node in ids and output.port == name:
                        what = f"The output '{output.name}' of graph {other.name}"
                        changes.append(
                            (self.written_value(output.directive, 1, what), rf"\.{name}\b", f".{new_name}")
                        )
        for value, pattern, replacement in changes:
            value.set(config_text(re.sub(pattern, replacement, value.text, count=1)))

    def set_param(self, edit: SetParam) -> None:
        graph_type = self.edited
        for what, name in (("setting", edit.name), ("setting key", edit.key)):
            if not WRITTEN_ID.match(name):
                raise self.refuse(f"'{name}' is not a {what} name: letters, digits and _, not first a digit")
        self.node(edit.node)
        text = f"{edit.name} {edit.node}.{edit.key}"
        try:
            existing = next((param for param in graph_type.params if param.name == edit.name), None)
            if existing is not None:
                self.editable(existing.directive, f"The setting '{edit.name}'").set(config_text(text))
            else:
                self.add_type_line("param", f"param {text};")
        except BadText as error:
            raise self.refuse(edit_error(error, text).message) from error

    def remove_param(self, name: str) -> None:
        graph_type = self.edited
        param = next((param for param in graph_type.params if param.name == name), None)
        if param is None:
            raise self.refuse(f"graph {graph_type.name} has no setting '{name}'")
        doomed = [param.directive]
        for _, _, line in self.nodes_of_edited_type():
            doomed += children(line.directive, name)
        statements = [self.editable(line, _line_name(line)) for line in doomed]
        for statement in statements:
            statement.remove()

    def rename_graph_type(self, new_name: str) -> None:
        graph_type = self.edited
        if not WRITTEN_ID.match(new_name):
            raise self.refuse(f"'{new_name}' is not a type name: letters, digits and _, not first a digit")
        if new_name in self.lines.types:
            raise self.refuse(f"A graph type '{new_name}' already exists")
        if built_in_type(new_name) is not None:
            raise self.refuse(f"'{new_name}' is the name of a built-in node type")
        values = [self.written_value(graph_type.directive, 0, f"The line 'graph {graph_type.name}'")]
        for _, _, line in self.nodes_of_edited_type():
            what = f"Node '{line.id}'"
            if len(line.directive.values) >= 2:
                values.append(self.written_value(line.directive, 0, what))
            else:  # node <id> { type <Name>; }
                values.append(self.written_value(children(line.directive, "type")[0], 0, what))
        for value in values:
            value.set(config_text(new_name))

    def remove_graph_type(self) -> None:
        graph_type = self.edited
        users = [
            f"'{line.id}'" + ("" if owner is None else f" in graph {owner.name}")
            for owner, _, line in self.nodes_of_edited_type()
        ]
        if users:
            raise self.refuse(
                f"graph {graph_type.name} is the type of {', '.join(users)}: remove or change those nodes first"
            )
        self.editable(graph_type.directive, f"The line 'graph {graph_type.name}'").remove()


def _source_ref(ref: str) -> PortRef | None:
    """A port reference in config notation (``hue.out[0~3]``), parsed; None when it does not parse."""
    try:
        return parse_port_ref(ref.replace("~", ":"))
    except ValueError:
        return None


def _source_node(ref: str) -> str | None:
    """The node a port reference in config notation (``hue.out[0~3]``) names."""
    parsed = _source_ref(ref)
    return None if parsed is None else parsed.node


def _target_port(connect: Directive) -> str | None:
    """The input port a ``connect`` line names (``frame`` in ``connect x frame[0~3]``);
    None when it names none, or the name does not parse."""
    if len(connect.values) < 2:
        return None
    return _source_node(_canonical(connect.values[1]))


def _line_name(line: Directive) -> str:
    """A line, for a message: ``The connect line in node 'sink'``, ``The line 'param'``."""
    if line.name == "node":
        return f"Node '{node_id_of(line)}'"
    parent = line.parent
    if parent is not None and parent.name == "node":
        kind = "connect line" if line.name == "connect" else f"line '{line.name}'"
        return f"The {kind} in node '{node_id_of(parent)}'"
    return f"The line '{line.name}'"


def _canonical(value: object) -> str:
    """A rendered value's text as the config writes it (``hue.out[0~3]``)."""
    return str(getattr(value, "text"))


def _add_block(statement: Statement, line: str) -> None:
    """Give a directive written without a block one holding ``line``.

    The directive is written again with ``{ line }`` in place of its ``;``; the comments
    it owns stay (a trailing comment moves after the ``}``).
    """
    text = statement.text
    semicolon = _final_semicolon(text)
    head, tail = text[:semicolon].rstrip(), text[semicolon + 1 :]
    # knobly takes the first line as unindented and keeps the others' indentation
    # relative to it, so the head's later lines (a leading comment's next line) drop
    # the indentation they carry in the file
    indent = " " * statement.place.span.start.column
    head_lines = head.split("\n")
    head = "\n".join(
        [head_lines[0]]
        + [part[len(indent) :] if part.startswith(indent) else part for part in head_lines[1:]]
    )
    inner = "".join(f"    {part}\n" for part in line.splitlines())
    statement.replace_with_text(config_text(f"{head} {{\n{inner}}}{tail}"))


def _final_semicolon(text: str) -> int:
    """Index of the ``;`` that ends a statement's text, skipping strings and comments."""
    end = -1
    quote: str | None = None
    i = 0
    while i < len(text):
        char = text[i]
        if quote is not None:
            if char == "\\" and quote == '"':
                i += 1
            elif char == quote:
                quote = None
        elif char in "\"'":
            quote = char
        elif char == "#":
            newline = text.find("\n", i)
            if newline < 0:
                break
            i = newline
        elif char == ";":
            end = i
        i += 1
    if end < 0:
        raise ValueError(f"No ';' ends {text!r}")
    return end
