"""AiomqttSession against an in-process broker (amqtt): status topic and last will,
retained messages, clean close, isolation of a node's failing callback, and an outage
that never raises into the caller."""

from __future__ import annotations

import socket
import ssl

import aiomqtt
import anyio
import pytest
from amqtt.broker import Broker
from structlog.testing import capture_logs

from rasl.devices.mqtt import BrokerConfig, MqttConfigError, MqttMessage
from rasl.devices.mqtt.aiomqtt_session import MAX_PAYLOAD_BYTES, AiomqttSession


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def config(port: int, client_id: str, **changes: object) -> BrokerConfig:
    values: dict[str, object] = dict(
        host="127.0.0.1", port=port, tls=False, tls_ca=None, username=None, password_env=None, client_id=client_id
    )
    values.update(changes)
    return BrokerConfig(**values)  # type: ignore[arg-type]


async def until(condition, timeout: float = 5.0) -> None:
    with anyio.fail_after(timeout):
        while not condition():
            await anyio.sleep(0.005)


@pytest.fixture
async def broker_port():
    port = free_port()
    broker = make_broker(port)
    await broker.start()
    yield port
    await broker.shutdown()


async def test_a_session_announces_itself_publishes_retained_and_closes_cleanly(broker_port: int) -> None:
    rasl = await AiomqttSession.open(config(broker_port, "rasl_a"))
    seen: list[bool] = []
    rasl.watch(seen.append)
    assert seen == [False]  # called at once, from inside watch
    await until(lambda: rasl.connected)
    assert seen == [False, True]
    rasl.publish("rasl_a/light/state", b'{"state": "ON"}', retain=True)

    # Another client sees the status topic and the retained state, as Home Assistant would
    observer = await AiomqttSession.open(config(broker_port, "observer"))
    got: list[MqttMessage] = []
    observer.subscribe("rasl_a/#", got.append)
    await until(lambda: {m.topic for m in got} >= {"rasl_a/status", "rasl_a/light/state"})
    assert all(m.retained for m in got)
    assert MqttMessage("rasl_a/status", b"online", True) in got

    await rasl.close()
    await rasl.close()  # twice does nothing
    assert seen == [False, True]  # listeners are not called on close
    await until(lambda: got[-1].topic == "rasl_a/status" and got[-1].payload == b"offline")
    await observer.close()


async def test_a_closed_subscription_stops_the_handler(broker_port: int) -> None:
    session = await AiomqttSession.open(config(broker_port, "sub"))
    got: list[MqttMessage] = []
    subscription = session.subscribe("sub/x", got.append)
    await until(lambda: session.connected)
    session.publish("sub/x", b"1", retain=False)
    await until(lambda: len(got) == 1)
    subscription.close()
    subscription.close()
    session.publish("sub/x", b"2", retain=False)
    session.publish("sub/marker", b"", retain=False)
    await anyio.sleep(0.1)
    assert [m.payload for m in got] == [b"1"]
    await session.close()


async def test_with_no_broker_it_keeps_trying_and_never_raises() -> None:
    session = await AiomqttSession.open(config(free_port(), "nobody"))
    seen: list[bool] = []
    session.watch(seen.append)
    session.publish("nobody/x", b"dropped", retain=True)  # dropped, not raised
    await anyio.sleep(0.2)
    assert not session.connected
    assert seen == [False]
    with anyio.fail_after(3):
        await session.close()


