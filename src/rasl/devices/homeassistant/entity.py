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

import json
import re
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

from pydantic import Field, model_validator

from rasl.devices.mqtt import (
    BrokerConfig,
    MessageHandler,
    MqttBrokerSettings,
    MqttSession,
    MqttSubscription,
    acquire_session,
    broker_warnings,
)
from rasl.devices.mqtt.settings import TOPIC_SEGMENT_PATTERN
from rasl.graph.node import BaseNode, BaseNodeConfig, Lease, PlanWarning, Resources

if TYPE_CHECKING:
    from rasl.graph import ExecutionPlan

Component = Literal["light", "binary_sensor"]
"""The Home Assistant MQTT platforms rasl publishes."""


class HassEntitySettings(MqttBrokerSettings):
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

    @model_validator(mode="after")
    def _node_id_is_a_topic_level(self) -> "HassEntitySettings":
        """With ``object_id`` unset, refuse a node id that is not one topic level
        (``TOPIC_SEGMENT_PATTERN``): a quoted id may hold ``/``, ``+`` or ``#``, which
        would change the entity's topics or subscribe it to other entities' ones.

        Raises:
            ValueError: Naming the id and asking for an ``object_id``.
        """
        node_id = getattr(self, "id", None)  # the node config this is mixed into has one
        if self.object_id is None and isinstance(node_id, str) and not re.match(TOPIC_SEGMENT_PATTERN, node_id):
            raise ValueError(
                f"node id '{node_id}' cannot be a topic level (letters, digits, _ and - only); set object_id"
            )
        return self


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
        return f"{self.client_id}_{self.object_id}"


def entity_identity(
    component: Component, settings: HassEntitySettings, node_id: str
) -> EntityIdentity:
    """The identity and topics of the entity a node with ``settings`` and ``node_id`` is.

    ``object_id`` and ``name`` default to ``node_id``. A light gets a command topic; a
    binary sensor does not.
    """
    broker = settings.broker_config()
    object_id = settings.object_id or node_id
    base = f"{broker.client_id}/{object_id}"
    topics = EntityTopics(
        discovery=f"{settings.discovery_prefix}/{component}/{broker.client_id}/{object_id}/config",
        state=f"{base}/state",
        command=f"{base}/set" if component == "light" else None,
        availability=broker.status_topic,
    )
    return EntityIdentity(
        component=component,
        client_id=broker.client_id,
        object_id=object_id,
        name=settings.name or node_id,
        topics=topics,
    )


@runtime_checkable
class HassEntityNode(Protocol):
    """A node that is a Home Assistant entity; ``entity_conflicts`` finds them in a plan."""

    @property
    def broker_config(self) -> BrokerConfig:
        """The connection the node uses."""
        ...

    @property
    def identity(self) -> EntityIdentity:
        """The entity it is."""
        ...


def entity_conflicts(plan: "ExecutionPlan", node_ids: Sequence[str]) -> list[PlanWarning]:
    """Every load-time warning about Home Assistant nodes, for a class's ``plan_warnings``.

    - ``rasl.devices.mqtt.broker_warnings``: client id conflicts and a password sent
      without TLS.
    - ``rasl/ha-object-id``: two entity nodes on one broker (host, port) with one
      ``client_id`` and one ``object_id`` share topics, so each overwrites the other's
      state; every one after the first is warned.

    Args:
        plan: The built plan; every ``HassEntityNode`` in it is compared, whatever its class.
        node_ids: The nodes to warn about.

    Returns:
        The warnings, each on a node in ``node_ids``.
    """
    warnings = broker_warnings(plan, node_ids)
    first: dict[tuple[str, int, str, str], str] = {}
    wanted = set(node_ids)
    for node_id, node in plan.nodes.items():
        if not isinstance(node, HassEntityNode):
            continue
        broker, identity = node.broker_config, node.identity
        key = (broker.host, broker.port, identity.client_id, identity.object_id)
        holder = first.setdefault(key, node_id)
        if holder != node_id and node_id in wanted:
            warnings.append(PlanWarning(node_id, "rasl/ha-object-id", (
                f"'{node_id}' and '{holder}' are both entity '{identity.object_id}' of client id "
                f"'{identity.client_id}' on {broker.host}:{broker.port}, so they overwrite each other's state; "
                "give one its own object_id"
            )))
    return warnings


