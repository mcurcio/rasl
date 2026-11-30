"""HaLight: a light in Home Assistant whose settings drive the graph."""

from __future__ import annotations

from typing import Annotated, Final, Sequence

from pydantic import Field, field_validator

from rasl.devices.homeassistant.entity import EntityIdentity, HaEntitySettings
from rasl.devices.mqtt import BrokerConfig
from rasl.graph import ExecutionPlan
from rasl.graph.node import BaseNode, NodeContext, PlanWarning, SourceNodeConfig, node
from rasl.graph.ports import NameBlock, PortName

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
            raise NotImplementedError

    def __init__(self, config: Config) -> None:
        """Build the outputs and the entity from ``config``; opens nothing."""
        raise NotImplementedError

    @property
    def broker_config(self) -> BrokerConfig:
        """The connection this light uses."""
        raise NotImplementedError

    @property
    def identity(self) -> EntityIdentity:
        """The entity this light is."""
        raise NotImplementedError

    @classmethod
    def plan_warnings(cls, plan: ExecutionPlan, node_ids: Sequence[str]) -> list[PlanWarning]:
        """``rasl.devices.homeassistant.entity.entity_conflicts`` for these nodes."""
        raise NotImplementedError

    async def start(self, ctx: NodeContext) -> None:
        """Write the initial state to the outputs, subscribe to the command and state
        topics and open the entity, without waiting for the broker.

        Raises:
            MqttConfigError: If the password's environment variable is not set.
            OSError: If ``tls_ca`` cannot be read.
        """
        raise NotImplementedError

    async def stop(self, ctx: NodeContext) -> None:
        """Close the entity (its subscriptions and its share of the session)."""
        raise NotImplementedError


__all__ = ["RESERVED_PORTS", "HaLightNode"]
