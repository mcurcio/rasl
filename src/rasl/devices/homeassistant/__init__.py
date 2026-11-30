"""Home Assistant over MQTT: graph nodes that are entities in Home Assistant.

Owner, 2026-11-29: "We need to add home assistant integration so I can sync the
lights"; of the options offered he picked "HA controls rasl" (Home Assistant gets a
light: on/off, brightness, which look is showing) and "rasl reports TV state" (Home
Assistant gets an on/off sensor rasl computes); and "MQTT makes sense as the natural
integration and can be easily represented as nodes in the graph".

- ``HassLightNode`` (``HassLight``): a light Home Assistant controls; its on/off, brightness
  and effect come out as outputs
- ``HassBinarySensorNode`` (``HassBinarySensor``): a bool input shown as a binary sensor
- ``entity``: the entity settings, topic layout and broker link both share
- ``discovery`` and ``light_state``: the discovery configs and the light's messages (pure)

Both use Home Assistant's MQTT discovery and share one broker session per connection
(``rasl.devices.mqtt``); neither waits on the network in ``start`` or ``pull``.
"""

from rasl.devices.homeassistant.binary_sensor import HassBinarySensorNode
from rasl.devices.homeassistant.light import HassLightNode

__all__ = ["HassBinarySensorNode", "HassLightNode"]