async def test_an_unset_password_variable_refuses_to_open(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("RASL_TEST_UNSET", raising=False)
    with pytest.raises(MqttConfigError):
        await AiomqttSession.open(config(1883, "x", username="rasl", password_env="RASL_TEST_UNSET"))


async def test_an_unreadable_ca_file_refuses_to_open(tmp_path) -> None:
    with pytest.raises(OSError):
        await AiomqttSession.open(config(8883, "x", tls=True, tls_ca=str(tmp_path / "missing.pem")))


def make_broker(port: int) -> Broker:
    return Broker(
        {
            "listeners": {"default": {"type": "tcp", "bind": f"127.0.0.1:{port}"}},
            "plugins": {"amqtt.plugins.authentication.AnonymousAuthPlugin": {"allow_anonymous": True}},
        }
    )


async def test_after_an_outage_it_reconnects_and_subscribes_again(monkeypatch: pytest.MonkeyPatch) -> None:
    from rasl.devices.mqtt import aiomqtt_session

    monkeypatch.setattr(aiomqtt_session, "reconnect_delay", lambda failures: 0.05)
    port = free_port()
    broker = make_broker(port)
    await broker.start()
    session = await AiomqttSession.open(config(port, "again"))
    seen: list[bool] = []
    session.watch(seen.append)
    got: list[MqttMessage] = []
    session.subscribe("again/x", got.append)
    await until(lambda: session.connected)

    await broker.shutdown()
    await until(lambda: seen[-1] is False)
    session.publish("again/x", b"lost", retain=True)  # dropped while disconnected

    broker = make_broker(port)
    await broker.start()
    try:
        await until(lambda: seen[-1] is True)
        assert seen == [False, True, False, True]
        session.publish("again/x", b"back", retain=False)
        await until(lambda: [m.payload for m in got] == [b"back"])  # the subscription was made again
    finally:
        await session.close()
        await broker.shutdown()


async def test_a_raising_callback_is_logged_and_reaches_neither_the_connection_nor_the_others(
    broker_port: int,
) -> None:
    session = await AiomqttSession.open(config(broker_port, "raise"))

    def boom(_: object) -> None:
        raise RuntimeError("a node's bug")

    session.watch(boom)  # called at once with False: must not raise out of watch
    got: list[MqttMessage] = []
    session.subscribe("raise/x", boom)
    session.subscribe("raise/x", got.append)
    seen: list[bool] = []
    session.watch(seen.append)
    with capture_logs() as logs:
        await until(lambda: session.connected)
        session.publish("raise/x", b"1", retain=False)
        await until(lambda: [m.payload for m in got] == [b"1"])
    assert session.connected and seen == [False, True]
    assert [e["event"] for e in logs].count("mqtt_callback_failed") >= 2  # the listener's True, the message
    session.publish("raise/x", b"2", retain=False)
    await until(lambda: [m.payload for m in got] == [b"1", b"2"])
    await session.close()


async def test_an_abrupt_drop_leaves_the_last_will_offline(
    broker_port: int, monkeypatch: pytest.MonkeyPatch
) -> None:
    from rasl.devices.mqtt import aiomqtt_session

    monkeypatch.setattr(aiomqtt_session, "reconnect_delay", lambda failures: 30.0)  # stay down while we look
    clients: list[aiomqtt.Client] = []
    make = AiomqttSession._client

    def recording(self: AiomqttSession) -> aiomqtt.Client:
        client = make(self)
        if self is rasl:
            clients.append(client)
        return client

    monkeypatch.setattr(AiomqttSession, "_client", recording)
    observer = await AiomqttSession.open(config(broker_port, "will_observer"))
    got: list[MqttMessage] = []
    observer.subscribe("will/status", got.append)
    rasl = await AiomqttSession.open(config(broker_port, "will"))
    await until(lambda: rasl.connected and [m.payload for m in got][-1:] == [b"online"])

    # The socket goes without a DISCONNECT, as when rasl's host loses power or its network
    sock = clients[-1]._client.socket()
    assert sock is not None
    sock.shutdown(socket.SHUT_RDWR)
    await until(lambda: [m.payload for m in got][-1:] == [b"offline"])
    assert got[-1].retained is False  # sent live by the broker, as the will
    await rasl.close()
    await observer.close()


async def test_a_handler_joining_a_subscribed_topic_gets_its_retained_message(broker_port: int) -> None:
    """A reload stops a node and starts its replacement on the same session with no
    await in between; the replacement must still get the retained state."""
    session = await AiomqttSession.open(config(broker_port, "join"))
    await until(lambda: session.connected)
    session.publish("join/state", b"RETAINED", retain=True)
    first: list[MqttMessage] = []
    subscription = session.subscribe("join/state", first.append)
    await until(lambda: len(first) == 1)

    subscription.close()
    second: list[MqttMessage] = []
    session.subscribe("join/state", second.append)  # no yield since the close
    await until(lambda: second == [MqttMessage("join/state", b"RETAINED", True)])
    await session.close()


async def test_a_topic_mqtt_cannot_carry_is_refused_in_the_caller(broker_port: int) -> None:
    session = await AiomqttSession.open(config(broker_port, "bad"))
    with pytest.raises(ValueError):
        session.subscribe("bad/#/set", lambda message: None)
    with pytest.raises(ValueError):
        session.publish("bad/+/state", b"x", retain=False)
    got: list[MqttMessage] = []
    session.subscribe("bad/good", got.append)
    await until(lambda: session.connected)
    session.publish("bad/good", b"1", retain=False)
    await until(lambda: len(got) == 1)
    await session.close()


async def test_a_message_over_the_size_limit_is_dropped_before_any_handler(broker_port: int) -> None:
    session = await AiomqttSession.open(config(broker_port, "big"))
    got: list[bytes] = []
    session.subscribe("big/x", lambda message: got.append(message.payload))
    await until(lambda: session.connected)
    with capture_logs() as logs:
        session.publish("big/x", b"{" + b" " * MAX_PAYLOAD_BYTES + b"}", retain=False)
        session.publish("big/x", b"small", retain=False)
        await until(lambda: got == [b"small"])
    assert [e for e in logs if e["event"] == "mqtt_message_dropped"][0]["reason"] == "too_large"
    await session.close()


async def test_close_sends_what_was_queued_before_offline(broker_port: int) -> None:
    observer = await AiomqttSession.open(config(broker_port, "flush_observer"))
    got: list[MqttMessage] = []
    observer.subscribe("flush/#", got.append)
    session = await AiomqttSession.open(config(broker_port, "flush"))
    await until(lambda: session.connected and observer.connected)
    session.publish("flush/state", b"last", retain=True)
    await session.close()  # in the same loop turn as the publish
    await until(lambda: [m.payload for m in got][-1:] == [b"offline"])
    assert [m.payload for m in got if m.topic == "flush/state"] == [b"last"]
    await observer.close()


async def test_a_connection_that_drops_at_once_backs_off_like_a_refused_one(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A broker that accepts and then drops (a client-id takeover, a refused subscribe)
    must not be retried every second for ever."""
    from rasl.devices.mqtt import aiomqtt_session

    failures: list[int] = []

    def delay(count: int) -> float:
        failures.append(count)
        return 0.001

    class Accepting:
        async def __aenter__(self) -> "Accepting":
            return self

        async def __aexit__(self, *exc: object) -> None:
            return None

    async def drop(self: AiomqttSession, client: object) -> None:
        raise aiomqtt.MqttError("dropped by the broker")

    monkeypatch.setattr(aiomqtt_session, "reconnect_delay", delay)
    monkeypatch.setattr(AiomqttSession, "_client", lambda self: Accepting())
    monkeypatch.setattr(AiomqttSession, "_serve", drop)
    session = await AiomqttSession.open(config(1, "flappy"))
    await until(lambda: len(failures) >= 6)
    await session.close()
    # Logged once (retry_in_s) and waited once per failure: 1, 1, 2, 2, 3, 3 ...
    assert sorted(set(failures[:6])) == [1, 2, 3]


async def test_the_tls_context_is_built_off_the_event_loop(monkeypatch: pytest.MonkeyPatch) -> None:
    import threading

    from rasl.devices.mqtt import aiomqtt_session

    threads: list[threading.Thread] = []

    def create_default_context(cafile: object = None) -> ssl.SSLContext:
        threads.append(threading.current_thread())
        return ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)

    monkeypatch.setattr(aiomqtt_session.ssl, "create_default_context", create_default_context)
    session = await AiomqttSession.open(config(free_port(), "tls", tls=True))
    await session.close()
    assert threads and threads[0] is not threading.main_thread()
