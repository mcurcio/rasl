"""HassLight and HassBinarySensor through the session port, on a fake session: what reaches
Home Assistant, what comes out of the outputs, and how a restart restores the light."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import numpy as np
import pytest
from structlog.testing import capture_logs

from rasl.config import ConfigError
from rasl.config.build import parse_config
from rasl.graph.node import TickContext
from rasl.runtime.resources import ResourceRegistry
from rasl.signal import BoolPayload, Frame, MatrixPayload
from tests.devices.mqtt.fake import FakeSession, context, share_fake

LIGHT = 'node HassLight living { broker mqtt.example.lan; name "Living Room"; effects { movie; ambient; } }'
SENSOR = 'node HassBinarySensor tv { broker mqtt.example.lan; name "TV"; connect on state; }'
DISCOVERY = "homeassistant/light/rasl/living/config"
STATE = "rasl/living/state"
COMMAND = "rasl/living/set"


def build(*lines: str):
    plan = parse_config("graph {\n    node literal on matrix [[1]];\n" + "\n".join(lines) + "\n}\n")
    return plan


@pytest.fixture
async def registry():
    registry = ResourceRegistry()
    yield registry
    await registry.close_all()


class Outputs:
    """The last frame a node wrote to each output."""

    def __init__(self, node: Any) -> None:
        self.last: dict[str, Frame] = {}
        for port in node.outputs:
            def record(frame: Frame, name: str = port.name, write=port.write) -> None:
                self.last[name] = frame
                write(frame)

            port.write = record

    def value(self, port: str) -> float:
        return float(np.asarray(self.last[port].payload).ravel()[0])

    def state(self) -> dict[str, float]:
        return {name: self.value(name) for name in self.last}


async def started_light(registry: ResourceRegistry, line: str = LIGHT) -> tuple[Any, FakeSession, Outputs]:
    node = build(line).nodes["living"]
    fake, _ = await share_fake(registry, node.broker_config)
    outputs = Outputs(node)
    await node.start(context(registry, "living"))
    return node, fake, outputs


async def test_light_outputs_start_on_full_in_the_first_effect(registry: ResourceRegistry) -> None:
    node, fake, outputs = await started_light(registry)
    assert outputs.state() == {"on": 1.0, "brightness": 1.0, "movie": 1.0, "ambient": 0.0}
    assert isinstance(outputs.last["on"].payload, BoolPayload)
    assert type(outputs.last["brightness"].payload) is MatrixPayload
    assert sorted(fake.topics) == [COMMAND, STATE]
    assert fake.published == []  # not connected yet: nothing waited for, nothing sent
    await node.stop(context(registry, "living"))


async def test_on_connect_it_publishes_discovery_but_no_state_of_its_own_yet(registry: ResourceRegistry) -> None:
    node, fake, _ = await started_light(registry)
    fake.connect()
    assert [(t, r) for t, _, r in fake.published] == [(DISCOVERY, True)]
    discovery = json.loads(fake.on(DISCOVERY)[0])
    assert discovery["effect_list"] == ["movie", "ambient"]
    assert discovery["name"] == "Living Room"
    await node.stop(context(registry, "living"))


async def test_a_command_drives_the_outputs_and_is_echoed_retained(registry: ResourceRegistry) -> None:
    node, fake, outputs = await started_light(registry)
    fake.connect()
    fake.deliver(COMMAND, b'{"state": "ON", "brightness": 51, "effect": "ambient"}')
    assert outputs.state() == {"on": 1.0, "brightness": pytest.approx(0.2), "movie": 0.0, "ambient": 1.0}
    assert (STATE, b'{"state": "ON", "brightness": 51, "color_mode": "brightness", "effect": "ambient"}', True) in fake.published

    fake.deliver(COMMAND, b'{"state": "OFF"}')
    assert outputs.state() == {"on": 0.0, "brightness": 0.0, "movie": 0.0, "ambient": 1.0}
    assert json.loads(fake.on(STATE)[-1])["state"] == "OFF"

    published = len(fake.published)
    fake.deliver(COMMAND, b'{"state": "ON", "effect": "disco"}')  # refused, logged
    assert len(fake.published) == published and outputs.value("on") == 0.0
    await node.stop(context(registry, "living"))


async def test_a_retained_state_restores_the_light_once(registry: ResourceRegistry) -> None:
    node, fake, outputs = await started_light(registry)
    fake.connect()
    fake.deliver(STATE, b'{"state": "ON", "brightness": 64}', retained=False)  # not retained: ignored
    assert outputs.value("brightness") == 1.0
    fake.deliver(STATE, b'{"state": "OFF", "brightness": 128, "effect": "ambient"}', retained=True)
    assert outputs.state() == {"on": 0.0, "brightness": 0.0, "movie": 0.0, "ambient": 1.0}
    assert json.loads(fake.on(STATE)[-1]) == {
        "state": "OFF", "brightness": 128, "color_mode": "brightness", "effect": "ambient"
    }
    # Its own state is the truth now: a later retained copy is not taken again
    fake.deliver(STATE, b'{"state": "ON"}', retained=True)
    assert outputs.value("on") == 0.0
    # ...and it is republished on every reconnect, after the discovery config
    fake.disconnect()
    fake.published.clear()
    fake.connect()
    assert [t for t, _, _ in fake.published] == [DISCOVERY, STATE]
    await node.stop(context(registry, "living"))


async def test_a_command_before_any_retained_state_wins(registry: ResourceRegistry) -> None:
    node, fake, outputs = await started_light(registry)
    fake.connect()
    fake.deliver(COMMAND, b'{"state": "OFF"}')
    fake.deliver(STATE, b'{"state": "ON", "brightness": 10}', retained=True)
    assert outputs.value("on") == 0.0
    await node.stop(context(registry, "living"))


async def test_an_unreadable_retained_state_is_refused_and_a_readable_one_still_taken(
    registry: ResourceRegistry,
) -> None:
    node, fake, outputs = await started_light(registry)
    fake.connect()
    before = outputs.state()
    with capture_logs() as logs:
        fake.deliver(STATE, b'{"state": "ON", "brightness": NaN}', retained=True)
    assert [e["event"] for e in logs] == ["hass_light_restore_refused"]
    assert outputs.state() == before
    assert fake.on(STATE) == []  # still not its own state: nothing published over the broker's
    fake.deliver(STATE, b'{"state": "OFF", "brightness": 128, "effect": "ambient"}', retained=True)
    assert outputs.state() == {"on": 0.0, "brightness": 0.0, "movie": 0.0, "ambient": 1.0}
    assert json.loads(fake.on(STATE)[-1])["state"] == "OFF"
    await node.stop(context(registry, "living"))


async def test_a_lost_connection_is_logged_once(registry: ResourceRegistry) -> None:
    node, fake, _ = await started_light(registry)
    with capture_logs() as logs:
        fake.disconnect()  # never connected: nothing to report
        fake.connect()
        fake.disconnect()
        fake.disconnect()
    assert [e["event"] for e in logs] == ["hass_entity_offline"]
    await node.stop(context(registry, "living"))


@pytest.mark.parametrize("node_id", ['"a/#"', '"+"', '"a.b"', '"two words"'])
def test_a_node_id_that_is_not_a_topic_level_needs_an_object_id(node_id: str) -> None:
    """Else the id lands in the topics: '+' would subscribe to every other light's."""
    with pytest.raises(ConfigError, match="set object_id"):
        build(f"node HassLight {node_id} {{ broker mqtt.example.lan; }}")
    with pytest.raises(ConfigError, match="set object_id"):
        build(f"node HassBinarySensor {node_id} {{ broker mqtt.example.lan; connect on state; }}")
    build(f"node HassLight {node_id} {{ broker mqtt.example.lan; object_id fine; }}")


