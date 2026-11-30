"""The light's JSON-schema messages, the discovery configs and the topic layout (pure)."""

from __future__ import annotations

import json

import pytest

from rasl.devices.homeassistant.discovery import (
    binary_sensor_discovery,
    binary_state_payload,
    light_discovery,
)
from rasl.devices.homeassistant.entity import HassEntitySettings, entity_identity
from rasl.devices.homeassistant.light_state import (
    LightPayloadError,
    LightState,
    apply_light_command,
    decode_light_state,
    encode_light_state,
)

EFFECTS = ("movie", "ambient")


def command(current: LightState, **message: object) -> LightState:
    return apply_light_command(current, json.dumps(message).encode(), EFFECTS)


def test_initial_state_is_on_full_and_the_first_effect() -> None:
    assert LightState.initial(EFFECTS) == LightState(on=True, brightness=1.0, effect="movie")
    assert LightState.initial(()) == LightState(on=True, brightness=1.0, effect=None)


def test_off_outputs_black_and_keeps_brightness_and_effect() -> None:
    state = command(LightState(True, 0.5, "ambient"), state="OFF")
    assert state == LightState(False, 0.5, "ambient")
    assert state.level == 0.0


def test_on_from_off_comes_back_in_the_first_effect_unless_one_is_named() -> None:
    off = LightState(False, 0.5, "ambient")
    assert command(off, state="ON") == LightState(True, 0.5, "movie")
    assert command(off, state="ON", effect="ambient", brightness=51) == LightState(True, 0.2, "ambient")


def test_already_on_keeps_its_effect() -> None:
    assert command(LightState(True, 1.0, "ambient"), state="ON", brightness=255) == LightState(True, 1.0, "ambient")


def test_brightness_zero_turns_it_off_as_home_assistant_does() -> None:
    state = command(LightState(True, 0.5, "movie"), state="ON", brightness=0)
    assert state == LightState(False, 0.5, "movie")


def test_other_keys_are_ignored() -> None:
    assert command(LightState(True, 1.0, "movie"), state="ON", transition=2, color={"r": 1}).on


UNREADABLE_NUMBERS = [
    b'{"state": "ON", "brightness": NaN}',
    b'{"state": "ON", "brightness": Infinity}',
    b'{"state": "ON", "brightness": -Infinity}',
    b'{"state": "ON", "brightness": 1e400}',
    b'{"state": "ON", "brightness": 51.5}',
    b"[" * 100_000,
]


@pytest.mark.parametrize(
    "payload",
    [b"not json", b"[1]", b'{"state": "MAYBE"}', b'{"state": "ON", "brightness": 300}',
     b'{"state": "ON", "brightness": "full"}', b'{"state": "ON", "effect": "disco"}',
     b'{"state": "ON", "effect": 3}', b"\xff", *UNREADABLE_NUMBERS],
)
def test_a_command_rasl_cannot_read_is_refused(payload: bytes) -> None:
    with pytest.raises(LightPayloadError):
        apply_light_command(LightState.initial(EFFECTS), payload, EFFECTS)


@pytest.mark.parametrize("payload", UNREADABLE_NUMBERS)
def test_a_state_message_rasl_cannot_read_is_refused(payload: bytes) -> None:
    """Python's json reads these, and int() then raises ValueError, OverflowError or
    RecursionError: each must come out as the one refusal the node logs."""
    with pytest.raises(LightPayloadError):
        decode_light_state(payload, EFFECTS)


def test_state_round_trips_and_keeps_brightness_while_off() -> None:
    state = LightState(False, 0.2, "ambient")
    message = json.loads(encode_light_state(state))
    assert message == {"state": "OFF", "brightness": 51, "color_mode": "brightness", "effect": "ambient"}
    assert decode_light_state(encode_light_state(state), EFFECTS) == state


def test_a_restored_effect_no_longer_listed_becomes_the_first() -> None:
    restored = decode_light_state(b'{"state": "ON", "effect": "gone"}', EFFECTS)
    assert restored == LightState(True, 1.0, "movie")  # missing brightness is full
    assert decode_light_state(b'{"state": "ON", "effect": "gone"}', ()).effect is None
    with pytest.raises(LightPayloadError):
        decode_light_state(b'{"brightness": 3}', EFFECTS)


def settings(**values: object) -> HassEntitySettings:
    return HassEntitySettings(broker="mqtt.example.lan", **values)  # type: ignore[arg-type]


def test_topics_follow_the_layout() -> None:
    light = entity_identity("light", settings(client_id="den"), "tv_light")
    assert light.unique_id == "den_tv_light"
    assert light.name == "tv_light"
    assert light.topics.discovery == "homeassistant/light/den/tv_light/config"
    assert light.topics.state == "den/tv_light/state"
    assert light.topics.command == "den/tv_light/set"
    assert light.topics.availability == "den/status"
    sensor = entity_identity("binary_sensor", settings(object_id="tv", name="TV", discovery_prefix="ha"), "n")
    assert (sensor.object_id, sensor.name, sensor.topics.command) == ("tv", "TV", None)
    assert sensor.topics.discovery == "ha/binary_sensor/rasl/tv/config"


def test_light_discovery_is_the_json_schema_with_brightness_and_effects() -> None:
    identity = entity_identity("light", settings(name="Living Room"), "living")
    config = light_discovery(identity, EFFECTS)
    assert config["schema"] == "json"
    assert config["name"] == "Living Room"
    assert config["unique_id"] == "rasl_living"
    assert config["command_topic"] == "rasl/living/set"
    assert config["state_topic"] == "rasl/living/state"
    assert config["availability_topic"] == "rasl/status"
    assert config["supported_color_modes"] == ["brightness"]
    assert config["brightness"] is True and config["brightness_scale"] == 255
    assert config["effect"] is True and config["effect_list"] == ["movie", "ambient"]
    assert config["device"] == {"identifiers": ["rasl_rasl"], "name": "rasl"}
    assert config["origin"]["name"] == "rasl"
    json.dumps(config)
    assert "effect_list" not in light_discovery(identity, ())
    with pytest.raises(ValueError):
        light_discovery(entity_identity("binary_sensor", settings(), "s"), EFFECTS)


def test_binary_sensor_discovery_and_payloads() -> None:
    config = binary_sensor_discovery(entity_identity("binary_sensor", settings(), "tv"))
    assert (config["payload_on"], config["payload_off"]) == ("ON", "OFF")
    assert "device_class" not in config and "command_topic" not in config
    assert (binary_state_payload(True), binary_state_payload(False)) == (b"ON", b"OFF")
