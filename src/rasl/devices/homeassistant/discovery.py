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


def light_discovery(identity: EntityIdentity, effects: Sequence[str]) -> dict[str, Any]:
    """The discovery config of a light: the JSON schema (``schema: json``), with
    ``command_topic``, ``supported_color_modes: ["brightness"]``, ``brightness: true``
    and ``brightness_scale`` 255, and, when ``effects`` is not empty, ``effect: true``
    and ``effect_list`` in the order given.

    Raises:
        ValueError: If ``identity`` is not a light's (no command topic).
    """
    raise NotImplementedError


def binary_sensor_discovery(identity: EntityIdentity) -> dict[str, Any]:
    """The discovery config of a binary sensor, with ``payload_on`` and ``payload_off``
    as ``PAYLOAD_ON`` and ``PAYLOAD_OFF`` and no device class."""
    raise NotImplementedError


def binary_state_payload(value: bool) -> bytes:
    """``PAYLOAD_ON`` for True, ``PAYLOAD_OFF`` for False."""
    raise NotImplementedError


__all__ = [
    "BRIGHTNESS_SCALE",
    "PAYLOAD_OFF",
    "PAYLOAD_ON",
    "binary_sensor_discovery",
    "binary_state_payload",
    "light_discovery",
]
