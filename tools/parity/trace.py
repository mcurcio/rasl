"""Record a golden parity trace: what every node of a rasl config reads and writes, tick by tick.

The Rust port is checked against these traces (``v2/parity/``). The tracer runs the Python
runtime's own pieces (``Runtime``'s node host, executor and resources) with no wall time and
no network, so a trace depends only on the config, the tick count and numpy. The fixed values
(``t0``, the cron epoch, the sACN CID, the LIFX source id, the stimulus) are in
``v2/parity/run-rules.json``, which the Rust writer reads too.

- **Clock.** Ticks come from ``DueTimes`` with ``t0``: a sink at ``hz`` is due at ``n / hz``
  and sinks due at the same instant share a tick, as in ``Scheduler``, but nothing sleeps and
  no tick is ever late, so none is dropped. Each node's last-run time is set to the current
  synthetic time whenever it starts (or restarts after errors), so its first ``dt`` is
  measured from then. A received sACN universe stamps its frames with synthetic time too.
  A ``cron`` node reads ``cron_epoch + t`` instead of ``datetime.now``.
- **Network.** Every socket a device opens is a fake that records what is sent; nothing
  leaves the process. Each datagram (or TCP write) is a ``packet`` row. sACN's CID and LIFX's
  source id, random in Python, are fixed. A Govee lamp's status query gets no answer, so the
  node uses its configured channels.
- **Kernels and platform.** The command line re-runs itself with numpy on its baseline float
  kernels (``tools.parity.baseline``); it refuses to run off x86_64 glibc 2.39 or off the
  baseline kernels unless ``--force`` is given, because both change float results.
- **Stimulus.** Every universe a ``SacnUniverse`` receives gets E1.31 data packets before each
  tick from ``SacnStimulus``: two sources whose priorities, overlap, termination and silence
  follow the phases in ``run-rules.json``, so merging, timeouts and metadata are exercised.

The trace is JSON Lines. The first line is the header (``kind: header``); then the startup
rows (``tick: -1``), then per tick a ``tick`` row and the rows the tick produced in the order
they happened, then the shutdown rows (``tick`` equal to the tick count). With
``--record-every N`` only every Nth tick's rows are kept (long runs); the run itself is whole.

- ``frame``: ``{tick, t, node, io, port, topic, metadata, type, domain, layout, dtype, shape,
  data}``: a frame an output published (``io: out``) or an input read (``io: in``). ``data`` is
  base64 of the array's little-endian bytes in its own dtype (float32 stays float32);
  ``layout`` holds the payload's other attributes (a color's model and encoding, a counter's
  value and modulus). A payload with no array has ``data: null``.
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
from tools.parity.baseline import BLAS, ensure_baseline, kernels

TRACE_FORMAT = 1

RUN_RULES_PATH = Path(__file__).resolve().parents[2] / "v2" / "parity" / "run-rules.json"
RULES: Dict[str, Any] = json.loads(RUN_RULES_PATH.read_text())
"""How a trace is run (``v2/parity/run-rules.json``), shared with the Rust side."""

T0: float = RULES["t0"]
"""The synthetic clock's origin: tick ``n`` of a ``hz`` sink is at ``T0 + n / hz``."""

CRON_EPOCH = _dt.datetime.fromisoformat(RULES["cron_epoch"])
"""What a cron node's clock reads at ``t = 0`` (naive, like ``datetime.now()``): 5 s before
a minute boundary, so a cron schedule changes during even a short trace."""

FIXED_SACN_CID = bytes.fromhex(RULES["sacn_cid"])
"""The sACN CID every sender and receiver uses while tracing (uuid4 in a real run)."""

FIXED_LIFX_SOURCE: int = RULES["lifx_source"]
"""The LIFX source id every client uses while tracing (random in a real run)."""

PLATFORM = ("x86_64", "glibc", "2.39")
"""Where goldens are made: numpy's baseline kernels call this C library's maths."""


