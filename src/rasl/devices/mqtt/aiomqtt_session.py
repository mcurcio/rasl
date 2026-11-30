"""The MQTT session over aiomqtt (an asyncio client built on paho-mqtt).

The one module that imports the MQTT library. ``AiomqttSession`` keeps one connection
up from its own task on the event loop: it connects (paho's blocking connect runs in a
worker thread, so the loop never waits on DNS, TCP or TLS), sets the status topic to
``online``, subscribes again to every topic its handlers want, tells its listeners, then
sends what is queued and hands out what arrives. When the connection fails or drops it
tells its listeners, waits ``reconnect_delay(failures)`` and tries again, for as long as
it is open (aiomqtt's documented reconnection loop). ``failures`` counts attempts in a
row that did not stay up ``STABLE_SECONDS``, so a broker that accepts and then drops at
once is retried ever more slowly, like one that refuses.
"""

from __future__ import annotations

import asyncio
import contextlib
import ssl
from collections import deque
from typing import Callable, Final, Optional

import aiomqtt
import structlog

from rasl.devices.mqtt.session import ConnectionListener, MessageHandler, MqttMessage, MqttSubscription
from rasl.devices.mqtt.settings import BrokerConfig

logger = structlog.get_logger()

ONLINE: Final = b"online"
"""The status topic's payload while the session is connected."""

OFFLINE: Final = b"offline"
"""The status topic's payload once it is not (the last will, or set on ``close``)."""

QOS: Final = 1
"""Every message is sent and every subscription made at least once."""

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

STABLE_SECONDS: Final = 10.0
"""A connection that stays up this long resets the reconnect delay to its first step."""

MAX_PAYLOAD_BYTES: Final = 64 * 1024
"""Received messages larger than this are dropped before any handler sees them (counted
and logged once per connection): what rasl reads is a few hundred bytes of JSON, and a
large one would be parsed on the loop the scheduler shares."""


def reconnect_delay(failures: int) -> float:
    """Seconds to wait after ``failures`` failed connection attempts in a row (1 or
    more): 1, 2, 4 ... capped at ``RECONNECT_MAX_SECONDS``."""
    exponent = min(max(failures, 1) - 1, 32)
    return min(RECONNECT_FIRST_SECONDS * 2.0**exponent, RECONNECT_MAX_SECONDS)


class _Registration:
    """One handler or listener in a session's list; closing it removes it."""

    def __init__(self, remove: Callable[["_Registration"], None]) -> None:
        self._remove: Optional[Callable[["_Registration"], None]] = remove

    def close(self) -> None:
        """Stop the calls. Closing twice does nothing the second time."""
        remove, self._remove = self._remove, None
        if remove is not None:
            remove(self)


class _Handler(_Registration):
    """A message handler on one topic filter."""

    def __init__(self, topic: str, handler: MessageHandler, remove: Callable[["_Registration"], None]) -> None:
        super().__init__(remove)
        self.topic = topic
        self.handler = handler


class _Listener(_Registration):
    """A connection listener."""

    def __init__(self, listener: ConnectionListener, remove: Callable[["_Registration"], None]) -> None:
        super().__init__(remove)
        self.listener = listener


