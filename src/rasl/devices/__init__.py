"""RASL Packages - Protocol extensions and external integrations.

This package contains self-contained protocol implementations that are
not part of the core RASL engine. Each subpackage provides nodes for
a specific protocol or integration.

Available packages:
    - sacn: sACN/E1.31 DMX protocol (SacnUniverse, both directions)
    - ddp: Distributed Display Protocol (sink node)
    - govee: Govee LAN protocol (sink node)
    - lifx: LIFX LAN protocol (sink node)
    - homeassistant: Home Assistant over MQTT (HassLight source, HassBinarySensor sink),
      on the shared broker connection in mqtt

These packages are optional and can be imported independently:

    from rasl.devices.sacn import SacnUniverseNode
    from rasl.devices.ddp import DdpSinkNode

The registry imports this package as the "rasl.nodes" entry point named
"devices", which registers every node below.
"""

from rasl.devices import ddp, govee, homeassistant, lifx, sacn

__all__ = ["ddp", "govee", "homeassistant", "lifx", "sacn"]