async def test_a_restart_restores_the_last_setting(registry: ResourceRegistry) -> None:
    """A reload stops the node and starts a new one on the same session; the broker hands
    the new one the state the old one left retained."""
    first, fake, _ = await started_light(registry)
    fake.connect()
    fake.deliver(COMMAND, b'{"state": "ON", "brightness": 102, "effect": "ambient"}')
    retained = fake.on(STATE)[-1]
    await first.stop(context(registry, "living"))
    assert fake.topics == [] and fake.listeners == 0

    second = build(LIGHT).nodes["living"]
    outputs = Outputs(second)
    await second.start(context(registry, "living"))
    assert outputs.value("movie") == 1.0  # the initial state, until the broker answers
    fake.deliver(STATE, retained, retained=True)
    assert outputs.state() == {"on": 1.0, "brightness": pytest.approx(0.4), "movie": 0.0, "ambient": 1.0}
    await second.stop(context(registry, "living"))


async def test_an_outage_leaves_the_outputs_as_they_are(registry: ResourceRegistry) -> None:
    node, fake, outputs = await started_light(registry)
    fake.connect()
    fake.deliver(COMMAND, b'{"state": "ON", "brightness": 51}')
    before = outputs.state()
    fake.disconnect()
    assert outputs.state() == before
    await node.stop(context(registry, "living"))


