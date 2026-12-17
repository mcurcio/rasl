"""Frames: the included files the graph editor draws as boxes around their nodes (rasl-e1a.3).

A file is a frame when it, or a file it includes, holds nodes of the running graph; the
root file is not one. A node's frame is the innermost file on the ``@include`` steps that
read its line (``rasl.config.document.include_chain``). A frame's id is that chain of
files, so it stays the same when lines move inside a file. Frames are only drawn: they
change no node id and nothing that runs.

Pure: chains in, frames out.

Example:
    >>> [f.id for f in frames_of([("/c/a.conf", "/c/b.conf")])]
    ['/c/a.conf', '/c/a.conf|/c/b.conf']
"""

from __future__ import annotations

from collections.abc import Iterable
from dataclasses import dataclass
from pathlib import PurePath
from typing import Final

FRAME_ID_SEPARATOR: Final = "|"
"""What joins the files of a frame's include chain in its id."""


@dataclass(frozen=True)
class Frame:
    """One included file that holds nodes, as a box in the editor.

    Attributes:
        id: The chain of included files' resolved paths that reaches it, outermost
            first, joined by ``FRAME_ID_SEPARATOR``.
        label: The file's name (``kitchen.conf``).
        path: The file's resolved path.
        parent: The id of the frame it sits in (the file that includes it), or None
            when the root file includes it.
    """

    id: str
    label: str
    path: str
    parent: str | None


def frame_id(chain: tuple[str, ...]) -> str | None:
    """The id of the frame an include chain ends in, or None for ``()`` (the root file)."""
    return FRAME_ID_SEPARATOR.join(chain) if chain else None


def frames_of(chains: Iterable[tuple[str, ...]]) -> tuple[Frame, ...]:
    """One frame per distinct prefix of ``chains`` (the nodes' include chains), each
    after its parent, in first-seen order.

    A file that includes a file with nodes is a frame even with no nodes of its own.
    """
    frames: dict[str, Frame] = {}
    for chain in chains:
        for depth in range(1, len(chain) + 1):
            prefix = chain[:depth]
            key = frame_id(prefix)
            assert key is not None  # depth >= 1
            if key not in frames:
                path = prefix[-1]
                frames[key] = Frame(
                    id=key, label=PurePath(path).name, path=path, parent=frame_id(prefix[:-1])
                )
    return tuple(frames.values())
