"""Config documents: rasl's one bridge to knobly, the config language.

knobly (https://github.com/mcurcio/knobly) parses the files, works out variables (``@set``),
snippets (``@snippet`` / ``@use``) and included files (``@include``), and gives back a
rendered tree of directives. This module loads that tree and holds the few rules rasl
adds when it reads one:

- ``load_document`` / ``parse_document``: a file or a text as a ``knobly.rendered.Rendered``;
  any problem knobly finds raises ``ConfigError``.
- ``arg_text`` / ``arg_texts``: a directive's values as the strings rasl's parsers take.
- ``scalar``: a value as the Python value a node's config model validates.
- ``config_error``: a ``ConfigError`` placed on a directive, a value or the whole config;
  ``config_warning``: a warning placed the same way, logged
- ``load_written`` / ``render_written`` / ``save_written`` / ``config_text``: the config as
  written, for a program that edits the files (``rasl.config.edit``): load it, edit its
  statements, render it to check, and save it back with comments and layout kept.
- ``print_directive``: a rendered directive written out as canonical config text.
- ``use_origin``: the written ``@use`` line that made a line, if one did.
- ``include_chain``: the included files a line was read through (the editor's frames).
- ``shipped_source`` / ``is_shipped`` / ``changed_shipped`` / ``shipped_spec``: the graph files that ship with rasl, included as
  ``@include "rasl:<name>";`` (the resolver adds ``.conf``) and never written.

Example:
    >>> tree = parse_document("node Waveform wave { fps 30; }")
    >>> node = tree.block[0]
    >>> node.name, arg_texts(node)
    ('node', ('Waveform', 'wave'))
"""

from __future__ import annotations

import os
import re
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Any, Final

import structlog
from knobly import (
    BadTextError,
    ConfigText,
    DiagnosticError,
    Diagnostics,
    DocumentSource,
    LoadContext,
    LocatedDiagnostic,
    LostUpdateError,
    Step,
    StepKind,
    memory_source,
    rendered,
    text,
    written,
)
from knobly.files import file_source, file_writer
from knobly.include import include

if TYPE_CHECKING:
    from rasl.graph import ConnectError

logger = structlog.get_logger()

Rendered = rendered.Rendered
"""A loaded config: ``block`` holds its top-level directives."""

Directive = rendered.Directive
"""A directive of a loaded config: ``name``, ``values`` and ``block`` (None without one)."""

WrittenGraph = written.DocumentGraph
"""A config as written: every file it reads, editable, and saved back with ``save_written``."""

Statement = written.WrittenDirective
"""A directive as written: the line an edit changes (``rendered`` directives' ``written``)."""

Value = written.ExpandedValue
"""One value of a directive: a word, a string, a list, a slice or an index."""

OriginStep = Step
"""One step on the way to a line (``Directive.origin.via``, innermost first): a variable
replaced, a ``@use`` of a snippet, or an ``@include`` of a file."""

_TEXT_PATH = "config"
"""The name a config given as text has in error messages."""

SHIPPED_PREFIX: Final = "rasl:"
"""How an ``@include`` names a graph file shipped with rasl: ``@include "rasl:palette";``."""

SHIPPED_DIR: Final = Path(__file__).parent / "shipped"
"""Where the shipped graph files are (package data): ``<name>.conf`` for ``rasl:<name>``."""


_SHIPPED_NAME = re.compile(r"[a-z0-9_-]+")
"""The one spelling of a shipped file's name after ``rasl:``: lower case, no suffix, folder or glob
(lower case only, so a name finds the same file on a case-insensitive file system and on Linux)."""


def shipped_source(inner: DocumentSource, root: Path) -> DocumentSource:
    """``inner``, with the path specs ``rasl:<name>`` resolved to the shipped graph files.

    A spec that starts with ``SHIPPED_PREFIX`` resolves to ``root / "<name>.conf"`` when
    ``<name>`` is a plain file name (lower-case letters, digits, ``_`` and ``-``) and that
    file exists, else to nothing (knobly's E3001 at the ``@include`` line, which names the
    spec). Any other spelling after the prefix (a suffix, a folder, a glob, capitals) is
    refused (knobly's E3004, include resolver failed, naming the spec), so a glob never becomes the
    warning W3005 that loads the config without it. It is never globbed and never joined to
    the including file's folder. Every
    other spec goes to ``inner`` unchanged. A path resolved as shipped is read from disk
    here (as ``knobly.files.file_source`` reads, so it works over a source in memory
    too); every other read goes to ``inner``. A shipped file is read like any other: its
    own ``@include`` lines resolve the same way, so it reaches another shipped file only
    by ``rasl:``.

    Args:
        inner: The source for everything that is not shipped (files, or texts in memory).
        root: The folder of the shipped files (``SHIPPED_DIR``; a test passes its own).
    """
    return _ShippedSource(inner, root)