class SacnStimulus:
    """The sACN packets the stimulus sends before each tick (``RULES["stimulus"]["sacn"]``).

    Sources and phases repeat every ``period`` ticks; a source's sequence counts its packets
    per universe. Holds that count, so call ``packets`` for every tick, in order.
    """

    def __init__(self) -> None:
        rules = RULES["stimulus"]["sacn"]
        self._period: int = rules["period"]
        self._count: int = rules["slot_count"]
        self._sources = [
            (bytes.fromhex(x["cid"]), x["name"], tuple(x["slot_rule"])) for x in rules["sources"]
        ]
        self._phases = rules["phases"]
        self._sent: Dict[Tuple[int, int], int] = {}

    def slots(self, source: int, universe: int, tick: int) -> bytes:
        """The DMX slots ``source`` sends ``universe`` before ``tick``."""
        a, b, c = self._sources[source][2]
        i = np.arange(self._count, dtype=np.int64)
        return ((i * a + tick * b + universe * c) % 256).astype(np.uint8).tobytes()

    def packets(self, universes: List[int], tick: int) -> List[bytes]:
        """The encoded E1.31 data packets to deliver before ``tick``, in order."""
        from rasl.devices.sacn import protocol

        phase_tick = tick % self._period
        phase = next(p for p in self._phases if p["from"] <= phase_tick < p["to"])
        out = []
        for universe in sorted(universes):
            for send in phase["send"]:
                source = send["source"]
                cid, name, _ = self._sources[source]
                sequence = self._sent.get((source, universe), 0)
                self._sent[(source, universe)] = sequence + 1
                out.append(
                    protocol.encode_data(
                        cid,
                        universe,
                        sequence % 256,
                        send["priority"],
                        name,
                        self.slots(source, universe, tick),
                        terminated=bool(send.get("terminated", False)),
                    )
                )
        return out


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


def encode_frame(frame: Any, io: str) -> Dict[str, Any]:
    """The ``io, topic, metadata, type, domain, layout, dtype, shape, data`` of a frame row."""
    row: Dict[str, Any] = {"io": io, "topic": frame.topic, "metadata": _jsonable(dict(frame.metadata))}
    row.update(encode_payload(frame.payload))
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


async def _trace(config: Path, ticks: int, record_every: int, emit: Callable[[Dict[str, Any]], None]) -> None:
    """Load ``config``, run ``ticks`` ticks on the synthetic clock and emit the rows of every
    ``record_every``-th tick (and of starting and stopping the graph)."""
    from rasl.config.reload import ConfigSession
    from rasl.devices.sacn import protocol as sacn_protocol
    from rasl.devices.sacn import universe as sacn_universe
    from rasl.graph.node import TickContext, get_outputs
    from rasl.graph.ports import OutputPort
    from rasl.graph.routing import InputPortProgram
    from rasl.runtime import executor as executor_module
    from rasl.runtime.lifecycle import NodeHost
    from rasl.runtime.runtime import Runtime
    from rasl.runtime.timing import DueTimes

    recorder = _Recorder()
    now = [T0]
    stimulus = SacnStimulus()

    # A received universe stamps its frames with time.monotonic(); Smooth, Energy and Threshold
    # tell a new frame from a held one by that stamp, so on a coarse clock two ticks' frames
    # could share one and the trace would depend on the machine. Stamp with synthetic time.
    synthetic_time = SimpleNamespace(monotonic=lambda: now[0])
    with _offline(recorder), mock.patch.object(sacn_universe, "time", synthetic_time):
        session = ConfigSession(config)
        plan = session.plan
        runtime = Runtime(plan, max_consecutive_errors=session.runtime.max_consecutive_errors or None)
        runtime._clock = lambda: now[0]
        _clock_hooks(plan, lambda: now[0])

        emit(
            {
                "kind": "header",
                "format": TRACE_FORMAT,
                "config": config.as_posix(),
                "ticks": ticks,
                "record_every": record_every,
                "t0": T0,
                "rates": dict(sorted(runtime.rate_drivers.items())),
                "order": list(plan.topological_order),
                "cron_epoch": RULES["cron_epoch"],
                "sacn_cid": RULES["sacn_cid"],
                "lifx_source": RULES["lifx_source"],
                "stimulus": RULES["stimulus"],
                "numpy": np.__version__,
                "numpy_kernels": kernels(),
                "blas": dict(BLAS),
                "libc": "-".join(platform.libc_ver()),
                "machine": platform.machine(),
            }
        )

        # Which (node, port) each output port object and each input program is
        port_keys: Dict[int, Tuple[str, str]] = {}
        for node_id, node in plan.nodes.items():
            for port in get_outputs(node):
                if isinstance(port, OutputPort):
                    port_keys[id(port)] = (node_id, port.name)
        program_keys = {id(program): key for key, program in plan.input_programs.items()}

        rows = recorder.rows

        def _frame_row(key: Tuple[str, str], io: str, frame: Any) -> None:
            if recorder.tick >= 0:
                row = {
                    "kind": "frame",
                    "tick": recorder.tick,
                    "t": recorder.t,
                    "node": key[0],
                    "port": key[1],
                }
                row.update(encode_frame(frame, io))
                rows.append(row)

        real_publish = OutputPort._publish

        def _publish(port: OutputPort) -> Any:
            frame = real_publish(port)
            key = port_keys.get(id(port))
            if frame is not None and key is not None:
                _frame_row(key, "out", frame)
            return frame

        real_populate = InputPortProgram.populate

        def _populate(program: Any, *args: Any, **kwargs: Any) -> Any:
            result = real_populate(program, *args, **kwargs)
            key = program_keys.get(id(program))
            frame = program.target.read()
            if key is not None and frame is not None:
                _frame_row(key, "in", frame)
            return result

        real_start = NodeHost.start

        async def _start(host: Any, start_plan: Any, node_id: str) -> None:
            # A node started (or restarted by a retry) counts its dt from the synthetic clock
            await real_start(host, start_plan, node_id)
            host.runtimes[node_id].last_invoke_time = now[0]

        executor = runtime.executor
        real_failed = executor._node_failed

        def _node_failed(node_id: str, error: Exception, elapsed_ms: float) -> None:
            if recorder.tick >= 0:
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

        def _flush(keep: bool) -> None:
            if keep:
                for row in rows:
                    emit(row)
            rows.clear()

        with (
            mock.patch.object(OutputPort, "_publish", _publish),
            mock.patch.object(InputPortProgram, "populate", _populate),
            mock.patch.object(NodeHost, "start", _start),
            mock.patch.object(executor_module.logger, "error", lambda *a, **k: None),
        ):
            async with anyio.create_task_group() as tg:
                host = runtime._host
                host.attach(tg)
                host.bind_ports(plan)
                recorder.tick = -1
                for node_id in plan.topological_order:
                    await host.start(plan, node_id)
                _flush(True)  # what starting sent (tick -1)

                due = DueTimes(runtime.rate_drivers, T0, None) if runtime.rate_drivers else None
                for n in range(ticks):
                    if due is None:
                        break
                    target, sinks = due.next()
                    now[0] = target
                    recorder.tick, recorder.t = n, target - T0
                    keep = n % record_every == 0
                    if keep:
                        emit({"kind": "tick", "tick": n, "t": target - T0, "sinks": list(sinks)})

                    # The stimulus arrives between ticks, as packets from the network would
                    for fake in _FakeReceiverSocket.instances:
                        receiver = fake.listener._on_frame.__self__
                        for raw in stimulus.packets(list(receiver._subscribers), n):
                            frame = sacn_protocol.decode(raw)
                            assert frame is not None
                            fake.listener._on_frame(frame, target)

                    await runtime._tick(TickContext(tick=n, t=target - T0, dt=0.0, wall_time=target), sinks)
                    _flush(keep)
                    due.advance(sinks, target)

                recorder.tick = ticks
                recorder.t = now[0] - T0
                await host.stop_all(plan)
                await runtime.resources.close_all()
                _flush(True)  # what stopping sent (tick == ticks)
                tg.cancel_scope.cancel()


