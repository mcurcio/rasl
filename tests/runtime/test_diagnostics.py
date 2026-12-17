"""TickTrace: the per-tick timing trace an executor builds on every sink pull."""

from __future__ import annotations

from rasl.runtime.diagnostics import TickTrace


def test_a_tick_trace_adds_each_node_in_constant_time_with_the_running_total() -> None:
    """Recording a node never re-reads the nodes before it, so a tick's trace costs one step per node."""

    class Unread(list):
        """The timings so far, which add_node must not read."""

        def __iter__(self):  # type: ignore[no-untyped-def]
            raise AssertionError("add_node re-read the earlier timings")

    trace = TickTrace(tick=1, sink_id="out", start_time=0.0, node_timings=Unread())
    for n in range(400):
        trace.add_node(f"n{n}", 0.25)
    assert list.__len__(trace.node_timings) == 400
    assert list.__getitem__(trace.node_timings, 3) == ("n3", 0.25, 1.0)
    assert list.__getitem__(trace.node_timings, 399)[2] == 100.0
