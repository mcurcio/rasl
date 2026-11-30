"""MQTT: one shared broker connection for the nodes that use a broker.

- ``session``: the port nodes code against (``MqttSession``): publish, subscribe and
  watch the connection, none of which blocks
- ``settings``: the broker settings every MQTT node takes (``MqttBrokerSettings``) and
  the connection they describe (``BrokerConfig``)
- ``acquire``: sharing one session per ``BrokerConfig`` through ``NodeContext.resources``
- ``aiomqtt_session``: the session over aiomqtt, the one module that imports an MQTT
  library

This package has no nodes of its own; ``rasl.devices.homeassistant`` builds on it.
"""

from rasl.devices.mqtt.acquire import acquire_session, session_key
from rasl.devices.mqtt.session import (
    ConnectionListener,
    MessageHandler,
    MqttMessage,
    MqttSession,
    MqttSubscription,
)
from rasl.devices.mqtt.settings import (
    BrokerConfig,
    MqttBrokerSettings,
    MqttConfigError,
    UsesBroker,
    broker_warnings,
    client_id_conflicts,
)

__all__ = [
    "BrokerConfig",
    "ConnectionListener",
    "MessageHandler",
    "MqttBrokerSettings",
    "MqttConfigError",
    "MqttMessage",
    "MqttSession",
    "MqttSubscription",
    "UsesBroker",
    "acquire_session",
    "broker_warnings",
    "client_id_conflicts",
    "session_key",
]
