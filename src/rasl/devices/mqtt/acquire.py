"""Sharing sessions: nodes with one ``BrokerConfig`` share one session.

A session is a shared resource (``NodeContext.resources``): the first node to ask opens
it, the last to release it closes it, and a live reload that stops and starts nodes on
it keeps it open, so the broker sees no reconnect. A changed setting is another key,
so a reload that changes one opens a new session and closes the old one.

Tests put a fake session in a ``ResourceRegistry`` under ``session_key(config)`` before
starting a node; the node then shares the fake (``Resources.acquire``: the opener's
``open`` applies).
"""

from __future__ import annotations

from typing import cast

from rasl.devices.mqtt.aiomqtt_session import AiomqttSession
from rasl.devices.mqtt.session import MqttSession
from rasl.devices.mqtt.settings import BrokerConfig
from rasl.graph.node import Lease, ResourceKey, Resources


def session_key(config: BrokerConfig) -> ResourceKey[MqttSession]:
    """The key of the session for ``config``: kind ``mqtt.session``, every field of the
    config as its params (the password's variable name, never the password)."""
    return ResourceKey(
        "mqtt.session",
        (
            config.host,
            config.port,
            config.tls,
            config.tls_ca,
            config.username,
            config.password_env,
            config.client_id,
        ),
    )


async def acquire_session(resources: Resources, config: BrokerConfig) -> Lease[MqttSession]:
    """A share of the session for ``config``, opening an ``AiomqttSession`` if none is
    open. Returns without waiting for the broker.

    Raises:
        MqttConfigError: If the password's environment variable is not set.
        OSError: If ``tls_ca`` cannot be read.
    """

    async def _open() -> MqttSession:
        return await AiomqttSession.open(config)

    async def _close(session: MqttSession) -> None:
        await cast(AiomqttSession, session).close()

    return await resources.acquire(session_key(config), _open, _close)


__all__ = ["acquire_session", "session_key"]
