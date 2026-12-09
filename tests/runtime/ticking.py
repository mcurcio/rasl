"""Ticking a runtime by hand, at synthetic times, for tests (no scheduler).

``async with ticking(runtime) as ticker`` binds and starts the plan's nodes;
``await ticker.tick(at)`` runs one tick at ``at`` seconds, pulling every rate driver.
Not collected by pytest (no ``test_`` prefix); graph tests import it as
``tests.runtime.ticking``.
"""

from __future__ import annotations

import time
from contextlib import asynccontextmanager
from typing import AsyncIterator

import anyio

from rasl.graph.node import TickContext
from rasl.runtime import Runtime


class Ticker:
    """Runs a runtime's ticks one at a time, at times the test gives.

    Attributes:
        runtime: The runtime ticked.
    """

    def __init__(self, runtime: Runtime) -> None:
        """Tick ``runtime``, whose nodes are already started."""
        self.runtime = runtime
        self._base = time.monotonic()
        self._n = 0
        self._last: float | None = None

    async def tick(self, at: float) -> None:
        """One tick at synthetic time ``at`` seconds, pulling every rate driver of the plan.

        ``at`` is strictly increasing from tick to tick (the first may be 0). The tick's
        wall time is a fixed base plus ``at``; before the first tick every node's last run
        is set to that tick's time, so each node's dt is ``at`` minus its previous run (0 on
        the first tick).

        Raises:
            ValueError: ``at`` is not after the previous tick's.
        """
        if self._last is not None and at <= self._last:
            raise ValueError(f"tick at {at} s is not after the previous one at {self._last} s")
        runtime = self.runtime
        wall_time = self._base + at
        if self._last is None:
            for node_runtime in runtime.nodes.values():
                node_runtime.last_invoke_time = wall_time
        dt = 0.0 if self._last is None else at - self._last
        tick = TickContext(tick=self._n, t=at, dt=dt, wall_time=wall_time)
        await runtime._tick(tick, tuple(runtime._rate_drivers))
        self._n += 1
        self._last = at


@asynccontextmanager
async def ticking(runtime: Runtime) -> AsyncIterator[Ticker]:
    """Bind and start ``runtime``'s nodes and yield a ``Ticker`` for it; on exit stop
    every node and cancel what they started."""
    async with anyio.create_task_group() as tg:
        runtime.scheduler.start()
        runtime._host.attach(tg)
        runtime._host.bind_ports(runtime.plan)
        for node_id in runtime.plan.topological_order:
            await runtime._host.start(runtime.plan, node_id)
        try:
            yield Ticker(runtime)
        finally:
            runtime.scheduler.stop()
            await runtime._host.stop_all(runtime.plan)
            tg.cancel_scope.cancel()
