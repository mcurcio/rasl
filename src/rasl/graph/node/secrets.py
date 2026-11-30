"""Where a node sends a secret from rasl's environment, so the graph editor can refuse
an edit that would send one somewhere new.

A node that reads a secret (a password named by an environment variable) and sends it
over the network says where with ``secret_destination``: a value equal for two nodes
exactly when they send the same secret to the same place (for MQTT, the whole
``BrokerConfig``: host, port, TLS, user and the variable's name). ``rasl.config.edit``
compares ``secret_destinations`` of the config before and after a batch of edits and
refuses a batch that adds one, so only the config files' author decides where a secret
goes.
"""

from __future__ import annotations

from typing import TYPE_CHECKING, Hashable, Optional, Protocol, runtime_checkable

if TYPE_CHECKING:
    from rasl.graph import ExecutionPlan


@runtime_checkable
class SendsSecret(Protocol):
    """A node that may send a secret from rasl's environment over the network."""

    @property
    def secret_destination(self) -> Optional[Hashable]:
        """Where it sends the secret, with the secret's name; None when it sends none."""
        ...


def secret_destinations(plan: "ExecutionPlan") -> frozenset[Hashable]:
    """Every ``secret_destination`` of the nodes in ``plan`` that send a secret."""
    found: set[Hashable] = set()
    for node in plan.nodes.values():
        if isinstance(node, SendsSecret):
            destination = node.secret_destination
            if destination is not None:
                found.add(destination)
    return frozenset(found)


__all__ = ["SendsSecret", "secret_destinations"]