class _ShippedSource:
    __slots__ = ("_inner", "_root", "_resolved")

    def __init__(self, inner: DocumentSource, root: Path) -> None:
        self._inner = inner
        self._root = root
        self._resolved: set[str] = set()

    def resolve(self, spec: str, context: LoadContext, /) -> tuple[str, ...]:
        if not spec.startswith(SHIPPED_PREFIX):
            return self._inner.resolve(spec, context)
        name = spec[len(SHIPPED_PREFIX) :]
        if _SHIPPED_NAME.fullmatch(name) is None:
            raise ValueError(
                f"a shipped graph file is named {SHIPPED_PREFIX}<name>: lower-case letters, digits, _ and -,"
                " with no suffix, folder or glob"
            )
        path = self._root / f"{name}.conf"
        if not path.is_file():
            return ()
        self._resolved.add(str(path))
        return (str(path),)

    def read(self, resolved_path: str, /) -> str:
        if resolved_path not in self._resolved:
            return self._inner.read(resolved_path)
        # newline="" keeps "\r\n" as written, as file_source does: positions count every character
        with open(resolved_path, encoding="utf-8", newline="") as file:
            return file.read()


def is_shipped(resolved_path: str) -> bool:
    """Whether ``resolved_path`` is a shipped graph file (under ``SHIPPED_DIR``, read at call time).

    Such a file is read-only for rasl: ``save_written`` refuses to write it and the
    editor's lock rule (``rasl.config.locks``) locks every line in it. Symbolic links are
    followed, so a file reached through a link into the folder is shipped too.
    """
    root = os.path.realpath(SHIPPED_DIR)
    return os.path.realpath(resolved_path).startswith(root + os.sep)


def changed_shipped(graph: WrittenGraph) -> list[str]:
    """The paths of ``graph``'s shipped files (``is_shipped``) whose text was edited since loading."""
    return [
        path
        for path, document in graph.documents.items()
        if document.text != document.saved_text and is_shipped(path)
    ]


def shipped_spec(resolved_path: str) -> str:
    """How an ``@include`` names the shipped file at ``resolved_path``: ``rasl:<name>``."""
    return f"{SHIPPED_PREFIX}{Path(resolved_path).stem}"


class ConfigError(Exception):
    """A problem in a config, placed where it was written.

    Attributes:
        message: Description of the first problem.
        line: Line of the first problem (1-indexed), or 0 when it has no place.
        column: Column of the first problem (0-indexed), or None.
        diagnostics: Every problem, as knobly located diagnostics (file, span and the
            include / snippet / variable steps that led there). Empty when the error
            was made without a place.
        documents: Every file the load read, the broken ones included (what a
            watcher must watch to see the fix). Empty when the error was made
            without a place.
        connection: For a connection the graph refuses (code ``rasl/connect``), the
            graph's ``ConnectError``: the problem and both ends, ports and slices
            included. None for every other error.
    """

    def __init__(
        self,
        message: str,
        line: int = 0,
        column: int | None = None,
        *,
        diagnostics: tuple[LocatedDiagnostic, ...] = (),
        documents: tuple[str, ...] = (),
        formatted: str | None = None,
        connection: ConnectError | None = None,
    ) -> None:
        self.message = message
        self.connection = connection
        self.line = line
        self.column = column
        self.diagnostics = diagnostics
        self.documents = documents
        if formatted is None:
            formatted = f"Line {line}: {message}" if line else message
        super().__init__(formatted)

    @classmethod
    def from_diagnostics(
        cls,
        diagnostics: tuple[LocatedDiagnostic, ...],
        graph: written.DocumentGraph,
        connection: ConnectError | None = None,
    ) -> "ConfigError":
        """One error for all of ``diagnostics``, printed with source lines and carets."""
        first = diagnostics[0]
        start = first.place.span.start
        return cls(
            first.message,
            line=start.line + 1,
            column=start.column,
            diagnostics=diagnostics,
            documents=tuple(graph.documents),
            formatted="\n".join(written.format_diagnostic(d, graph) for d in diagnostics),
            connection=connection,
        )


def config_error(
    at: Rendered | Directive | Value,
    message: str,
    *,
    code: str,
    tree: Rendered,
    connection: ConnectError | None = None,
) -> ConfigError:
    """A ``ConfigError`` placed on ``at``, a directive, a value or the whole config.

    Args:
        at: What the problem is about.
        message: Description of the problem.
        code: rasl's code for it, ``rasl/<name>``.
        tree: The rendered config ``at`` belongs to (for the source line shown).
        connection: The graph's error, for a connection it refuses.
    """
    error: DiagnosticError = at.error(message, code=code)
    return ConfigError.from_diagnostics((error.diagnostic,), tree.graph, connection)