async def test_stopping_the_last_node_closes_the_session(registry: ResourceRegistry) -> None:
    node = build(LIGHT).nodes["living"]
    fake, lease = await share_fake(registry, node.broker_config)
    await node.start(context(registry, "living"))
    await node.stop(context(registry, "living"))
    await node.stop(context(registry, "living"))  # twice does nothing
    assert not fake.closed  # the test still holds its share
    await lease.release()
    assert fake.closed


@pytest.mark.parametrize("effects", ["effects { on; }", "effects { brightness; }", "effects movie movie;"])
def test_effects_may_not_shadow_outputs_or_repeat(effects: str) -> None:
    with pytest.raises(ConfigError):
        build(f"node HassLight living {{ broker h; {effects} }}")


def test_an_effect_must_be_a_port_name() -> None:
    with pytest.raises(ConfigError):
        build('node HassLight living { broker h; effects "two words"; }')


def test_effects_are_outputs_a_crossfade_and_math_can_read() -> None:
    plan = build(
        LIGHT,
        "node literal red color:srgb [[1, 0, 0]];",
        "node literal blue color:srgb [[0, 0, 1]];",
        "node Crossfade look { connect red input0; connect blue input1; connect living.ambient selector; }",
        "node Math dimmed { operation multiply; connect look a; connect living.brightness b; }",
    )
    assert list(plan.nodes["living"].outputs.names) == ["on", "brightness", "movie", "ambient"]


def tick() -> TickContext:
    return TickContext(tick=0, t=0.0, dt=0.0, wall_time=0.0)


def feed(node: Any, value: float) -> None:
    node.inputs.state._write(Frame(topic="t", timestamp=0.0, payload=BoolPayload(np.array([[value]], dtype=np.float32))))


async def test_binary_sensor_publishes_on_change_and_on_reconnect(registry: ResourceRegistry) -> None:
    node = build(SENSOR).nodes["tv"]
    fake, _ = await share_fake(registry, node.broker_config)
    await node.start(context(registry, "tv"))
    await node.pull(tick())  # no frame yet
    fake.connect()
    assert [t for t, _, _ in fake.published] == ["homeassistant/binary_sensor/rasl/tv/config"]  # no state: unknown
    assert json.loads(fake.published[0][1])["payload_on"] == "ON"

    feed(node, 1.0)
    await node.pull(tick())
    await node.pull(tick())  # unchanged: not sent again
    assert fake.on("rasl/tv/state") == [b"ON"]
    assert fake.published[-1][2] is True  # retained

    fake.disconnect()
    feed(node, 0.0)
    await node.pull(tick())  # disconnected: nothing sent
    fake.connect()  # the reconnect sends the value then
    assert fake.on("rasl/tv/state") == [b"ON", b"OFF"]
    await node.pull(tick())
    assert fake.on("rasl/tv/state") == [b"ON", b"OFF"]
    await node.stop(context(registry, "tv"))
    assert fake.listeners == 0


def test_the_same_object_id_twice_is_warned_on_the_later_node() -> None:
    plan = build(
        LIGHT,
        "node HassBinarySensor living2 { broker mqtt.example.lan; object_id living; connect on state; }",
        SENSOR,
    )
    light, sensor = type(plan.nodes["living"]), type(plan.nodes["tv"])
    assert light.plan_warnings(plan, ["living"]) == []
    warnings = sensor.plan_warnings(plan, ["living2", "tv"])
    assert [(w.node_id, w.code) for w in warnings] == [("living2", "rasl/ha-object-id")]


async def test_an_unset_password_variable_fails_start(
    registry: ResourceRegistry, monkeypatch: pytest.MonkeyPatch
) -> None:
    from rasl.devices.mqtt import MqttConfigError

    monkeypatch.delenv("RASL_TEST_UNSET", raising=False)
    node = build(
        "node HassLight living { broker mqtt.example.lan; username rasl; password_env RASL_TEST_UNSET; }"
    ).nodes["living"]
    with pytest.raises(MqttConfigError):
        await node.start(context(registry, "living"))
    assert registry._entries == {}


def test_the_docs_example_builds_with_the_light_driving_the_look() -> None:
    docs = (Path(__file__).parents[3] / "docs" / "nodes.md").read_text()
    section = docs.split("### Example: Home Assistant controls the lights and sees the TV", 1)[1]
    plan = parse_config(section.split("```nginx", 1)[1].split("```", 1)[0])
    wired = {(e.source_port, e.target, e.target_port) for e in plan.adjacency["living_room"]}
    assert wired == {("ambient", "look", "selector"), ("brightness", "dimmed", "b")}
    assert [(e.target, e.target_port) for e in plan.adjacency["tv_on"]] == [("tv", "state")]
