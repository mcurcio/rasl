"""The MQTT session port: what a node may do with a broker connection.

A session is one client connection to one broker, shared by every node that uses the
same ``BrokerConfig`` (``rasl.devices.mqtt.acquire``). Nodes see only this protocol; the
MQTT library sits behind it in ``rasl.devices.mqtt.aiomqtt_session``, so node logic is
tested with a fake session and no network.

Contract every implementation keeps:

- Nothing here blocks or awaits the network. ``publish`` queues and returns; the
  session's own task does the I/O, so a node may call it from ``pull``.
- Callbacks (message handlers, connection listeners) run on the event loop, never on
  another thread, one at a time. One that raises is logged and does not end the
  session or reach the other callbacks.
- A broker outage never raises into a node: the session reconnects on its own, with a
  growing delay, and tells listeners when the connection comes and goes.
- While disconnected, ``publish`` drops the message (counted and logged, at most once
  per outage). Nodes republish what matters when told the connection is back.
- Every message is sent and every subscription made at QoS 1 (at least once).
- A received message larger than ``MAX_PAYLOAD_BYTES`` (64 KiB in ``AiomqttSession``) is
  dropped and logged, never handed to a handler.
- A topic or filter MQTT cannot carry is refused by ``publish`` or ``subscribe`` with
  ``ValueError``, in the caller, so it never reaches (and drops) the shared connection.
- The session's status topic (``BrokerConfig.status_topic``) reads ``online`` (retained)
  while it is connected. The broker sets ``offline`` (retained, the last will) when the
  connection drops, and the session sets it itself when it closes.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Callable, Protocol


@dataclass(frozen=True, slots=True)
class MqttMessage:
    """One message received on a subscribed topic.

    Attributes:
        topic: The topic it was published to (no wildcards).
        payload: Its body, as sent.
        retained: True when the broker sent it because a subscription was made (the
            topic's retained message), False for a message published while subscribed.
            A node restores its own earlier state from a retained message.
    """

    topic: str
    payload: bytes
    retained: bool


MessageHandler = Callable[[MqttMessage], None]
"""Called on the event loop with each message on a subscribed topic."""

ConnectionListener = Callable[[bool], None]
"""Called on the event loop with True when the session connects, False when it loses
the connection."""


class MqttSubscription(Protocol):
    """A handler or listener registered with a session; close it to stop the calls."""

    def close(self) -> None:
        """Stop calling the handler. Closing twice does nothing the second time.

        Closing the last handler of a topic unsubscribes the session from it.
        """
        ...


class MqttSession(Protocol):
    """One broker connection, shared by the nodes that use it."""

    @property
    def connected(self) -> bool:
        """Whether the session is connected to the broker now."""
        ...

    def publish(self, topic: str, payload: bytes, *, retain: bool) -> None:
        """Queue ``payload`` for ``topic`` and return at once.

        Sent in the order queued, at QoS 1. Dropped while disconnected (see the module).

        Args:
            topic: A topic name, no wildcards.
            payload: The message body.
            retain: Ask the broker to keep it as the topic's retained message.

        Raises:
            ValueError: If ``topic`` is not a topic name (empty, or holds ``+`` or ``#``).
        """
        ...

    def subscribe(self, topic: str, handler: MessageHandler) -> MqttSubscription:
        """Call ``handler`` with every message on ``topic``, from now until closed.

        The session subscribes at once when connected and again after every reconnect,
        so the broker sends the topic's retained message (``MqttMessage.retained``) each
        time. Several handlers may share one topic; each gets every message. A handler
        added to a topic already subscribed makes the session subscribe to it again, so
        it gets the retained message too (and so do the topic's other handlers).

        Args:
            topic: A topic name or filter (``+`` and ``#`` allowed).
            handler: Called on the event loop with each message.

        Returns:
            The subscription; close it to stop.

        Raises:
            ValueError: If ``topic`` is not a valid filter (``#`` not last, ``+`` or ``#``
                inside a level, or empty).
        """
        ...

    def watch(self, listener: ConnectionListener) -> MqttSubscription:
        """Call ``listener`` with the connection state: once at once, from inside this
        call, then at every change.

        On a connect, listeners are called after the status topic reads ``online`` and
        every subscription is made again, so what a listener publishes follows them.

        Args:
            listener: Called on the event loop with True (connected) or False.

        Returns:
            The subscription; close it to stop.
        """
        ...


__all__ = [
    "ConnectionListener",
    "MessageHandler",
    "MqttMessage",
    "MqttSession",
    "MqttSubscription",
]
