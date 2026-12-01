"""GraphInputNode: an input of a node of a graph type, run by the runtime (rasl-e1a.4)."""

from __future__ import annotations

import anyio
import numpy as np
import pytest

from rasl.config.build import parse_config
from rasl.graph.node import GraphInputNode, ensure_nodes_loaded, get_node_registry
from rasl.runtime import Runtime

CONFIG = """
graph Pass {
    input level;
    node Math scale { operation multiply; constant_b 0.5; connect level a; }
    output out scale;
}
graph {
    node literal source matrix [[0.2], [0.4], [0.6], [0.8]];
    node Pass half { connect source[1~3] level; }
    node ConsoleSink sink { fps 50; connect half; }
}
"""


def test_it_is_not_registered_so_no_config_can_name_it() -> None:
    ensure_nodes_loaded()
    assert GraphInputNode not in get_node_registry().values()


@pytest.fixture(scope="module")
async def ran() -> Runtime:
    """The runtime after a fifth of a second of CONFIG."""
    ensure_nodes_loaded()
    runtime = Runtime(parse_config(CONFIG), debug_frames=True)
    with anyio.move_on_after(0.2):
        await runtime.run()
    return runtime


def test_it_passes_on_the_rows_its_outside_connect_fills(ran: Runtime) -> None:
    stats = ran.monitor.get_all_stats()
    assert {node_id: repr(s.last_error) for node_id, s in stats.items() if s.failure_count} == {}
    assert isinstance(ran.plan.nodes["half/level"], GraphInputNode)
    level = ran.plan.nodes["half/scale"].inputs.get("a").read()
    assert level is not None
    np.testing.assert_allclose(np.asarray(level.payload.data), [[0.4], [0.6]], atol=1e-6)
    scaled = ran.plan.nodes["sink"].inputs.get("dmx").read()
    assert scaled is not None
    np.testing.assert_allclose(np.asarray(scaled.payload.data), [[0.2], [0.3]], atol=1e-6)
