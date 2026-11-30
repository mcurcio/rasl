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

import json
import math
from dataclasses import dataclass, replace
from typing import Any, Optional, Sequence

from rasl.devices.homeassistant.discovery import BRIGHTNESS_SCALE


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
        return cls(on=True, brightness=1.0, effect=_first(effects))

    @property
    def level(self) -> float:
        """The light's output level, 0 to 1: ``brightness`` while on, 0 while off."""
        return self.brightness if self.on else 0.0


def _first(effects: Sequence[str]) -> Optional[str]:
    """The first effect, or None when there are none."""
    return effects[0] if effects else None


def _refuse_constant(name: str) -> object:
    """``json.loads``'s ``parse_constant``: refuse ``NaN``, ``Infinity`` and
    ``-Infinity``, which Python reads but JSON does not allow.

    Raises:
        ValueError: Always, naming the constant.
    """
    raise ValueError(f"{name} is not JSON")


def _object(payload: bytes) -> dict[str, Any]:
    """The payload as a JSON object.

    Raises:
        LightPayloadError: If it is not UTF-8 JSON (``NaN`` and ``Infinity`` included),
            is nested too deeply to read, or is not an object.
    """
    try:
        value = json.loads(payload.decode("utf-8"), parse_constant=_refuse_constant)
    except (UnicodeDecodeError, ValueError, RecursionError) as error:
        raise LightPayloadError(f"not a JSON object: {error}") from None
    if not isinstance(value, dict):
        raise LightPayloadError(f"not a JSON object: {type(value).__name__}")
    return value


def _on_off(message: dict[str, Any]) -> Optional[bool]:
    """``state`` as True (``ON``) or False (``OFF``); None when absent.

    Raises:
        LightPayloadError: If it is neither.
    """
    if "state" not in message:
        return None
    state = message["state"]
    if state not in ("ON", "OFF"):
        raise LightPayloadError(f"state must be ON or OFF, got {state!r}")
    return bool(state == "ON")


def _brightness(message: dict[str, Any]) -> Optional[int]:
    """``brightness`` on the wire scale (0 to ``BRIGHTNESS_SCALE``); None when absent.

    Raises:
        LightPayloadError: If it is not a finite whole number in range.
    """
    if "brightness" not in message:
        return None
    value = message["brightness"]
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise LightPayloadError(f"brightness must be a whole number, got {value!r}")
    if isinstance(value, float) and (not math.isfinite(value) or not value.is_integer()):
        raise LightPayloadError(f"brightness must be a whole number, got {value!r}")
    if not 0 <= value <= BRIGHTNESS_SCALE:
        raise LightPayloadError(f"brightness must be 0 to {BRIGHTNESS_SCALE}, got {value!r}")
    return int(value)


def _effect(message: dict[str, Any]) -> Optional[str]:
    """``effect``; None when absent.

    Raises:
        LightPayloadError: If it is not a string.
    """
    if "effect" not in message:
        return None
    value = message["effect"]
    if not isinstance(value, str):
        raise LightPayloadError(f"effect must be a string, got {value!r}")
    return value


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
    message = _object(payload)
    on = _on_off(message)
    brightness = _brightness(message)
    effect = _effect(message)
    if effect is not None and effect not in effects:
        raise LightPayloadError(f"effect {effect!r} is not one of {list(effects)}")
    if on is False:
        return replace(state, on=False)
    if brightness == 0:
        return replace(state, on=False)
    turned_on = on is True and not state.on
    level = state.brightness if brightness is None else brightness / BRIGHTNESS_SCALE
    if effect is None:
        effect = _first(effects) if turned_on else state.effect
    return LightState(on=state.on or turned_on, brightness=level, effect=effect)


def encode_light_state(state: LightState) -> bytes:
    """The state message for ``state``: ``state`` (``ON``/``OFF``), ``brightness`` (0
    to 255, also while off, so a restore keeps it), ``color_mode`` ``brightness``, and
    ``effect`` when there is one. UTF-8 JSON."""
    message: dict[str, Any] = {
        "state": "ON" if state.on else "OFF",
        "brightness": round(state.brightness * BRIGHTNESS_SCALE),
        "color_mode": "brightness",
    }
    if state.effect is not None:
        message["effect"] = state.effect
    return json.dumps(message).encode("utf-8")


def decode_light_state(payload: bytes, effects: Sequence[str]) -> LightState:
    """The state a retained state message (``encode_light_state``) records, against the
    node's effects now: an effect no longer among them becomes the first one (None when
    there are none), and a missing brightness is full.

    Raises:
        LightPayloadError: If the payload cannot be read.
    """
    message = _object(payload)
    on = _on_off(message)
    if on is None:
        raise LightPayloadError("a state message needs state")
    brightness = _brightness(message)
    effect = _effect(message)
    if effect not in effects:
        effect = _first(effects)
    level = 1.0 if brightness is None else brightness / BRIGHTNESS_SCALE
    return LightState(on=on, brightness=level, effect=effect)


__all__ = [
    "LightPayloadError",
    "LightState",
    "apply_light_command",
    "decode_light_state",
    "encode_light_state",
]