def config_warning(at: Rendered | Directive | Value, message: str, *, code: str, tree: Rendered) -> None:
    """Log a warning placed on ``at``, in the form of the config's own warnings
    (``config.warning``); loading goes on.

    Args:
        at: What the warning is about.
        message: Description of the problem.
        code: rasl's code for it, ``rasl/<name>``.
        tree: The rendered config ``at`` belongs to (for the source line shown).
    """
    diagnostic = at.error(message, code=code).diagnostic
    logger.warning("config.warning", detail=written.format_diagnostic(diagnostic, tree.graph))


def _render(graph: written.DocumentGraph) -> Rendered:
    tree = rendered.render(graph)
    errors = Diagnostics(tree.diagnostics).errors
    if errors:
        raise ConfigError.from_diagnostics(errors, graph)
    for warning in tree.diagnostics:
        logger.warning("config.warning", detail=written.format_diagnostic(warning, graph))
    return tree


def _processor(source: DocumentSource) -> written.Processor:
    """The one knobly processor every loader reads through: ``source``, with the shipped
    files (``SHIPPED_DIR``, read now) resolved by ``shipped_source``."""
    return written.Processor(source=shipped_source(source, SHIPPED_DIR), extensions=[include()])


def load_document(path: str | Path) -> Rendered:
    """Load a config file, and every file it includes (shipped ones too, ``shipped_source``),
    as a rendered tree.

    Raises:
        ConfigError: If knobly finds a problem in the files.
        FileNotFoundError: If the file doesn't exist.
    """
    path = Path(path)
    if not path.exists():
        raise FileNotFoundError(f"Config file not found: {path}")
    return _render(_processor(file_source()).load(str(path)))


def load_written(path: str | Path) -> WrittenGraph:
    """Load a config file, and every file it includes (shipped ones too, ``shipped_source``),
    as written, for editing.

    Problems in the files are not raised here: ``render_written`` raises them.

    Raises:
        FileNotFoundError: If the file doesn't exist.
    """
    path = Path(path)
    if not path.exists():
        raise FileNotFoundError(f"Config file not found: {path}")
    return _processor(file_source()).load(str(path))


def render_written(graph: WrittenGraph) -> Rendered:
    """Render a config as written (edited or not), as ``load_document`` would.

    Raises:
        ConfigError: If knobly finds a problem in the files.
    """
    return _render(graph)


def save_written(graph: WrittenGraph) -> list[str]:
    """Write every file of ``graph`` whose text was edited; return their paths.

    Raises:
        ConfigError: If an edited file is a shipped one (``is_shipped``); nothing is
            written.
        knobly.LostUpdateError: If a file changed on disk since it was loaded; nothing
            is written.
        knobly.SaveError: If writing failed.
    """
    shipped = changed_shipped(graph)
    if shipped:
        names = ", ".join(shipped_spec(path) for path in shipped)
        raise ConfigError(f"{names} is a graph file shipped with rasl; it is never written")
    return list(graph.save(file_writer()))


def config_text(raw: str) -> ConfigText:
    """Text written in config syntax, as an edit takes it (checked by the edit)."""
    return text(raw)


def edit_error(error: BadTextError, what: str) -> ConfigError:
    """A ``ConfigError`` for text an edit refused, placed in that text.

    Args:
        error: What knobly raised.
        what: The text the edit was given, quoted in the message.
    """
    first = error.diagnostics[0]
    start = first.span.start
    return ConfigError(f"{first.message} in {what!r}", line=start.line + 1, column=start.column)


LostUpdate = LostUpdateError
"""Raised by ``save_written`` when a file changed on disk since it was loaded."""

BadText = BadTextError
"""Raised by an edit given text that does not parse where it goes."""


def parse_document(text: str) -> Rendered:
    """Parse config text as a rendered tree. Useful for testing.

    The text has no folder, so an ``@include`` in it finds no file, but a shipped one
    (``@include "rasl:palette";``, ``shipped_source``).

    Raises:
        ConfigError: If knobly finds a problem in the text.
    """
    return _render(_processor(memory_source({_TEXT_PATH: text})).load(_TEXT_PATH))


def line_of(directive: Directive) -> int:
    """The line a directive is written on (1-indexed)."""
    return directive.origin.place.span.start.line + 1


