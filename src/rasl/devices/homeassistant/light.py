"""HaLight: a light in Home Assistant whose settings drive the graph."""

from __future__ import annotations

import time
from typing import Annotated, Final, Optional, Sequence

import numpy as np
from pydantic import Field, field_validator

from rasl.devices.homeassistant.discovery import light_discovery
from rasl.devices.homeassistant.entity import (
    EntityIdentity,
    HaEntity,
    HaEntitySettings,
    entity_conflicts,
    entity_identity,
)
from rasl.devices.homeassistant.light_state import (
    LightPayloadError,
    LightState,
    apply_light_command,
    decode_light_state,
    encode_light_state,
)
from rasl.devices.mqtt import BrokerConfig, MqttMessage
from rasl.graph import ExecutionPlan
from rasl.graph.node import BaseNode, NodeContext, PlanWarning, SourceNodeConfig, node
from rasl.graph.ports import NameBlock, OutputPortSpec, PortGroup, PortName
from rasl.signal import BoolPayload, Frame, MatrixPayload

RESERVED_PORTS: Final = frozenset({"on", "brightness"})
"""Output names an effect may not take."""


@node("HaLightNode", "HaLight")
class HaLightNode(BaseNode):
    """A light in Home Assistant (MQTT discovery, JSON schema) with on/off, brightness and
    one effect per name in ``effects``. What Home Assistant sets comes out as outputs, all
    pushed (written as commands arrive, published at the start of the next tick):

    - ``on``: bool, 1 element. Whether the light is on.
    - ``brightness``: matrix, 1 element, 1 column. The output level, 0 to 1: the level
      set while on, 0 while off, so multiplying a look by it blacks the look out when
      the light is off.
    - one output per effect, named as the effect: bool, 1 element, true for the effect
      selected and false for the others, whether the light is on or off. Each can drive
      a ``Crossfade`` selector or mask a ``Math``.

    It echoes every change back to Home Assistant on its state topic, retained. At start
    it writes the initial state (on, full, first effect) and then takes the first
    retained state message the broker sends, if one arrives before any command, as its
    state: its last setting, from before a restart or reload. After that its own state
    is the truth, republished on every reconnect. It publishes no state of its own until
    it has restored one or taken a command, so a first run never overwrites a retained
    setting. A broker outage leaves the outputs as they are.
    """

    class Config(SourceNodeConfig, HaEntitySettings):
        """Broker, entity and effects of an HaLight."""

        effects: Annotated[list[PortName], NameBlock] = Field(
            default_factory=list,
            description="Effect names, as a block: effects { movie; ambient; }. Each is an output and an entry "
            "in Home Assistant's effect list, in this order",
        )

        @field_validator("effects")
        @classmethod
        def _effects_are_outputs(cls, value: list[str]) -> list[str]:
            """Refuse an effect named twice, or named ``on`` or ``brightness``.

            Raises:
                ValueError: Naming the effect.
            """
            seen: set[str] = set()
            for effect in value:
                if effect in RESERVED_PORTS:
                    raise ValueError(f"effect '{effect}' is taken by an output; name it otherwise")
                if effect in seen:
                    raise ValueError(f"effect '{effect}' is named twice")
                seen.add(effect)
            return value

    def __init__(self, config: Config) -> None:
        """Build the outputs and the entity from ``config``; opens nothing."""
        super().__init__(config)
        self._effects: tuple[str, ...] = tuple(config.effects)
        self._broker = config.broker_config()
        self._identity = entity_identity("light", config, config.id)
        self._entity = HaEntity(self._broker, self._identity, light_discovery(self._identity, self._effects))
        self.outputs = PortGroup.outputs(
            on=OutputPortSpec(BoolPayload, count=1, pushed=True, description="Whether the light is on"),
            brightness=OutputPortSpec(
                MatrixPayload, count=1, components=1, pushed=True, description="The level, 0 to 1; 0 while off"
            ),
            **{
                effect: OutputPortSpec(BoolPayload, count=1, pushed=True, description=f"Whether '{effect}' is selected")
                for effect in self._effects
            },
        )
        self._state = LightState.initial(self._effects)
        self._settled = False
        """Whether the state is the node's own: restored or commanded. Until then it publishes none."""
        self._ctx: Optional[NodeContext] = None
        self._topic = f"homeassistant.light.{self.id}"

    @property
    def broker_config(self) -> BrokerConfig:
        """The connection this light uses."""
        return self._broker

    @property
    def identity(self) -> EntityIdentity:
        """The entity this light is."""
        return self._identity

    @classmethod
    def plan_warnings(cls, plan: ExecutionPlan, node_ids: Sequence[str]) -> list[PlanWarning]:
        """``rasl.devices.homeassistant.entity.entity_conflicts`` for these nodes."""
        return entity_conflicts(plan, node_ids)

    async def start(self, ctx: NodeContext) -> None:
        """Write the initial state to the outputs, subscribe to the command and state
        topics and open the entity, without waiting for the broker.

        Raises:
            MqttConfigError: If the password's environment variable is not set.
            OSError: If ``tls_ca`` cannot be read.
        """
        self._ctx = ctx
        self._write_outputs()
        # The entity subscribes only once open; open waits for no broker, so no message
        # can arrive before both subscriptions are made
        try:
            await self._entity.open(ctx.resources, ctx.logger, self._publish_own_state)
            topics = self._identity.topics
            assert topics.command is not None  # a light's identity has one
            self._entity.subscribe(topics.command, self._on_command)
            self._entity.subscribe(topics.state, self._on_state)
        except BaseException:
            await self.stop(ctx)
            raise

    async def stop(self, ctx: NodeContext) -> None:
        """Close the entity (its subscriptions and its share of the session)."""
        self._ctx = None
        await self._entity.close()

    def _publish_own_state(self) -> None:
        """Publish the state, once it is the node's own (see the class)."""
        if self._settled:
            self._entity.publish_state(encode_light_state(self._state))

    def _on_command(self, message: MqttMessage) -> None:
        """On the loop: apply Home Assistant's command, write the outputs and echo the state."""
        try:
            state = apply_light_command(self._state, message.payload, self._effects)
        except LightPayloadError as error:
            if self._ctx is not None:
                self._ctx.logger.warning("ha_light_command_refused", error=str(error), entity=self._identity.unique_id)
            return
        self._settled = True
        self._state = state
        self._write_outputs()
        self._publish_own_state()

    def _on_state(self, message: MqttMessage) -> None:
        """On the loop: take the first retained state message, before any command, as the
        state to restore; ignore every other one (the node's own echoes)."""
        if self._settled or not message.retained:
            return
        try:
            state = decode_light_state(message.payload, self._effects)
        except LightPayloadError as error:
            if self._ctx is not None:
                self._ctx.logger.warning("ha_light_restore_refused", error=str(error), entity=self._identity.unique_id)
            return
        self._settled = True
        self._state = state
        if self._ctx is not None:
            self._ctx.logger.info(
                "ha_light_restored", on=state.on, brightness=state.brightness, effect=state.effect
            )
        self._write_outputs()
        # What was restored may differ from what was retained (an effect since removed)
        self._publish_own_state()

    def _write_outputs(self) -> None:
        """Write the state to every output (published at the start of the next tick)."""
        now = time.monotonic()
        state = self._state

        def write(port: str, payload: MatrixPayload) -> None:
            output = self.outputs.get(port)
            assert output is not None
            output.write(Frame(topic=self._topic, timestamp=now, payload=payload, metadata=self._metadata))

        write("on", BoolPayload(np.array([[state.on]], dtype=np.float32)))
        write("brightness", MatrixPayload(np.array([[state.level]], dtype=np.float32)))
        for effect in self._effects:
            write(effect, BoolPayload(np.array([[effect == state.effect]], dtype=np.float32)))


__all__ = ["RESERVED_PORTS", "HaLightNode"]
