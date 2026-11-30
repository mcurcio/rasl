"""One Home Assistant entity on MQTT: its settings, its topics, and its link to the broker.

Every rasl entity follows one topic layout (``<client_id>`` is the broker setting,
``<object_id>`` the node's, by default its id):

- ``<discovery_prefix>/<component>/<client_id>/<object_id>/config``: the discovery
  config, retained, published on every connect
- ``<client_id>/<object_id>/state``: the entity's state, retained
- ``<client_id>/<object_id>/set``: commands from Home Assistant (lights only)
- ``<client_id>/status``: ``online`` / ``offline``, the session's (``BrokerConfig``),
  shared by every entity on it as the availability topic

Home Assistant groups a rasl's entities under one device named after its client id; an
entity's ``unique_id`` there is ``<client_id>_<object_id>``.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import (
    TYPE_CHECKING,
    Any,
    Callable,
    Literal,
    Mapping,
    Optional,
    Protocol,
    Sequence,
    runtime_checkable,
)

from pydantic import Field

from rasl.devices.mqtt import BrokerConfig, MessageHandler, MqttBrokerSettings, MqttSubscription
from rasl.devices.mqtt.settings import TOPIC_SEGMENT_PATTERN
from rasl.graph.node import Resources

if TYPE_CHECKING:
    from rasl.graph import ExecutionPlan
    from rasl.graph.node import PlanWarning

Component = Literal["light", "binary_sensor"]
"""The Home Assistant MQTT platforms rasl publishes."""


class HaEntitySettings(MqttBrokerSettings):
    """The settings every Home Assistant node takes, mixed into its ``Config``: the
    broker's, and the entity's own."""

    discovery_prefix: str = Field(
        "homeassistant",
        pattern=r"^[A-Za-z0-9_-]+(/[A-Za-z0-9_-]+)*$",
        description="Home Assistant's MQTT discovery prefix",
    )
    object_id: Optional[str] = Field(
        None,
        pattern=TOPIC_SEGMENT_PATTERN,
        description="The entity's topic level and id within this rasl; unset is the node id",
    )
    name: Optional[str] = Field(None, min_length=1, description="The name Home Assistant shows; unset is the node id")


@dataclass(frozen=True, slots=True)
class EntityTopics:
    """The topics of one entity (see the module for the layout).

    Attributes:
        discovery: Where its discovery config goes.
        state: Where its state goes, retained.
        command: Where Home Assistant sends commands; None for an entity that takes none.
        availability: The session's status topic.
    """

    discovery: str
    state: str
    command: Optional[str]
    availability: str


@dataclass(frozen=True, slots=True)
class EntityIdentity:
    """Who an entity is to Home Assistant, and where it lives on the broker.

    Attributes:
        component: Its platform.
        client_id: The broker setting; names the device and starts every topic.
        object_id: Its id within this rasl.
        name: The name Home Assistant shows.
        topics: Its topics.
    """

    component: Component
    client_id: str
    object_id: str
    name: str
    topics: EntityTopics

    @property
    def unique_id(self) -> str:
        """``<client_id>_<object_id>``: the entity's id in Home Assistant."""
        raise NotImplementedError


def entity_identity(
    component: Component, settings: HaEntitySettings, node_id: str
) -> EntityIdentity:
    """The identity and topics of the entity a node with ``settings`` and ``node_id`` is.

    ``object_id`` and ``name`` default to ``node_id``. A light gets a command topic; a
    binary sensor does not.
    """
    raise NotImplementedError


@runtime_checkable
class HaEntityNode(Protocol):
    """A node that is a Home Assistant entity; ``entity_conflicts`` finds them in a plan."""

    @property
    def broker_config(self) -> BrokerConfig:
        """The connection the node uses."""
        ...

    @property
    def identity(self) -> EntityIdentity:
        """The entity it is."""
        ...


def entity_conflicts(plan: "ExecutionPlan", node_ids: Sequence[str]) -> list["PlanWarning"]:
    """Every load-time warning about Home Assistant nodes, for a class's ``plan_warnings``.

    - ``rasl/mqtt-client-id``: ``rasl.devices.mqtt.client_id_conflicts``.
    - ``rasl/ha-object-id``: two entity nodes on one broker (host, port) with one
      ``client_id`` and one ``object_id`` share topics, so each overwrites the other's
      state; every one after the first is warned.

    Args:
        plan: The built plan; every ``HaEntityNode`` in it is compared, whatever its class.
        node_ids: The nodes to warn about.

    Returns:
        The warnings, each on a node in ``node_ids``.
    """
    raise NotImplementedError


class HaEntity:
    """A node's link to the broker as one entity: it shares the session, keeps the
    discovery config published, and publishes and subscribes on the entity's topics.

    Built in the node's ``__init__`` (no I/O); ``open`` in ``start``, ``close`` in ``stop``.
    """

    def __init__(self, broker: BrokerConfig, identity: EntityIdentity, discovery: Mapping[str, Any]) -> None:
        """
        Args:
            broker: The connection.
            identity: The entity.
            discovery: Its discovery config (``rasl.devices.homeassistant.discovery``),
                sent as JSON.
        """
        raise NotImplementedError

    @property
    def connected(self) -> bool:
        """Whether the session is connected now; False before ``open`` and after ``close``."""
        raise NotImplementedError

    async def open(self, resources: Resources, logger: Any, on_connected: Callable[[], None]) -> None:
        """Share the session and watch it, without waiting for the broker.

        On every connect (at once, if the session is already connected) it publishes the
        discovery config, retained, then calls ``on_connected``, where the node publishes
        its state. A lost connection is logged (``ha_entity_offline``) and nothing else:
        the node keeps running on what it has.

        Raises:
            MqttConfigError: If the password's environment variable is not set.
            OSError: If ``tls_ca`` cannot be read.
        """
        raise NotImplementedError

    def publish_state(self, payload: bytes) -> None:
        """Publish ``payload`` to the state topic, retained. Dropped while disconnected
        (``on_connected`` publishes again)."""
        raise NotImplementedError

    def subscribe(self, topic: str, handler: MessageHandler) -> MqttSubscription:
        """Subscribe ``handler`` to one of this entity's topics (its state or command
        topic); closed by ``close``.

        Raises:
            RuntimeError: If called before ``open``.
        """
        raise NotImplementedError

    async def close(self) -> None:
        """Close every subscription, stop watching and release the session. Publishes
        nothing: the entity stays in Home Assistant, unavailable once no session on this
        client id is connected. Closing twice does nothing the second time."""
        raise NotImplementedError


__all__ = [
    "Component",
    "EntityIdentity",
    "EntityTopics",
    "HaEntity",
    "HaEntityNode",
    "HaEntitySettings",
    "entity_conflicts",
    "entity_identity",
]