def children(directive: Directive, name: str | None = None) -> tuple[Directive, ...]:
    """The directives in a directive's block (none without a block), all or by name."""
    block = directive.block
    if block is None:
        return ()
    return tuple(block) if name is None else tuple(block.directives(name))


def arg_text(value: Value) -> str:
    """A value as the string rasl's own parsers take.

    A word is its text; a string is its decoded text; a slice or an index is a port
    reference in rasl's notation (``leds[0:3]``, ``leds[0:]``, ``leds[3]``; the config
    file writes ``leds[0~3]``); a list is its canonical text (``[[1, 0, 0], [0.5, 0, 0]]``).
    """
    match value:
        case written.ExpandedString():
            return value.string()
        case written.ExpandedSlice(name, start, end):
            return f"{name}[{'' if start is None else start}:{'' if end is None else end}]"
        case written.ExpandedIndex(name, index):
            return f"{name}[{index}]"
        case _:
            return value.text


def arg_texts(directive: Directive) -> tuple[str, ...]:
    """A directive's values, each as ``arg_text`` gives it."""
    return tuple(arg_text(value) for value in directive.values)


def _coerce_word(word: str) -> str | int | float | bool:
    """Read a bare word as a boolean or a number when it is spelled as one."""
    lowered = word.lower()
    if lowered in ("true", "on", "yes"):
        return True
    if lowered in ("false", "off", "no"):
        return False
    try:
        return int(word)
    except ValueError:
        pass
    try:
        return float(word)
    except ValueError:
        pass
    return word


def scalar(value: Value) -> Any:
    """A value as the Python value a config model validates.

    A bare word becomes a bool (``true``/``on``/``yes``, ``false``/``off``/``no``), an int
    or a float when it is spelled as one, else stays a str. A quoted string is always a
    str. A list becomes a list of its items, read the same way. A slice or an index is
    the string ``arg_text`` gives.
    """
    match value:
        case written.ExpandedWord(text):
            return _coerce_word(text)
        case written.ExpandedList(items):
            return [scalar(item) for item in items]
        case _:
            return arg_text(value)


def print_directive(directive: Directive, indent: str = "") -> str:
    """A rendered directive written out as config text (values in canonical form).

    The one printer of rendered lines: ``Detach`` writes a snippet's nodes out with it,
    and a reload compares nodes by what it prints.
    """
    head = " ".join([directive.name, *(value.text for value in directive.values)])
    if directive.block is None:
        return f"{indent}{head};"
    inner = [print_directive(child, indent + "    ") for child in directive.block]
    if not inner:
        return f"{indent}{head} {{}}"
    return f"{indent}{head} {{\n" + "\n".join(inner) + f"\n{indent}}}"


@dataclass(frozen=True)
class UseOrigin:
    """The written ``@use`` line that made a line.

    For a snippet used inside a snippet it is the outermost ``@use``: the line written in
    the graph, which ``Detach`` replaces. Two lines made by one ``@use`` line have equal
    ``UseOrigin`` values, wherever that line is (the root file or an included one).

    Attributes:
        snippet: The snippet's name, as the ``@use`` line names it.
        path: The resolved path of the file the ``@use`` line is written in.
        offset: Where the ``@use`` line starts in that file (characters from its start).
    """

    snippet: str
    path: str
    offset: int


def use_origin(via: Sequence[OriginStep]) -> UseOrigin | None:
    """The outermost ``@use`` step of ``via`` (a directive's ``origin.via`` or a value
    resolution's), or None when no ``@use`` made the line.

    ``via`` lists steps innermost first, ``@include`` steps among them: the last
    ``@use`` step is the outermost.
    """
    uses = [step for step in via if step.kind is StepKind.USE]
    if not uses:
        return None
    place = uses[-1].place
    return UseOrigin(uses[-1].name, str(place.resolved_path), place.span.start.offset)


def _is_include(step: OriginStep) -> bool:
    return step.kind is StepKind.EXTENSION and step.name == "include"


def include_chain(directive: Directive) -> tuple[str, ...]:
    """The resolved paths of the files the ``@include`` steps to ``directive`` entered,
    outermost first; empty for a line the root file reads itself.

    ``directive.origin.via`` lists steps innermost first, each placed where it is written:
    the file an ``@include`` step entered is where the next inner step is written, or the
    directive's own file for the innermost step. So a line a ``@use`` makes ends its chain
    at the file the ``@use`` is read in, not at the snippet's file.
    """
    via = directive.origin.via
    entered = [
        str((via[index - 1].place if index else directive.origin.place).resolved_path)
        for index, step in enumerate(via)
        if _is_include(step)
    ]
    return tuple(reversed(entered))
