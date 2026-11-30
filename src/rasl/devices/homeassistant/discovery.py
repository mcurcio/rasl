"""Home Assistant MQTT discovery configs for rasl's entities (pure).

Each builder returns the JSON object Home Assistant reads from the entity's discovery
topic (https://www.home-assistant.io/integrations/mqtt/#mqtt-discovery). Every config
carries the entity's ``unique_id``, ``name``, state and availability topics (with Home
Assistant's default ``online``/``offline`` payloads), a ``device`` block naming the rasl
(``identifiers: ["rasl_<client_id>"]``, ``name: <client_id>``) and an ``origin`` block
naming rasl and its repository.
"""

from __future__ import annotations

from typing import Any, Final, Sequence

from rasl.devices.homeassistant.entity import EntityIdentity

PAYLOAD_ON: Final = b"ON"
"""A binary sensor's state payload when true (Home Assistant's default ``payload_on``)."""

PAYLOAD_OFF: Final = b"OFF"
"""A binary sensor's state payload when false (Home Assistant's default ``payload_off``)."""

BRIGHTNESS_SCALE: Final = 255
"""A light's brightness on the wire runs 0 to this (Home Assistant's default
``brightness_scale``); rasl's runs 0 to 1."""

ORIGIN: Final = {"name": "rasl", "support_url": "https://github.com/mcurcio/rasl"}
"""The ``origin`` block: who publishes the entity."""


def _common(identity: EntityIdentity) -> dict[str, Any]:
    """The keys every entity's config has (see the module)."""
    return {
        "name": identity.name,
        "unique_id": identity.unique_id,
        "state_topic": identity.topics.state,
        "availability_topic": identity.topics.availability,
        "payload_available": "online",
        "payload_not_available": "offline",
        "device": {"identifiers": [f"rasl_{identity.client_id}"], "name": identity.client_id},
        "origin": dict(ORIGIN),
    }


def light_discovery(identity: EntityIdentity, effects: Sequence[str]) -> dict[str, Any]:
    """The discovery config of a light: the JSON schema (``schema: json``), with
    ``command_topic``, ``supported_color_modes: ["brightness"]``, ``brightness: true``
    and ``brightness_scale`` 255, and, when ``effects`` is not empty, ``effect: true``
    and ``effect_list`` in the order given.

    Raises:
        ValueError: If ``identity`` is not a light's (no command topic).
    """
    if identity.topics.command is None:
        raise ValueError(f"'{identity.object_id}' is a {identity.component}, not a light: it has no command topic")
    config = _common(identity)
    config.update(
        {
            "schema": "json",
            "command_topic": identity.topics.command,
            "supported_color_modes": ["brightness"],
            "brightness": True,
            "brightness_scale": BRIGHTNESS_SCALE,
        }
    )
    if effects:
        config["effect"] = True
        config["effect_list"] = list(effects)
    return config


def binary_sensor_discovery(identity: EntityIdentity) -> dict[str, Any]:
    """The discovery config of a binary sensor, with ``payload_on`` and ``payload_off``
    as ``PAYLOAD_ON`` and ``PAYLOAD_OFF`` and no device class."""
    config = _common(identity)
    config.update({"payload_on": PAYLOAD_ON.decode(), "payload_off": PAYLOAD_OFF.decode()})
    return config


def binary_state_payload(value: bool) -> bytes:
    """``PAYLOAD_ON`` for True, ``PAYLOAD_OFF`` for False."""
    return PAYLOAD_ON if value else PAYLOAD_OFF


__all__ = [
    "BRIGHTNESS_SCALE",
    "PAYLOAD_OFF",
    "PAYLOAD_ON",
    "binary_sensor_discovery",
    "binary_state_payload",
    "light_discovery",
]
