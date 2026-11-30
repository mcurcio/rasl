"""AiomqttSession against an in-process broker (amqtt): status topic, retained messages,
clean close, and an outage that never raises into the caller."""

from __future__ import annotations

import socket

import anyio
import pytest
from amqtt.broker import Broker

from rasl.devices.mqtt import BrokerConfig, MqttConfigError, MqttMessage
from rasl.devices.mqtt.aiomqtt_session import AiomqttSession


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
