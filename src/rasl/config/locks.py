"""What the graph editor may change, and the version of the files an edit is made against.

A line read more than once (a file included twice) or written in a ``@snippet`` is
locked: an edit to it would change every place that reads it. The editor's view
(``rasl.config.view``) shows the reason, and its edits (``rasl.config.edit``) refuse
such a line with it. ``version_of`` names the files' content, so an edit made against
files that have since changed is refused.

The rule has one home here so the view need not import the edits (an import-linter
contract in ``pyproject.toml``).
"""

from __future__ import annotations

import hashlib

from rasl.config.document import Directive, Statement, WrittenGraph


def version_of(graph: WrittenGraph) -> str:
    """A hash of every file the config reads, by path and text as loaded or saved."""
    digest = hashlib.sha256()
    for path, document in graph.documents.items():
        digest.update(path.encode())
        digest.update(b"\0")
        digest.update(document.saved_text.encode())
        digest.update(b"\0")
    return digest.hexdigest()


def lock_reason(directive: Directive) -> str | None:
    """Why an edit to ``directive``'s line would change more than it, or None.

    A line written in a ``@snippet`` is every ``@use`` of it; a line in a file read more
    than once is every read of it.
    """
    return statement_lock(directive.written)


def statement_lock(statement: Statement) -> str | None:
    """``lock_reason`` for a written statement."""
    parent = statement.parent
    while parent is not None:
        if parent.kind == "snippet":
            return f"is written in @snippet {parent.name}"
        parent = parent.parent
    copies = len(statement.copies())
    return None if copies == 1 else f"is in a file read {copies} times"