class HassEntity:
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
        self._broker = broker
        self._identity = identity
        self._discovery = json.dumps(dict(discovery)).encode("utf-8")
        self._lease: Optional[Lease[MqttSession]] = None
        self._watch: Optional[MqttSubscription] = None
        self._subscriptions: list[MqttSubscription] = []
        self._logger: Any = None
        self._on_connected: Optional[Callable[[], None]] = None
        self._was_connected = False

    @property
    def connected(self) -> bool:
        """Whether the session is connected now; False before ``open`` and after ``close``."""
        return self._lease is not None and self._lease.value.connected

    async def open(self, resources: Resources, logger: Any, on_connected: Callable[[], None]) -> None:
        """Share the session and watch it, without waiting for the broker.

        On every connect (at once, if the session is already connected) it publishes the
        discovery config, retained, then calls ``on_connected``, where the node publishes
        its state. A lost connection is logged (``hass_entity_offline``) and nothing else:
        the node keeps running on what it has.

        Raises:
            MqttConfigError: If the password's environment variable is not set.
            OSError: If ``tls_ca`` cannot be read.
        """
        self._logger = logger
        self._on_connected = on_connected
        self._lease = await acquire_session(resources, self._broker)
        self._watch = self._lease.value.watch(self._on_connection)

    def _on_connection(self, connected: bool) -> None:
        """On the loop: republish the discovery config and the state on a connect; log a
        lost connection."""
        lease = self._lease
        if lease is None:
            return
        if connected:
            self._was_connected = True
            lease.value.publish(self._identity.topics.discovery, self._discovery, retain=True)
            if self._on_connected is not None:
                self._on_connected()
        elif self._was_connected:
            self._was_connected = False
            if self._logger is not None:
                self._logger.warning(
                    "hass_entity_offline", entity=self._identity.unique_id, **self._broker.describe()
                )

    def publish_state(self, payload: bytes) -> None:
        """Publish ``payload`` to the state topic, retained. Dropped while disconnected
        (``on_connected`` publishes again)."""
        if self._lease is None or not self._lease.value.connected:
            return
        self._lease.value.publish(self._identity.topics.state, payload, retain=True)

    def subscribe(self, topic: str, handler: MessageHandler) -> MqttSubscription:
        """Subscribe ``handler`` to one of this entity's topics (its state or command
        topic); closed by ``close``.

        Raises:
            RuntimeError: If called before ``open``.
        """
        if self._lease is None:
            raise RuntimeError(f"entity '{self._identity.unique_id}' subscribed before it was opened")
        subscription = self._lease.value.subscribe(topic, handler)
        self._subscriptions.append(subscription)
        return subscription

    async def close(self) -> None:
        """Close every subscription, stop watching and release the session. Publishes
        nothing: the entity stays in Home Assistant, unavailable once no session on this
        client id is connected. Closing twice does nothing the second time."""
        subscriptions, self._subscriptions = self._subscriptions, []
        watch, self._watch = self._watch, None
        lease, self._lease = self._lease, None
        self._was_connected = False
        try:
            for subscription in subscriptions:
                subscription.close()
            if watch is not None:
                watch.close()
        finally:
            if lease is not None:
                await lease.release()


class HassEntityNodeBase(BaseNode):
    """What every Home Assistant node shares: its connection, its identity, its link to
    the broker (``self._entity``, opened in the subclass's ``start`` and closed in its
    ``stop``), and the load-time warnings. A subclass's ``Config`` mixes in
    ``HassEntitySettings``; it is an ``HassEntityNode``."""

    def __init__(
        self,
        config: BaseNodeConfig,
        component: Component,
        discovery: Callable[[EntityIdentity], Mapping[str, Any]],
    ) -> None:
        """Build the identity and the entity from ``config``; opens nothing.

        Args:
            config: The node's config, an ``HassEntitySettings``.
            component: The Home Assistant platform it is.
            discovery: Its discovery config, from its identity
                (``rasl.devices.homeassistant.discovery``).
        """
        super().__init__(config)
        assert isinstance(config, HassEntitySettings)
        self._broker = config.broker_config()
        self._identity = entity_identity(component, config, self.id)
        self._entity = HassEntity(self._broker, self._identity, discovery(self._identity))

    @property
    def broker_config(self) -> BrokerConfig:
        """The connection this node uses."""
        return self._broker

    @property
    def identity(self) -> EntityIdentity:
        """The entity this node is."""
        return self._identity

    @property
    def secret_destination(self) -> Optional[BrokerConfig]:
        """``SendsSecret``: the connection, when it sends a password; else None."""
        return self._broker if self._broker.password_env is not None else None

    @classmethod
    def plan_warnings(cls, plan: "ExecutionPlan", node_ids: Sequence[str]) -> list[PlanWarning]:
        """``entity_conflicts`` for these nodes."""
        return entity_conflicts(plan, node_ids)


__all__ = [
    "Component",
    "EntityIdentity",
    "EntityTopics",
    "HassEntity",
    "HassEntityNode",
    "HassEntityNodeBase",
    "HassEntitySettings",
    "entity_conflicts",
    "entity_identity",
]
