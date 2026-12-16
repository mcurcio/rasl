"""Record a golden parity trace: what every node of a rasl config writes, tick by tick.

The Rust port is checked against these traces (``v2/parity/``). The tracer runs the Python
runtime's own pieces (``Runtime``'s node host, executor and resources) with no wall time and
no network, so a trace depends only on the config, the tick count and numpy:

- **Clock.** Ticks come from ``DueTimes`` with ``t0 = 0``: a sink at ``hz`` is due at
  ``n / hz`` and sinks due at the same instant share a tick, as in ``Scheduler``, but nothing
  sleeps and no tick is ever late, so none is dropped. Each node's last-run time starts at
  ``t0``, so its first ``dt`` is the tick's ``t``. A ``cron`` node reads
  ``CRON_EPOCH + t`` instead of ``datetime.now``.
- **Network.** Every socket a device opens is a fake that records what is sent; nothing
  leaves the process. Each datagram (or TCP write) is a ``packet`` row. sACN's CID and LIFX's
  source id, random in Python, are fixed (``FIXED_SACN_CID``, ``FIXED_LIFX_SOURCE``).
  A Govee lamp's status query gets no answer, so the node uses its configured channels.
- **Kernels.** The command line re-runs itself with numpy on its baseline float kernels
  (``tools.parity.baseline``), so a trace does not depend on the CPU; the header says which.
- **Stimulus.** Every universe a ``SacnUniverse`` receives gets one E1.31 data packet
  before each tick (``sacn_stimulus``), decoded and handed to the receiver as a real one is.

The trace is JSON Lines. The first line is the header (``kind: header``); then, per tick, a
``tick`` row and the rows the tick produced, in the order they happened:

- ``frame``: ``{tick, t, node, port, type, domain, layout, dtype, shape, data}``: one frame an
  output published. ``data`` is base64 of the array's little-endian bytes in its own dtype
  (float32 stays float32); ``layout`` holds the payload's other attributes (a color's model
  and encoding, a counter's value and modulus). A payload with no array has ``data: null``.
- ``packet``: ``{tick, t, proto, dest, data}``: bytes a device sent (``dest`` is
  ``host:port``).
- ``error``: ``{tick, t, node, error}``: a node's pull failed (``Type: message``).

Run from the repository root::

    uv run python -m tools.parity.trace family_room.conf --ticks 300 -o out.jsonl
"""

from __future__ import annotations

import argparse
import base64
import contextlib
import datetime as _dt
import io
import json
import logging
import platform
import socket as _real_socket
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Callable, Dict, Iterator, List, Optional, TextIO, Tuple
from unittest import mock

import anyio
import numpy as np
import structlog
from tools.parity.baseline import ensure_baseline, kernels

TRACE_FORMAT = 1

T0 = 0.0
"""The synthetic clock's origin: tick ``n`` of a ``hz`` sink is at ``T0 + n / hz``."""

CRON_EPOCH = _dt.datetime(2026, 1, 1, 0, 0, 0)
"""What a cron node's clock reads at ``t = 0`` (naive, like ``datetime.now()``)."""

FIXED_SACN_CID = bytes(range(0x10, 0x20))
"""The sACN CID every sender and receiver uses while tracing (uuid4 in a real run)."""

FIXED_LIFX_SOURCE = 0x52415346
"""The LIFX source id every client uses while tracing (random in a real run)."""

STIMULUS_CID = bytes(range(0xA0, 0xB0))
STIMULUS_SOURCE_NAME = "rasl-parity"
STIMULUS_PRIORITY = 100
STIMULUS_SLOTS = 512


def sacn_stimulus_slots(universe: int, tick: int) -> bytes:
    """The DMX slots the stimulus sends ``universe`` before tick ``tick``.

    Slot ``i`` is ``(i * 7 + tick * 3 + universe * 11) % 256``, for 512 slots: every slot
    moves every tick, at a different phase per universe.
    """
    i = np.arange(STIMULUS_SLOTS, dtype=np.int64)
    return ((i * 7 + tick * 3 + universe * 11) % 256).astype(np.uint8).tobytes()


# --------------------------------------------------------------------------- encoding


def encode_array(values: Any) -> Tuple[str, List[int], str]:
    """``(dtype, shape, base64 of the little-endian bytes)`` of an array, in its own dtype."""
    arr = np.ascontiguousarray(values)
    le = arr.astype(arr.dtype.newbyteorder("<"), copy=False)
    return str(arr.dtype), list(arr.shape), base64.b64encode(le.tobytes()).decode()