def _payload_bytes(payload: object) -> bytes:
    """A received payload as bytes (paho hands over bytes; aiomqtt allows other types)."""
    if isinstance(payload, (bytes, bytearray)):
        return bytes(payload)
    if payload is None:
        return b""
    return str(payload).encode("utf-8")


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
        self._config = config
        self._password = password
        self._loop = loop
        self._tls_context: Optional[ssl.SSLContext] = None
        self._task: Optional[asyncio.Task[None]] = None
        self._connected = False
        self._closing = False
        self._closed = False
        self._wake = asyncio.Event()
        self._handlers: list[_Handler] = []
        self._listeners: list[_Listener] = []
        self._subscribed: set[str] = set()
        self._resubscribe: set[str] = set()
        self._queue: deque[tuple[str, bytes, bool]] = deque()
        self._dropped = 0
        self._overflowed = 0
        self._oversized = 0

    @classmethod
    async def open(cls, config: BrokerConfig) -> "AiomqttSession":
        """Start a session on the running loop and return it without waiting for the
        broker: the first connection is made by its task, like every reconnect.

        Raises:
            MqttConfigError: If the password's environment variable is not set.
            OSError: If ``tls_ca`` cannot be read.
        """
        password = config.password()
        # Loading the CAs reads files: off the loop, which the scheduler shares
        tls_context = await asyncio.to_thread(ssl.create_default_context, cafile=config.tls_ca) if config.tls else None
        session = cls(config, password, asyncio.get_running_loop())
        session._tls_context = tls_context
        session._task = session._loop.create_task(session._run(), name=f"mqtt-session-{config.client_id}")
        logger.info("mqtt_session_opened", **config.describe())
        return session

    @property
    def connected(self) -> bool:
        """Whether the session is connected to the broker now."""
        return self._connected

    def publish(self, topic: str, payload: bytes, *, retain: bool) -> None:
        """See ``MqttSession.publish``."""
        aiomqtt.Topic(topic)  # raises ValueError on a wildcard or an empty level set
        if self._closing or not self._connected:
            if self._dropped == 0:
                logger.warning("mqtt_publish_dropped", topic=topic, reason="disconnected", **self._config.describe())
            self._dropped += 1
            return
        if len(self._queue) >= PUBLISH_QUEUE_SIZE:
            dropped_topic, _, _ = self._queue.popleft()
            if self._overflowed == 0:
                logger.warning("mqtt_publish_dropped", topic=dropped_topic, reason="queue_full", **self._config.describe())
            self._overflowed += 1
        self._queue.append((topic, bytes(payload), retain))
        self._wake.set()

    def subscribe(self, topic: str, handler: MessageHandler) -> MqttSubscription:
        """See ``MqttSession.subscribe``."""
        aiomqtt.Wildcard(topic)  # raises ValueError: a bad filter must not reach, and drop, the connection
        if topic in self._subscribed:
            # Subscribing again makes the broker send the retained message to this handler too
            self._resubscribe.add(topic)
        registration = _Handler(topic, handler, self._remove_handler)
        self._handlers.append(registration)
        self._wake.set()
        return registration

    def watch(self, listener: ConnectionListener) -> MqttSubscription:
        """See ``MqttSession.watch``."""
        registration = _Listener(listener, self._remove_listener)
        self._listeners.append(registration)
        self._call(listener, self._connected)
        return registration

    async def close(self) -> None:
        """End the session: set the status topic to ``offline``, disconnect cleanly (so
        the broker does not send the last will), and stop the task. Waits at most
        ``CLOSE_TIMEOUT_SECONDS`` for the broker. Listeners are not called. Closing
        twice does nothing the second time."""
        if self._closed:
            return
        self._closed = True
        self._closing = True
        self._listeners.clear()
        self._wake.set()
        task = self._task
        if task is not None and not task.done():
            done, _ = await asyncio.wait({task}, timeout=CLOSE_TIMEOUT_SECONDS)
            if not done:
                task.cancel()
                with contextlib.suppress(asyncio.CancelledError):
                    await task
        self._connected = False
        logger.info("mqtt_session_closed", **self._config.describe())

    def _remove_handler(self, registration: _Registration) -> None:
        """Drop a handler; the sender unsubscribes from a topic no handler wants."""
        self._handlers = [handler for handler in self._handlers if handler is not registration]
        self._wake.set()

    def _remove_listener(self, registration: _Registration) -> None:
        """Drop a listener."""
        self._listeners = [listener for listener in self._listeners if listener is not registration]

    def _call(self, callback: Callable[..., None], *args: object) -> None:
        """Run a node's callback; one that raises is logged and goes no further."""
        try:
            callback(*args)
        except Exception:
            logger.exception("mqtt_callback_failed", **self._config.describe())

    def _set_connected(self, connected: bool) -> None:
        """Record the connection state and tell the listeners when it changed."""
        if connected == self._connected:
            return
        self._connected = connected
        if self._closing:
            return
        for registration in list(self._listeners):
            if registration in self._listeners:
                self._call(registration.listener, connected)

    def _client(self) -> aiomqtt.Client:
        """A new client for one connection attempt."""
        config = self._config
        return aiomqtt.Client(
            config.host,
            config.port,
            identifier=config.client_id,
            username=config.username,
            password=self._password,
            keepalive=KEEPALIVE_SECONDS,
            will=aiomqtt.Will(config.status_topic, OFFLINE, qos=QOS, retain=True),
            tls_context=self._tls_context,
        )

    async def _run(self) -> None:
        """Connect, serve the connection, and reconnect after a growing delay, until
        ``close``."""
        failures = 0
        while not self._closing:
            connected_at: Optional[float] = None
            try:
                async with self._client() as client:
                    connected_at = self._loop.time()
                    await self._serve(client)
            except Exception as error:  # a broker outage, or anything else: never end the session
                if connected_at is not None and self._loop.time() - connected_at >= STABLE_SECONDS:
                    failures = 0
                failures += 1
                lost = self._connected
                self._lose_connection()
                logger.warning(
                    "mqtt_connection_lost" if lost else "mqtt_connect_failed",
                    error=str(error),
                    retry_in_s=reconnect_delay(failures),
                    **self._config.describe(),
                )
            else:
                self._lose_connection()
            if self._closing:
                return
            self._wake.clear()
            with contextlib.suppress(asyncio.TimeoutError):
                # A close ends the wait at once
                await asyncio.wait_for(self._wait_closing(), timeout=reconnect_delay(failures))

    async def _wait_closing(self) -> None:
        """Return once ``close`` has been called."""
        while not self._closing:
            self._wake.clear()
            await self._wake.wait()

    def _lose_connection(self) -> None:
        """Forget the connection: what was queued is dropped, listeners are told."""
        self._subscribed.clear()
        self._resubscribe.clear()
        if self._queue:
            self._dropped += len(self._queue)
            self._queue.clear()
        self._set_connected(False)

    async def _serve(self, client: aiomqtt.Client) -> None:
        """One connection: announce it, then send and receive until it drops (raising
        ``MqttError``) or the session closes (returning, so the client disconnects
        cleanly)."""
        await client.publish(self._config.status_topic, ONLINE, qos=QOS, retain=True)
        await self._sync_subscriptions(client)
        if self._dropped or self._overflowed:
            logger.info(
                "mqtt_reconnected", dropped=self._dropped, overflowed=self._overflowed, **self._config.describe()
            )
        self._dropped = self._overflowed = self._oversized = 0
        logger.info("mqtt_connected", **self._config.describe())
        self._set_connected(True)
        sender = asyncio.ensure_future(self._send(client))
        receiver = asyncio.ensure_future(self._receive(client))
        try:
            done, _ = await asyncio.wait({sender, receiver}, return_when=asyncio.FIRST_COMPLETED)
        finally:
            for task in (sender, receiver):
                task.cancel()
            await asyncio.gather(sender, receiver, return_exceptions=True)
        for task in done:
            error = task.exception()
            if error is not None:
                raise error

    async def _sync_subscriptions(self, client: aiomqtt.Client) -> None:
        """Subscribe to every topic a handler wants, again to one a new handler joined
        (so the broker resends its retained message), and unsubscribe from the rest."""
        wanted = {registration.topic for registration in self._handlers}
        again, self._resubscribe = self._resubscribe & wanted & self._subscribed, set()
        for topic in sorted((wanted - self._subscribed) | again):
            await client.subscribe(topic, qos=QOS)
            self._subscribed.add(topic)
        for topic in sorted(self._subscribed - wanted):
            await client.unsubscribe(topic)
            self._subscribed.discard(topic)

    async def _send(self, client: aiomqtt.Client) -> None:
        """Make the subscriptions handlers want and send what is queued, in order, until
        the session closes; then send what is still queued (``publish`` takes no more once
        closing), set the status topic to ``offline`` and return."""
        while not self._closing:
            self._wake.clear()
            await self._sync_subscriptions(client)
            await self._flush(client)
            if not self._closing:
                # Set by anything that happened since the clear above, so nothing is missed
                await self._wake.wait()
        await self._flush(client)
        await client.publish(self._config.status_topic, OFFLINE, qos=QOS, retain=True)

    async def _flush(self, client: aiomqtt.Client) -> None:
        """Send every queued message, in order."""
        while self._queue:
            topic, payload, retain = self._queue.popleft()
            await client.publish(topic, payload, qos=QOS, retain=retain)

    async def _receive(self, client: aiomqtt.Client) -> None:
        """Hand every message to the handlers whose topic filter it matches."""
        async for message in client.messages:
            payload = _payload_bytes(message.payload)
            if len(payload) > MAX_PAYLOAD_BYTES:
                if self._oversized == 0:
                    logger.warning(
                        "mqtt_message_dropped",
                        topic=message.topic.value,
                        size=len(payload),
                        reason="too_large",
                        **self._config.describe(),
                    )
                self._oversized += 1
                continue
            received = MqttMessage(topic=message.topic.value, payload=payload, retained=bool(message.retain))
            for registration in list(self._handlers):
                if registration in self._handlers and message.topic.matches(registration.topic):
                    self._call(registration.handler, received)


__all__ = [
    "CLOSE_TIMEOUT_SECONDS",
    "KEEPALIVE_SECONDS",
    "MAX_PAYLOAD_BYTES",
    "PUBLISH_QUEUE_SIZE",
    "RECONNECT_FIRST_SECONDS",
    "RECONNECT_MAX_SECONDS",
    "STABLE_SECONDS",
    "AiomqttSession",
    "reconnect_delay",
]
