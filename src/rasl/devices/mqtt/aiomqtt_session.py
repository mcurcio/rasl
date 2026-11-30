"""The MQTT session over aiomqtt (an asyncio client built on paho-mqtt).

The one module that imports the MQTT library. ``AiomqttSession`` keeps one connection
up from its own task on the event loop: it connects (paho's blocking connect runs in a
worker thread, so the loop never waits on DNS, TCP or TLS), sets the status topic to
``online``, subscribes again to every topic its handlers want, tells its listeners, then
sends what is queued and hands out what arrives. When the connection fails or drops it
tells its listeners, waits ``reconnect_delay(failures)`` and tries again, for as long as
it is open (aiomqtt's documented reconnection loop).
"""

from __future__ import annotations

import asyncio
from typing import Final

from rasl.devices.mqtt.session import ConnectionListener, MessageHandler, MqttSubscription
from rasl.devices.mqtt.settings import BrokerConfig

RECONNECT_FIRST_SECONDS: Final = 1.0
"""Wait before the first reconnect attempt; it doubles after each failed one."""

RECONNECT_MAX_SECONDS: Final = 60.0
"""Longest wait between reconnect attempts."""

KEEPALIVE_SECONDS: Final = 30
"""MQTT keep-alive: the broker sets the last will when it hears nothing for 1.5 times this."""

CLOSE_TIMEOUT_SECONDS: Final = 2.0
"""Longest ``close`` waits to send ``offline`` and disconnect before it drops the socket."""

PUBLISH_QUEUE_SIZE: Final = 1024
"""Messages queued for sending at most; past it the oldest is dropped (and logged)."""


def reconnect_delay(failures: int) -> float:
    """Seconds to wait after ``failures`` failed connection attempts in a row (1 or
    more): 1, 2, 4 ... capped at ``RECONNECT_MAX_SECONDS``."""
    raise NotImplementedError


class AiomqttSession:
    """``MqttSession`` over aiomqtt: one connection, kept up until ``close``.

    Made by ``open``; use it from the event loop only.
    """

    def __init__(self, config: BrokerConfig, password: str | None, loop: asyncio.AbstractEventLoop) -> None:
        """Hold the settings; connects nothing (``open`` starts the session).

        Args:
            config: The connection.
            password: Its password, already read (``BrokerConfig.password``).
            loop: The event loop the session's task and every callback run on.
        """
        raise NotImplementedError

    @classmethod
    async def open(cls, config: BrokerConfig) -> "AiomqttSession":
        """Start a session on the running loop and return it without waiting for the
        broker: the first connection is made by its task, like every reconnect.

        Raises:
            MqttConfigError: If the password's environment variable is not set.
            OSError: If ``tls_ca`` cannot be read.
        """
        raise NotImplementedError

    @property
    def connected(self) -> bool:
        """Whether the session is connected to the broker now."""
        raise NotImplementedError

    def publish(self, topic: str, payload: bytes, *, retain: bool) -> None:
        """See ``MqttSession.publish``."""
        raise NotImplementedError

    def subscribe(self, topic: str, handler: MessageHandler) -> MqttSubscription:
        """See ``MqttSession.subscribe``."""
        raise NotImplementedError

    def watch(self, listener: ConnectionListener) -> MqttSubscription:
        """See ``MqttSession.watch``."""
        raise NotImplementedError

    async def close(self) -> None:
        """End the session: set the status topic to ``offline``, disconnect cleanly (so
        the broker does not send the last will), and stop the task. Waits at most
        ``CLOSE_TIMEOUT_SECONDS`` for the broker. Listeners are not called. Closing
        twice does nothing the second time."""
        raise NotImplementedError


__all__ = [
    "CLOSE_TIMEOUT_SECONDS",
    "KEEPALIVE_SECONDS",
    "PUBLISH_QUEUE_SIZE",
    "RECONNECT_FIRST_SECONDS",
    "RECONNECT_MAX_SECONDS",
    "AiomqttSession",
    "reconnect_delay",
]
