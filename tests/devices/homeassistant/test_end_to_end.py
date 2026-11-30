"""A running graph against an in-process broker (amqtt): Home Assistant's command reaches
an HaLight, flows through the graph, and comes back out of an HaBinarySensor."""

from __future__ import annotations

import json
import socket

import anyio
from amqtt.broker import Broker

from rasl.config.build import parse_config
from rasl.devices.mqtt import BrokerConfig, MqttMessage
from rasl.devices.mqtt.aiomqtt_session import AiomqttSession
from rasl.runtime import Runtime


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


async def until(condition, timeout: float = 5.0) -> None:
    with anyio.fail_after(timeout):
        while not condition():
            await anyio.sleep(0.005)


async def test_home_assistant_turns_the_light_off_and_the_graph_reports_it() -> None:
    port = free_port()
    broker = Broker(
        {
            "listeners": {"default": {"type": "tcp", "bind": f"127.0.0.1:{port}"}},
            "plugins": {"amqtt.plugins.authentication.AnonymousAuthPlugin": {"allow_anonymous": True}},
        }
    )
    await broker.start()
    plan = parse_config(
        f"""graph {{
            node HaLight living {{ broker "127.0.0.1"; port {port}; effects {{ movie; ambient; }} }}
            node HaBinarySensor mirror {{ broker "127.0.0.1"; port {port}; fps 50; connect living.on state; }}
        }}"""
    )
    # Home Assistant's side of the broker
    ha = await AiomqttSession.open(BrokerConfig("127.0.0.1", port, False, None, None, None, "homeassistant"))
    seen: list[MqttMessage] = []
    ha.subscribe("rasl/#", seen.append)
    ha.subscribe("homeassistant/#", seen.append)
    await until(lambda: ha.connected)

    def payloads(topic: str) -> list[bytes]:
        return [m.payload for m in seen if m.topic == topic]

    try:
        async with anyio.create_task_group() as tasks:
            tasks.start_soon(Runtime(plan).run)
            await until(lambda: payloads("rasl/mirror/state") == [b"ON"])
            discovery = json.loads(payloads("homeassistant/light/rasl/living/config")[-1])
            assert discovery["effect_list"] == ["movie", "ambient"]
            assert payloads("rasl/status")[-1] == b"online"

            ha.publish("rasl/living/set", b'{"state": "OFF"}', retain=False)
            await until(lambda: payloads("rasl/mirror/state")[-1:] == [b"OFF"])
            assert json.loads(payloads("rasl/living/state")[-1])["state"] == "OFF"
            tasks.cancel_scope.cancel()
    finally:
        await ha.close()
        await broker.shutdown()