def trace(config: Path, ticks: int, out: TextIO, *, record_every: int = 1) -> None:
    """Write the trace of ``ticks`` ticks of ``config`` to ``out`` as JSON Lines, keeping
    every ``record_every``-th tick."""
    _quiet_logs()

    def emit(row: Dict[str, Any]) -> None:
        out.write(json.dumps(row, separators=(",", ":")) + "\n")

    with contextlib.redirect_stdout(io.StringIO()):  # ConsoleSink prints; the trace is the output
        anyio.run(_trace, config, ticks, record_every, emit)


def check_platform(force: bool) -> None:
    """Refuse to make goldens anywhere but ``PLATFORM`` with numpy's baseline kernels, where
    they reproduce; ``force`` only warns (for a trace that is not a golden)."""
    here = (platform.machine(), *platform.libc_ver())
    problems = []
    if here != PLATFORM:
        problems.append(f"this is {' '.join(here)}, goldens are made on {' '.join(PLATFORM)}")
    if kernels() != "baseline":
        problems.append("numpy is not on its baseline kernels")
    if problems:
        message = "; ".join(problems)
        if not force:
            raise SystemExit(f"refusing to trace: {message} (--force to trace anyway)")
        print(f"warning: {message}", file=sys.stderr)


def main(argv: Optional[List[str]] = None) -> int:
    """Command line: trace one config. Returns the exit code."""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("config", type=Path)
    parser.add_argument("--ticks", type=int, default=300)
    parser.add_argument("--record-every", type=int, default=1, help="keep only every n-th tick's rows")
    parser.add_argument("--force", action="store_true", help="trace on another platform (not a golden)")
    parser.add_argument("-o", "--out", type=Path, help="write here instead of stdout")
    args = parser.parse_args(argv)
    ensure_baseline("tools.parity.trace")
    check_platform(args.force)
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        with args.out.open("w") as f:
            trace(args.config, args.ticks, f, record_every=args.record_every)
    else:
        trace(args.config, args.ticks, sys.stdout, record_every=args.record_every)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
