"""Port names a node takes from its settings.

Some nodes name their ports in their settings (``Compose``'s ``ports``, ``HaLight``'s
``effects``), written as a block of bare names: ``ports { hue; saturation; }``. The
config hands such a block over as a map of names to ``true``; ``NameBlock`` turns it
into the list of names, in the order written. ``PortName`` is a name a ``connect`` line
can reach: the config's port references (``node.port``) take only these.

Example:
    >>> class Config(TransformNodeConfig):
    ...     ports: Annotated[list[PortName], NameBlock]
"""

from __future__ import annotations

from collections.abc import Mapping
from typing import Annotated, Final

from pydantic import BeforeValidator, StringConstraints

PORT_NAME_PATTERN: Final = r"[A-Za-z_][A-Za-z0-9_]*"
"""What a port name may be: a letter or ``_``, then letters, digits and ``_``. The one
home of this rule; the config's port-reference syntax builds on it."""


def names_of_block(value: object) -> object:
    """A block of bare names as the list of its names, in the order written.

    Args:
        value: What the config gave the setting: a map (from ``name { a; b; }``), whose
            keys are the names, or anything else, passed on unchanged for the field's
            own type to check.

    Returns:
        The map's keys as a list, or ``value`` unchanged.
    """
    if isinstance(value, Mapping):
        return list(value.keys())
    return value


PortName = Annotated[str, StringConstraints(pattern=f"^{PORT_NAME_PATTERN}$")]
"""A port name a ``connect`` line can reach (``PORT_NAME_PATTERN``)."""

NameBlock: Final = BeforeValidator(names_of_block)
"""Validator for a list setting that may be written as a block of bare names
(``names_of_block``); use it as ``Annotated[list[...], NameBlock]``."""

__all__ = ["NameBlock", "PORT_NAME_PATTERN", "PortName", "names_of_block"]
