"""HaBinarySensor: a bool in the graph, shown in Home Assistant as a binary sensor."""

from __future__ import annotations

from typing import Sequence

from pydantic import Field

from rasl.devices.homeassistant.entity import EntityIdentity, HaEntitySettings
from rasl.devices.mqtt import BrokerConfig
from rasl.graph import ExecutionPlan
from rasl.graph.node import BaseNode, NodeContext, PlanWarning, SinkNodeConfig, TickContext, node, pull_rate
from rasl.graph.ports import InputPortSpec, PortGroup
from rasl.signal import BoolPayload
from rasl.units import Frequency


@node("HaBinarySensorNode", "HaBinarySensor")
class HaBinarySensorNode(BaseNode):
    """A binary sensor in Home Assistant (MQTT discovery) that shows the ``state`` input.

    ``fps`` times a second it reads ``state`` (bool, 1 element; a matrix is taken as
    true when non-zero). When the value differs from the one last published it publishes
    ``ON`` or ``OFF`` to the state topic, retained, at once while connected. On every
    connect it publishes the discovery config and then the current value. Before its
    first frame it publishes no state, so Home Assistant shows the sensor as unknown.
    A broker outage drops what it would publish; the reconnect sends the value then.
    """

    class Config(SinkNodeConfig, HaEntitySettings):
        """Broker, entity and read rate of an HaBinarySensor."""

        fps: Frequency = Field(Frequency("10hz"), description="How often it reads its input (e.g. '10', '10hz')")

    inputs = PortGroup.inputs(state=InputPortSpec(BoolPayload, count=1, description="The value to show"))

    def __init__(self, config: Config) -> None:
        """Build the entity from ``config``; opens nothing."""
        raise NotImplementedError

    @property
    def broker_config(self) -> BrokerConfig:
        """The connection this sensor uses."""
        raise NotImplementedError

    @property
    def identity(self) -> EntityIdentity:
        """The entity this sensor is."""
        raise NotImplementedError

    @classmethod
    def plan_warnings(cls, plan: ExecutionPlan, node_ids: Sequence[str]) -> list[PlanWarning]:
        """``rasl.devices.homeassistant.entity.entity_conflicts`` for these nodes."""
        raise NotImplementedError

    async def start(self, ctx: NodeContext) -> None:
        """Open the entity, without waiting for the broker.

        Raises:
            MqttConfigError: If the password's environment variable is not set.
            OSError: If ``tls_ca`` cannot be read.
        """
        raise NotImplementedError

    @pull_rate(lambda self: self._fps)
    async def pull(self, tick: TickContext) -> None:
        """Read ``state`` and publish it when it differs from the value last published
        and the session is connected. Never waits on the network."""
        raise NotImplementedError

    async def stop(self, ctx: NodeContext) -> None:
        """Close the entity (its share of the session)."""
        raise NotImplementedError


__all__ = ["HaBinarySensorNode"]
