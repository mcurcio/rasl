"""Broker settings: the ones every MQTT node takes, and the connection they describe.

``MqttBrokerSettings`` is mixed into a node's ``Config``, so every MQTT node is set up
the same way. ``BrokerConfig`` is what those settings describe: one client connection,
and the key a session is shared under. The password never appears in a config file:
``password_env`` names the environment variable that holds it, read when the session
opens.
"""

from __future__ import annotations

import os
from dataclasses import dataclass
from typing import TYPE_CHECKING, Final, Optional, Protocol, Sequence, runtime_checkable

from pydantic import BaseModel, Field, model_validator

from rasl.graph.node import PlanWarning

if TYPE_CHECKING:
    from rasl.graph import ExecutionPlan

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
        return f"{self.client_id}/status"

    def password(self) -> Optional[str]:
        """The password, read from ``password_env`` now; None when it is unset.

        Raises:
            MqttConfigError: If ``password_env`` names a variable that is not set.
        """
        if self.password_env is None:
            return None
        value = os.environ.get(self.password_env)
        if value is None:
            raise MqttConfigError(
                f"password_env names {self.password_env}, which is not set in rasl's environment"
            )
        return value

    def describe(self) -> dict[str, object]:
        """Log fields: host, port, tls, username and client_id. Never the password."""
        return {
            "host": self.host,
            "port": self.port,
            "tls": self.tls,
            "username": self.username,
            "client_id": self.client_id,
        }


class MqttBrokerSettings(BaseModel):
    """The broker settings every MQTT node takes, mixed into its ``Config``.

    Example config:
        node HassLight tv {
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
        """Refuse ``password_env`` without ``username`` (MQTT sends no password alone),
        and ``tls_ca`` without ``tls`` (it would be ignored and the connection plain).

        Raises:
            ValueError: If ``password_env`` is set and ``username`` is not, or ``tls_ca``
                is set and ``tls`` is off.
        """
        if self.password_env is not None and self.username is None:
            raise ValueError("password_env needs username: MQTT sends no password without a user")
        if self.tls_ca is not None and not self.tls:
            raise ValueError("tls_ca needs tls on: without it the connection is plain and the CA unused")
        return self

    def broker_config(self) -> BrokerConfig:
        """The connection these settings describe, with ``port`` resolved (1883, or
        8883 with ``tls``, when unset). Reads no environment variable."""
        port = self.port if self.port is not None else (MQTTS_PORT if self.tls else MQTT_PORT)
        return BrokerConfig(
            host=self.broker,
            port=port,
            tls=self.tls,
            tls_ca=self.tls_ca,
            username=self.username,
            password_env=self.password_env,
            client_id=self.client_id,
        )


@runtime_checkable
class UsesBroker(Protocol):
    """A node that connects to a broker; ``client_id_conflicts`` finds them in a plan."""

    @property
    def broker_config(self) -> BrokerConfig:
        """The connection the node uses."""
        ...


def _broker_configs(plan: "ExecutionPlan") -> dict[str, BrokerConfig]:
    """Every ``UsesBroker`` node's connection in ``plan``, by node id."""
    return {node_id: node.broker_config for node_id, node in plan.nodes.items() if isinstance(node, UsesBroker)}


def broker_warnings(plan: "ExecutionPlan", node_ids: Sequence[str]) -> list[PlanWarning]:
    """Every load-time warning about broker settings, for a class's ``plan_warnings``:
    ``client_id_conflicts``, and ``rasl/mqtt-cleartext-password`` on a node that sends a
    password with ``tls`` off, where anyone on the path can read it.

    Args:
        plan: The built plan.
        node_ids: The nodes to warn about.

    Returns:
        The warnings, each on a node in ``node_ids``.
    """
    warnings = client_id_conflicts(plan, node_ids)
    configs = _broker_configs(plan)
    for node_id in node_ids:
        config = configs.get(node_id)
        if config is not None and config.password_env is not None and not config.tls:
            warnings.append(PlanWarning(node_id, "rasl/mqtt-cleartext-password", (
                f"'{node_id}' sends the password from {config.password_env} to {config.host}:{config.port} "
                "without tls, so anyone on the network path can read it; turn tls on"
            )))
    return warnings


def client_id_conflicts(plan: "ExecutionPlan", node_ids: Sequence[str]) -> list[PlanWarning]:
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
    configs = _broker_configs(plan)
    warnings: list[PlanWarning] = []
    for node_id in node_ids:
        mine = configs.get(node_id)
        if mine is None:
            continue
        others = [
            other_id
            for other_id, other in configs.items()
            if other_id != node_id
            and (other.host, other.port, other.client_id) == (mine.host, mine.port, mine.client_id)
            and other != mine
        ]
        if others:
            listed = ", ".join(f"'{other_id}'" for other_id in others)
            warnings.append(PlanWarning(node_id, "rasl/mqtt-client-id", (
                f"'{node_id}' and {listed} use client id '{mine.client_id}' on {mine.host}:{mine.port} "
                "with different broker settings, so their connections push each other off; "
                "give them the same settings or each its own client_id"
            )))
    return warnings


__all__ = [
    "MQTTS_PORT",
    "MQTT_PORT",
    "TOPIC_SEGMENT_PATTERN",
    "BrokerConfig",
    "MqttBrokerSettings",
    "MqttConfigError",
    "UsesBroker",
    "broker_warnings",
    "client_id_conflicts",
]