def _jsonable(value: Any) -> Any:
    """A payload attribute as JSON: numpy scalars as Python numbers, tuples as lists."""
    if isinstance(value, np.generic):
        return value.item()
    if isinstance(value, (tuple, list)):
        return [_jsonable(v) for v in value]
    if isinstance(value, dict):
        return {str(k): _jsonable(v) for k, v in value.items()}
    return value


# The descriptor attributes that only restate the array (its shape, dtype and sizes)
_ARRAY_ATTRS = frozenset({"shape", "channels", "dimensions", "count", "size", "dtype"})


def encode_payload(payload: Any) -> Dict[str, Any]:
    """The ``type, domain, layout, dtype, shape, data`` fields of a frame row."""
    desc = payload.describe()
    layout = {k: _jsonable(v) for k, v in sorted(desc.attrs.items()) if k not in _ARRAY_ATTRS}
    row: Dict[str, Any] = {"type": type(payload).__name__, "domain": desc.domain, "layout": layout}
    data = getattr(payload, "data", None)
    if isinstance(data, np.ndarray):
        row["dtype"], row["shape"], row["data"] = encode_array(data)
    else:
        row["dtype"], row["shape"], row["data"] = None, None, None
    return row


# --------------------------------------------------------------------------- the fake network


class _Recorder:
    """Where the fake sockets report, and which tick it is."""

    def __init__(self) -> None:
        self.rows: List[Dict[str, Any]] = []
        self.tick = -1
        self.t = 0.0

    def packet(self, proto: str, dest: Tuple[str, int], data: bytes) -> None:
        self.rows.append(
            {
                "kind": "packet",
                "tick": self.tick,
                "t": self.t,
                "proto": proto,
                "dest": f"{dest[0]}:{dest[1]}",
                "data": base64.b64encode(bytes(data)).decode(),
            }
        )


class _FakeSocket:
    """A socket that records what is sent and never touches the network."""

    def __init__(self, recorder: _Recorder, family: int = 2, type: int = 2, proto: int = 0) -> None:
        self._recorder = recorder
        self._proto = "tcp" if type == _real_socket.SOCK_STREAM else "udp"
        self._peer: Optional[Tuple[str, int]] = None
        self.closed = False

    # What senders call
    def sendto(self, data: Any, address: Tuple[str, int]) -> int:
        self._recorder.packet(self._proto, address, bytes(data))
        return len(bytes(data))

    def sendmsg(self, buffers: Any, ancdata: Any = (), flags: int = 0, address: Any = None) -> int:
        data = b"".join(bytes(b) for b in buffers)
        self._recorder.packet(self._proto, address or self._peer or ("?", 0), data)
        return len(data)

    def send(self, data: Any) -> int:
        self._recorder.packet(self._proto, self._peer or ("?", 0), bytes(data))
        return len(bytes(data))

    def sendall(self, data: Any) -> None:
        self.send(data)

    def connect(self, address: Tuple[str, int]) -> None:
        self._peer = (str(address[0]), int(address[1]))

    def recv(self, *_: Any) -> bytes:
        raise _real_socket.timeout("parity trace: no replies")

    # Everything else a sender sets up is accepted and ignored
    def setsockopt(self, *_: Any) -> None:
        return None

    def bind(self, *_: Any) -> None:
        return None

    def setblocking(self, *_: Any) -> None:
        return None

    def settimeout(self, *_: Any) -> None:
        return None

    def close(self) -> None:
        self.closed = True

    def fileno(self) -> int:
        return -1


def _fake_socket_module(recorder: _Recorder) -> SimpleNamespace:
    """A stand-in for the ``socket`` module whose sockets are ``_FakeSocket``s."""

    def _socket(family: int = 2, type: int = 2, proto: int = 0, *_: Any) -> _FakeSocket:
        return _FakeSocket(recorder, family, type, proto)

    def _create_connection(address: Tuple[str, int], *_: Any, **__: Any) -> _FakeSocket:
        sock = _FakeSocket(recorder, type=_real_socket.SOCK_STREAM)
        sock.connect(address)
        return sock

    names = {name: getattr(_real_socket, name) for name in dir(_real_socket) if not name.startswith("__")}
    names.update(socket=_socket, create_connection=_create_connection)
    return SimpleNamespace(**names)


class _FakeReceiverSocket:
    """Stands in for the sacn library's receive thread: holds the listener, joins nothing."""

    instances: List["_FakeReceiverSocket"] = []

    def __init__(self, listener: Any, bind_address: str, port: int) -> None:
        self.listener = listener
        self._socket = _FakeSocket(_Recorder())
        _FakeReceiverSocket.instances.append(self)

    def start(self) -> None:
        return None

    def stop(self) -> None:
        return None

    def join_multicast(self, *_: Any) -> None:
        return None

    def leave_multicast(self, *_: Any) -> None:
        return None


