"""Broker settings: the connection they describe, the password from the environment, and
the warnings about nodes that would fight over one client id."""

from __future__ import annotations

import dataclasses

import pytest
from pydantic import ValidationError

from rasl.config.build import parse_config
from rasl.devices.mqtt import (
    BrokerConfig,
    MqttBrokerSettings,
    MqttConfigError,
    broker_warnings,
    client_id_conflicts,
    session_key,
)
from rasl.devices.mqtt.aiomqtt_session import RECONNECT_MAX_SECONDS, reconnect_delay


def test_the_port_follows_tls_when_unset() -> None:
    assert MqttBrokerSettings(broker="mqtt.example.lan").broker_config().port == 1883
    assert MqttBrokerSettings(broker="mqtt.example.lan", tls=True).broker_config().port == 8883
    assert MqttBrokerSettings(broker="mqtt.example.lan", tls=True, port=1884).broker_config().port == 1884


def test_a_password_needs_a_user() -> None:
    with pytest.raises(ValidationError, match="password_env needs username"):
        MqttBrokerSettings(broker="mqtt.example.lan", password_env="RASL_MQTT_PASSWORD")


def test_password_env_takes_a_variable_name_only() -> None:
    with pytest.raises(ValidationError):
        MqttBrokerSettings(broker="h", username="rasl", password_env="not a name")


def test_the_password_is_read_from_the_environment_when_asked(monkeypatch: pytest.MonkeyPatch) -> None:
    config = MqttBrokerSettings(
        broker="mqtt.example.lan", username="rasl", password_env="RASL_TEST_MQTT_PASSWORD"
    ).broker_config()
    monkeypatch.delenv("RASL_TEST_MQTT_PASSWORD", raising=False)
    with pytest.raises(MqttConfigError, match="RASL_TEST_MQTT_PASSWORD"):
        config.password()
    monkeypatch.setenv("RASL_TEST_MQTT_PASSWORD", "s3cret")
    assert config.password() == "s3cret"
    # The password is never in what is logged or in the key a session is shared under
    assert "s3cret" not in repr(config.describe())
    assert "s3cret" not in repr(session_key(config))
    assert MqttBrokerSettings(broker="h").broker_config().password() is None


def test_a_ca_file_without_tls_is_refused() -> None:
    """It would be ignored, and the connection plain, while the reader thinks it checked."""
    with pytest.raises(ValidationError, match="tls_ca needs tls"):
        MqttBrokerSettings(broker="mqtt.example.lan", tls_ca="/etc/ssl/broker.pem")
    assert MqttBrokerSettings(broker="h", tls=True, tls_ca="/etc/ssl/broker.pem").broker_config().tls_ca


def test_a_password_sent_without_tls_is_warned() -> None:
    plan = parse_config(
        """graph {
            node literal on matrix [[1]];
            node HassBinarySensor plain { broker mqtt.example.lan; username rasl; password_env P; connect on; }
            node HassBinarySensor secure {
                broker mqtt.example.lan; tls true; username rasl; password_env P; client_id other; connect on;
            }
            node HassBinarySensor anonymous { broker mqtt.example.lan; client_id third; connect on; }
        }"""
    )
    warnings = broker_warnings(plan, ["plain", "secure", "anonymous"])
    assert [(w.node_id, w.code) for w in warnings] == [("plain", "rasl/mqtt-cleartext-password")]


def test_status_topic_is_under_the_client_id() -> None:
    assert BrokerConfig("h", 1883, False, None, None, None, "den").status_topic == "den/status"


def test_a_session_is_shared_by_equal_configs_only() -> None:
    a = MqttBrokerSettings(broker="h").broker_config()
    assert session_key(a) == session_key(MqttBrokerSettings(broker="h").broker_config())
    assert session_key(a) != session_key(MqttBrokerSettings(broker="h", client_id="other").broker_config())


def test_every_broker_setting_is_part_of_the_session_key() -> None:
    """Nodes that differ in any field must not share one connection."""
    base = BrokerConfig("h", 1883, False, None, None, None, "rasl")
    other: dict[str, object] = dict(
        host="g", port=1884, tls=True, tls_ca="ca.pem", username="u", password_env="P", client_id="x"
    )
    assert set(other) == {field.name for field in dataclasses.fields(BrokerConfig)}
    for name, value in other.items():
        assert session_key(dataclasses.replace(base, **{name: value})) != session_key(base), name


def test_the_reconnect_delay_doubles_up_to_a_cap() -> None:
    assert [reconnect_delay(n) for n in (1, 2, 3, 4)] == [1.0, 2.0, 4.0, 8.0]
    assert reconnect_delay(100) == RECONNECT_MAX_SECONDS


def test_nodes_with_one_client_id_and_different_settings_are_warned() -> None:
    plan = parse_config(
        """graph {
            node literal on matrix [[1]];
            node HassBinarySensor a { broker mqtt.example.lan; connect on; }
            node HassBinarySensor b { broker mqtt.example.lan; username rasl; object_id b; connect on; }
            node HassBinarySensor c { broker mqtt.example.lan; client_id other; connect on; }
            node HassBinarySensor d { broker mqtt.example.lan; object_id d; connect on; }
        }"""
    )
    warnings = client_id_conflicts(plan, ["a", "b", "c", "d"])
    assert sorted(w.node_id for w in warnings) == ["a", "b", "d"]
    assert {w.code for w in warnings} == {"rasl/mqtt-client-id"}
