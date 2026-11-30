"""A fake MqttSession: records what nodes publish and subscribe, with no network."""

from __future__ import annotations

import structlog

from rasl.devices.mqtt import BrokerConfig, ConnectionListener, MessageHandler, MqttMessage, session_key
from rasl.graph.node import Lease, NodeContext, Wiring
from rasl.runtime.resources import ResourceRegistry


class _Registration:
    def __init__(self, items: list, item: object) -> None:
        self._items = items
        self.item = item
        items.append(self)

    def close(self) -> None:
        if self in self._items:
            self._items.remove(self)


class FakeSession:
    """Keeps the ``MqttSession`` contract in memory; the test drives the connection."""

    def __init__(self) -> None:
        self.connected = False
        self.published: list[tuple[str, bytes, bool]] = []
        self._handlers: list[_Registration] = []
        self._listeners: list[_Registration] = []
        self.closed = False

    def publish(self, topic: str, payload: bytes, *, retain: bool) -> None:
        if self.connected:  # dropped while disconnected, as the contract says
            self.published.append((topic, payload, retain))

    def subscribe(self, topic: str, handler: MessageHandler) -> _Registration:
        return _Registration(self._handlers, (topic, handler))

    def watch(self, listener: ConnectionListener) -> _Registration:
        registration = _Registration(self._listeners, listener)
        listener(self.connected)
        return registration

    @property
    def topics(self) -> list[str]:
        """Topics with a handler now."""
        return [registration.item[0] for registration in self._handlers]

    @property
    def listeners(self) -> int:
        return len(self._listeners)

    def connect(self) -> None:
        self.connected = True
        for registration in list(self._listeners):
            registration.item(True)

    def disconnect(self) -> None:
        self.connected = False
        for registration in list(self._listeners):
            registration.item(False)

    def deliver(self, topic: str, payload: bytes, *, retained: bool = False) -> None:
        message = MqttMessage(topic=topic, payload=payload, retained=retained)
        for registration in list(self._handlers):
            if registration.item[0] == topic:
                registration.item[1](message)

    def on(self, topic: str) -> list[bytes]:
        """Payloads published on ``topic``, in order."""
        return [payload for t, payload, _ in self.published if t == topic]


async def share_fake(registry: ResourceRegistry, config: BrokerConfig) -> tuple[FakeSession, Lease[FakeSession]]:
    """Put a fake session in ``registry`` under ``config``'s key; nodes on ``config`` share it."""
    fake = FakeSession()

    async def _open() -> FakeSession:
        return fake

    async def _close(session: FakeSession) -> None:
        session.closed = True

    lease = await registry.acquire(session_key(config), _open, _close)  # type: ignore[arg-type]
    return fake, lease


def context(registry: ResourceRegistry, node_id: str) -> NodeContext:
    """A NodeContext for ``node_id`` on ``registry``."""
    return NodeContext(
        node_id=node_id,
        logger=structlog.get_logger(),
        resources=registry,
        wiring=Wiring(),
        _start_background=lambda fn, args: None,
    )