class _FakeDatagramTransport:
    """An asyncio datagram transport bound to one remote address, recording what is sent."""

    def __init__(self, recorder: _Recorder, remote: Tuple[str, int]) -> None:
        self._recorder = recorder
        self._remote = remote

    def sendto(self, data: bytes, addr: Optional[Tuple[str, int]] = None) -> None:
        self._recorder.packet("udp", addr or self._remote, data)

    def close(self) -> None:
        return None


@contextlib.contextmanager
def _offline(recorder: _Recorder) -> Iterator[None]:
    """Patch every device's network access to the fakes, and fix the random ids."""
    from rasl.devices.ddp import client as ddp_client
    from rasl.devices.govee import client as govee_client
    from rasl.devices.lifx import client as lifx_client
    from rasl.devices.sacn import transport as sacn_transport

    fake = _fake_socket_module(recorder)

    async def _lifx_start(self: Any) -> None:
        self._transport = _FakeDatagramTransport(recorder, (self._endpoint.ip, self._endpoint.port))

    async def _resolve(host: str) -> str:
        return host

    _FakeReceiverSocket.instances = []
    with contextlib.ExitStack() as stack:
        stack.enter_context(mock.patch.object(ddp_client, "socket", fake))
        stack.enter_context(mock.patch.object(govee_client, "socket", fake))
        stack.enter_context(mock.patch.object(sacn_transport, "socket", fake))
        stack.enter_context(mock.patch.object(sacn_transport, "ReceiverSocketUDP", _FakeReceiverSocket))
        stack.enter_context(
            mock.patch.object(sacn_transport.uuid, "uuid4", lambda: SimpleNamespace(bytes=FIXED_SACN_CID))
        )
        stack.enter_context(mock.patch.object(sacn_transport, "_resolve", _resolve))
        stack.enter_context(
            mock.patch.object(lifx_client.secrets, "randbits", lambda _bits: FIXED_LIFX_SOURCE)
        )
        stack.enter_context(mock.patch.object(lifx_client.LifxLanClient, "start", _lifx_start))
        # A Govee lamp that never answers its status query (a failed query would start a
        # reconnect backoff timed on the wall clock)
        stack.enter_context(mock.patch.object(govee_client.GoveeLightClient, "discover", lambda self: None))
        yield


# --------------------------------------------------------------------------- the run


def _quiet_logs() -> None:
    """Send rasl's log lines to nowhere: the trace is the output, and logs carry wall times."""
    structlog.configure(
        logger_factory=structlog.PrintLoggerFactory(file=io.StringIO()),
        wrapper_class=structlog.make_filtering_bound_logger(logging.CRITICAL),
    )


def _clock_hooks(plan: Any, clock: Callable[[], float]) -> None:
    """Point every node that reads the wall clock at the synthetic one."""
    from rasl.nodes.effects.cron import CronNode

    for node in plan.nodes.values():
        if isinstance(node, CronNode):
            node._clock = lambda: CRON_EPOCH + _dt.timedelta(seconds=clock())


