"""Every port that takes a hue table says the table's layout (``hue_table.TABLE_LAYOUT``) in its description."""

from __future__ import annotations

from rasl.color.hue_table import TABLE_LAYOUT, HueTablePayload
from rasl.graph.node import ensure_nodes_loaded, get_node_registry


def _hue_table_inputs() -> list[tuple[str, str, str]]:
    """(node type, port, description) of every input port, across every registered node, typed to take hue tables."""
    ensure_nodes_loaded()
    found = []
    for cls in set(get_node_registry().values()):
        for port in getattr(cls, "inputs", ()):
            if any(isinstance(t, type) and issubclass(t, HueTablePayload) for t in port.spec.resolve_payload_types()):
                found.append((cls.__name__, port.name, port.spec.description))
    return found


def test_every_hue_table_input_port_describes_the_table_layout() -> None:
    ports = _hue_table_inputs()
    names = {(node, port) for node, port, _ in ports}
    # The nodes that read tables today (the test must see them, or it proves nothing)
    assert {("HueStatsNode", "input"), ("HueSlotsNode", "table"), ("HueSliceNode", "table")} <= names
    assert {("HueDistanceNode", "a"), ("HueDistanceNode", "b")} <= names
    missing = [(node, port) for node, port, description in ports if TABLE_LAYOUT not in description]
    assert missing == []
