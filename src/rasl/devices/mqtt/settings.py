"""Broker settings: the ones every MQTT node takes, and the connection they describe.

``MqttBrokerSettings`` is mixed into a node's ``Config``, so every MQTT node is set up
the same way. ``BrokerConfig`` is what those settings describe: one client connection,
and the key a session is shared under. The password never appears in a config file:
``password_env`` names the environment variable that holds it, read when the session
opens.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import TYPE_CHECKING, Final, Optional, Protocol, Sequence, runtime_checkable

from pydantic import BaseModel, Field, model_validator

if TYPE_CHECKING:
    from rasl.graph import ExecutionPlan
    from rasl.graph.node import PlanWarning

MQTT_PORT: Final = 1883
"""The broker port when ``tls`` is off and ``port`` is unset."""

MQTTS_PORT: Final = 8883
"""The broker port when ``tls`` is on and ``port`` is unset."""

TOPIC_SEGMENT_PATTERN: Final = r"^[A-Za-z0-9_-]+$"
"""One topic level rasl names from a setting: no ``/``, ``+``, ``#`` or spaces."""


class MqttConfigError(ValueError):
    """The broker settings cannot be used as written (the password's environment
    variable is not set). A node's ``start`` raises it; it is not a broker outage."""


@dataclass(frozen=True, slots=True)
class BrokerConfig:
    """One client connection to one broker. Nodes with equal configs share a session.

    Attributes:
        host: The broker's host name or IP address.
        port: Its TCP port.
        tls: Connect over TLS, checking the broker's certificate.
        tls_ca: A CA certificate file (PEM) to check it against; None uses the
            system's trusted CAs.
        username: The user to sign in as; None signs in anonymously.
        password_env: The environment variable holding the password; None for none.
        client_id: The MQTT client id, and the first level of every topic rasl
            publishes on this broker. Unique per rasl on one broker.
    """

    host: str
    port: int
    tls: bool
    tls_ca: Optional[str]
    username: Optional[str]
    password_env: Optional[str]
    client_id: str

    @property
    def status_topic(self) -> str:
        """``<client_id>/status``: ``online`` while the session is connected, else
        ``offline`` (retained; see ``rasl.devices.mqtt.session``)."""
        raise NotImplementedError

    def password(self) -> Optional[str]:
        """The password, read from ``password_env`` now; None when it is unset.

        Raises:
            MqttConfigError: If ``password_env`` names a variable that is not set.
        """
        raise NotImplementedError

    def describe(self) -> dict[str, object]:
        """Log fields: host, port, tls, username and client_id. Never the password."""
        raise NotImplementedError


class MqttBrokerSettings(BaseModel):
    """The broker settings every MQTT node takes, mixed into its ``Config``.

    Example config:
        node HaLight tv {
            broker mqtt.example.lan;
            username rasl;
            password_env RASL_MQTT_PASSWORD;
        }
    """

    broker: str = Field(..., min_length=1, description="The broker's host name or IP address")
    port: Optional[int] = Field(
        None, ge=1, le=65535, description="The broker's TCP port; unset is 1883, or 8883 with tls"
    )
    tls: bool = Field(False, description="Connect over TLS, checking the broker's certificate")
    tls_ca: Optional[str] = Field(
        None, description="A CA certificate file (PEM) to check the broker against; unset uses the system's"
    )
    username: Optional[str] = Field(None, min_length=1, description="The user to sign in as; unset is anonymous")
    password_env: Optional[str] = Field(
        None,
        pattern=r"^[A-Za-z_][A-Za-z0-9_]*$",
        description="The environment variable holding the password (never the password itself)",
    )
    client_id: str = Field(
        "rasl",
        pattern=TOPIC_SEGMENT_PATTERN,
        description="MQTT client id and first topic level; give each rasl on one broker its own",
    )

    @model_validator(mode="after")
    def _password_needs_username(self) -> "MqttBrokerSettings":
        """Refuse ``password_env`` without ``username`` (MQTT sends no password alone).

        Raises:
            ValueError: If ``password_env`` is set and ``username`` is not.
        """
        raise NotImplementedError

    def broker_config(self) -> BrokerConfig:
        """The connection these settings describe, with ``port`` resolved (1883, or
        8883 with ``tls``, when unset). Reads no environment variable."""
        raise NotImplementedError


@runtime_checkable
class UsesBroker(Protocol):
    """A node that connects to a broker; ``client_id_conflicts`` finds them in a plan."""

    @property
    def broker_config(self) -> BrokerConfig:
        """The connection the node uses."""
        ...


def client_id_conflicts(plan: "ExecutionPlan", node_ids: Sequence[str]) -> list["PlanWarning"]:
    """Warnings for nodes that would fight over one client id.

    Two connections with one ``client_id`` on one broker (host and port) push each other
    off in turn, so two nodes whose ``BrokerConfig`` share host, port and client id but
    differ otherwise (a user, TLS) each get a ``rasl/mqtt-client-id`` warning on their
    line. Every node in ``plan`` that is ``UsesBroker`` is compared, whatever its class.

    Args:
        plan: The built plan.
        node_ids: The nodes to warn about (a class's own, from its ``plan_warnings``).

    Returns:
        One warning per node in ``node_ids`` that conflicts with another node.
    """
    raise NotImplementedError


__all__ = [
    "MQTTS_PORT",
    "MQTT_PORT",
    "TOPIC_SEGMENT_PATTERN",
    "BrokerConfig",
    "MqttBrokerSettings",
    "MqttConfigError",
    "UsesBroker",
    "client_id_conflicts",
]
