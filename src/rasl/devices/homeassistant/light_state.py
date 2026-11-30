"""A Home Assistant light's state, and the JSON-schema messages that carry it (pure).

The state and command messages are Home Assistant's MQTT JSON light schema
(https://www.home-assistant.io/integrations/light.mqtt/#json-schema), with brightness
on a 0 to 255 wire scale (``BRIGHTNESS_SCALE``) and ``color_mode`` ``brightness``.

Defaults proposed to the owner (2026-11-29, guidance, revisable): turned off, the light
outputs black (``LightState.level`` is 0); turned on again without an effect named, it
shows the first effect; its last setting survives a rasl restart (the retained state
message, ``decode_light_state``).
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Optional, Sequence


class LightPayloadError(ValueError):
    """A state or command message is not one rasl can read: not a JSON object, or a
    ``state``, ``brightness`` or ``effect`` of the wrong type or out of range."""


@dataclass(frozen=True, slots=True)
class LightState:
    """What Home Assistant has set the light to.

    Attributes:
        on: Whether it is on.
        brightness: The level set, 0 to 1; kept while the light is off, so it comes back
            at the same level.
        effect: The effect showing: one of the node's effects, or None when it has none.
    """

    on: bool
    brightness: float
    effect: Optional[str]

    @classmethod
    def initial(cls, effects: Sequence[str]) -> "LightState":
        """The state before Home Assistant or a retained message has set one: on, at
        full brightness, showing the first effect (None when there are none)."""
        raise NotImplementedError

    @property
    def level(self) -> float:
        """The light's output level, 0 to 1: ``brightness`` while on, 0 while off."""
        raise NotImplementedError


def apply_light_command(state: LightState, payload: bytes, effects: Sequence[str]) -> LightState:
    """The state after Home Assistant's command ``payload``.

    ``{"state": "OFF"}`` turns the light off, keeping brightness and effect.
    ``{"state": "ON"}`` turns it on; a ``brightness`` (1 to 255) sets the level, and 0
    turns it off as Home Assistant itself does; an ``effect`` selects that effect. Turned
    on from off with no effect named, it shows the first effect; already on, it keeps
    its effect. Other keys (``transition``, ``color``) are ignored.

    Raises:
        LightPayloadError: If the payload cannot be read, or names an effect that is not
            one of ``effects``.
    """
    raise NotImplementedError


def encode_light_state(state: LightState) -> bytes:
    """The state message for ``state``: ``state`` (``ON``/``OFF``), ``brightness`` (0
    to 255, also while off, so a restore keeps it), ``color_mode`` ``brightness``, and
    ``effect`` when there is one. UTF-8 JSON."""
    raise NotImplementedError


def decode_light_state(payload: bytes, effects: Sequence[str]) -> LightState:
    """The state a retained state message (``encode_light_state``) records, against the
    node's effects now: an effect no longer among them becomes the first one (None when
    there are none), and a missing brightness is full.

    Raises:
        LightPayloadError: If the payload cannot be read.
    """
    raise NotImplementedError


__all__ = [
    "LightPayloadError",
    "LightState",
    "apply_light_command",
    "decode_light_state",
    "encode_light_state",
]