async def _trace(config: Path, ticks: int, emit: Callable[[Dict[str, Any]], None]) -> None:
    """Load ``config``, run ``ticks`` ticks on the synthetic clock and emit every row."""
    from rasl.config.reload import ConfigSession
    from rasl.devices.sacn import protocol as sacn_protocol
    from rasl.graph.node import TickContext, get_outputs
    from rasl.graph.ports import OutputPort
    from rasl.runtime import executor as executor_module
    from rasl.runtime.runtime import Runtime
    from rasl.runtime.timing import DueTimes

    recorder = _Recorder()
    now = [T0]

    with _offline(recorder):
        session = ConfigSession(config)
        plan = session.plan
        runtime = Runtime(plan, max_consecutive_errors=session.runtime.max_consecutive_errors or None)
        runtime._clock = lambda: now[0]
        _clock_hooks(plan, lambda: now[0])

        emit(
            {
                "kind": "header",
                "format": TRACE_FORMAT,
                "config": config.name,
                "ticks": ticks,
                "t0": T0,
                "rates": dict(sorted(runtime.rate_drivers.items())),
                "order": list(plan.topological_order),
                "cron_epoch": CRON_EPOCH.isoformat(),
                "sacn_cid": FIXED_SACN_CID.hex(),
                "lifx_source": FIXED_LIFX_SOURCE,
                "stimulus": {
                    "sacn": {
                        "cid": STIMULUS_CID.hex(),
                        "source_name": STIMULUS_SOURCE_NAME,
                        "priority": STIMULUS_PRIORITY,
                        "sequence": "tick % 256",
                        "slots": "512 slots; slot i = (i * 7 + tick * 3 + universe * 11) % 256",
                        "when": "one packet per received universe, before each tick",
                    }
                },
                "numpy": np.__version__,
                "numpy_kernels": kernels(),
                "libc": "-".join(platform.libc_ver()),
            }
        )

        # Which (node, port) each output port object is, to name what it publishes
        port_keys: Dict[int, Tuple[str, str]] = {}
        for node_id, node in plan.nodes.items():
            for port in get_outputs(node):
                if isinstance(port, OutputPort):
                    port_keys[id(port)] = (node_id, port.name)

        rows = recorder.rows
        real_publish = OutputPort._publish

        def _publish(port: OutputPort) -> Any:
            frame = real_publish(port)
            key = port_keys.get(id(port))
            if frame is not None and key is not None and recorder.tick >= 0:
                row = {
                    "kind": "frame",
                    "tick": recorder.tick,
                    "t": recorder.t,
                    "node": key[0],
                    "port": key[1],
                }
                row.update(encode_payload(frame.payload))
                rows.append(row)
            return frame

        executor = runtime.executor
        real_failed = executor._node_failed

        def _node_failed(node_id: str, error: Exception, elapsed_ms: float) -> None:
            rows.append(
                {
                    "kind": "error",
                    "tick": recorder.tick,
                    "t": recorder.t,
                    "node": node_id,
                    "error": f"{type(error).__name__}: {error}",
                }
            )
            real_failed(node_id, error, elapsed_ms)

        executor._node_failed = _node_failed  # type: ignore[method-assign]

        def _flush() -> None:
            for row in rows:
                emit(row)
            rows.clear()

        with (
            mock.patch.object(OutputPort, "_publish", _publish),
            mock.patch.object(executor_module.logger, "error", lambda *a, **k: None),
        ):
            async with anyio.create_task_group() as tg:
                host = runtime._host
                host.attach(tg)
                host.bind_ports(plan)
                for node_id in plan.topological_order:
                    await host.start(plan, node_id)
                for state in host.runtimes.values():
                    state.last_invoke_time = T0
                _flush()  # what starting sent (none expected; kept if a device greets)

                due = DueTimes(runtime.rate_drivers, T0, None) if runtime.rate_drivers else None
                for n in range(ticks):
                    if due is None:
                        break
                    target, sinks = due.next()
                    now[0] = target
                    recorder.tick, recorder.t = n, target - T0
                    emit({"kind": "tick", "tick": n, "t": target - T0, "sinks": list(sinks)})

                    # The stimulus arrives between ticks, as packets from the network would
                    for fake in _FakeReceiverSocket.instances:
                        receiver = fake.listener._on_frame.__self__
                        for universe in sorted(receiver._subscribers):
                            raw = sacn_protocol.encode_data(
                                STIMULUS_CID,
                                universe,
                                n % 256,
                                STIMULUS_PRIORITY,
                                STIMULUS_SOURCE_NAME,
                                sacn_stimulus_slots(universe, n),
                            )
                            frame = sacn_protocol.decode(raw)
                            assert frame is not None
                            fake.listener._on_frame(frame, target)

                    await runtime._tick(TickContext(tick=n, t=target - T0, dt=0.0, wall_time=target), sinks)
                    _flush()
                    due.advance(sinks, target)

                await host.stop_all(plan)
                await runtime.resources.close_all()
                recorder.tick = ticks
                _flush()  # what stopping sent (sACN stream termination)
                tg.cancel_scope.cancel()


def trace(config: Path, ticks: int, out: TextIO) -> None:
    """Write the trace of ``ticks`` ticks of ``config`` to ``out`` as JSON Lines."""
    _quiet_logs()

    def emit(row: Dict[str, Any]) -> None:
        out.write(json.dumps(row, separators=(",", ":")) + "\n")

    with contextlib.redirect_stdout(io.StringIO()):  # ConsoleSink prints; the trace is the output
        anyio.run(_trace, config, ticks, emit)


def main(argv: Optional[List[str]] = None) -> int:
    """Command line: trace one config. Returns the exit code."""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("config", type=Path)
    parser.add_argument("--ticks", type=int, default=300)
    parser.add_argument("-o", "--out", type=Path, help="write here instead of stdout")
    args = parser.parse_args(argv)
    ensure_baseline("tools.parity.trace")
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        with args.out.open("w") as f:
            trace(args.config, args.ticks, f)
    else:
        trace(args.config, args.ticks, sys.stdout)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
