"""HaBinarySensor: a bool in the graph, shown in Home Assistant as a binary sensor."""

from __future__ import annotations

from typing import Optional, Sequence

import numpy as np
from pydantic import Field

from rasl.devices.homeassistant.discovery import binary_sensor_discovery, binary_state_payload
from rasl.devices.homeassistant.entity import (
    EntityIdentity,
    HaEntity,
    HaEntitySettings,
    entity_conflicts,
    entity_identity,
)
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
        super().__init__(config)
        self._fps = config.fps.hz
        self._broker = config.broker_config()
        self._identity = entity_identity("binary_sensor", config, config.id)
        self._entity = HaEntity(self._broker, self._identity, binary_sensor_discovery(self._identity))
        self._value: Optional[bool] = None
        """The value last read; None before the first frame."""
        self._published: Optional[bool] = None
        """The value last published."""

    @property
    def broker_config(self) -> BrokerConfig:
        """The connection this sensor uses."""
        return self._broker

    @property
    def identity(self) -> EntityIdentity:
        """The entity this sensor is."""
        return self._identity

    @classmethod
    def plan_warnings(cls, plan: ExecutionPlan, node_ids: Sequence[str]) -> list[PlanWarning]:
        """``rasl.devices.homeassistant.entity.entity_conflicts`` for these nodes."""
        return entity_conflicts(plan, node_ids)

    async def start(self, ctx: NodeContext) -> None:
        """Open the entity, without waiting for the broker.

        Raises:
            MqttConfigError: If the password's environment variable is not set.
            OSError: If ``tls_ca`` cannot be read.
        """
        await self._entity.open(ctx.resources, ctx.logger, self._publish_value)

    @pull_rate(lambda self: self._fps)
    async def pull(self, tick: TickContext) -> None:
        """Read ``state`` and publish it when it differs from the value last published
        and the session is connected. Never waits on the network."""
        frame = self.inputs.state.read()
        if frame is None:
            return
        self._value = bool(np.any(np.asarray(frame.payload, dtype=np.float32) != 0))
        if self._value != self._published and self._entity.connected:
            self._publish_value()

    async def stop(self, ctx: NodeContext) -> None:
        """Close the entity (its share of the session)."""
        await self._entity.close()

    def _publish_value(self) -> None:
        """Publish the value last read, if there is one (on a connect, and on a change)."""
        if self._value is None:
            return
        self._entity.publish_state(binary_state_payload(self._value))
        self._published = self._value


__all__ = ["HaBinarySensorNode"]
