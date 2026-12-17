"""Tick jitter of the Python runtime: the twin of examples/jitter.rs (a 10-node chain of
9 transforms and a 60 Hz sink, 300 RGB rows), reporting how late each sink pull started and the CPU the process used.

    uv run python v2/rasl-runtime/examples/jitter.py [seconds]
"""

from __future__ import annotations

import resource
import sys
import time

import anyio
import numpy as np

from rasl.graph import GraphBuilder
from rasl.graph.node import BaseNode, TickContext, pull_rate
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.runtime import Runtime
from rasl.signal import Frame, MatrixPayload

ROWS = 300
lateness: list[float] = []


class Step(BaseNode):
    """Adds 1 to every value of its input; a source writes zeros."""

    def __init__(self, node_id: str) -> None:
        self.id = node_id
        self.inputs = PortGroup.inputs(**{"in": InputPortSpec(MatrixPayload)})
        self.outputs = PortGroup.outputs(out=OutputPortSpec(MatrixPayload, count=ROWS))

    async def pull(self, tick: TickContext) -> None:
        """Write its input plus one, or zeros."""
        frame = self.inputs.get("in").read()
        data = np.zeros((ROWS, 3), dtype=np.float32) if frame is None else np.asarray(frame.payload) + 1.0
        self.outputs.out.write(Frame(topic="x", timestamp=tick.t, payload=MatrixPayload(data)))


class Sink(Step):
    """The 60 Hz end of the chain; records how late each pull started."""

    @pull_rate(60.0)
    async def pull(self, tick: TickContext) -> None:
        """Record how late this pull started, then step."""
        lateness.append((time.monotonic() - tick.wall_time) * 1000)
        await super().pull(tick)


async def main(seconds: float) -> None:
    """Run the chain for ``seconds`` and print the lateness of its sink's pulls."""
    builder = GraphBuilder()
    ids = [f"n{i}" for i in range(10)]
    for i, node_id in enumerate(ids):
        builder.add_node(Sink(node_id) if i == 9 else Step(node_id))
        if i:
            builder.connect(ids[i - 1], "out", node_id, "in")
    runtime = Runtime(builder.build())
    usage, wall = resource.getrusage(resource.RUSAGE_SELF), time.monotonic()
    with anyio.move_on_after(seconds):
        await runtime.run()
    after = resource.getrusage(resource.RUSAGE_SELF)
    cpu = (after.ru_utime + after.ru_stime - usage.ru_utime - usage.ru_stime) / (time.monotonic() - wall)
    late = np.sort(np.array(lateness))
    print(
        f"python: {len(late)} ticks in {seconds} s at 60 Hz, lateness ms: mean {late.mean():.3f}, "
        f"p50 {np.percentile(late, 50):.3f}, p99 {np.percentile(late, 99):.3f}, max {late.max():.3f}, "
        f"cpu {100 * cpu:.1f}%"
    )


if __name__ == "__main__":
    anyio.run(main, float(sys.argv[1]) if len(sys.argv) > 1 else 10.0)
