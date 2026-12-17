"""Write oracle.json: device packets made by Python, which the Rust tests compare byte for byte.

Run from the repository root: ``uv run python v2/rasl-devices/tests/fixtures/gen_oracle.py``.
The sACN packets come from the ``sacn`` library (the oracle the Python tests use) and from
rasl's own encoder; the LIFX, Govee and DDP packets from rasl's Python clients.
"""

from __future__ import annotations

import json
import os
import platform
import subprocess
import sys
from pathlib import Path

_FLAG = "RASL_PARITY_BASELINE"


def _ensure_baseline() -> None:
    """Re-run this script with numpy's dispatched CPU kernels disabled and the hash seed
    pinned, as ``tools/parity/baseline.py`` (PR 34) runs a module; inline here because this
    is a script, not a module. Returns only in the baseline process."""
    if os.environ.get(_FLAG) == "1":
        return
    dispatched = subprocess.run(
        [sys.executable, "-c", "from numpy._core._multiarray_umath import __cpu_dispatch__ as d; print(' '.join(d))"],
        check=True, capture_output=True, text=True,
    ).stdout.strip()
    env = dict(os.environ, NPY_DISABLE_CPU_FEATURES=dispatched, PYTHONHASHSEED="0", **{_FLAG: "1"})
    sys.stdout.flush()
    os.execve(sys.executable, [sys.executable, *sys.argv], env)


def _platform() -> dict:
    """What the goldens were made with: numpy, its kernels, and the C library."""
    import numpy as np
    from numpy._core._multiarray_umath import __cpu_dispatch__, __cpu_features__

    disabled = set(os.environ.get("NPY_DISABLE_CPU_FEATURES", "").replace(",", " ").split())
    baseline = (
        os.environ.get("PYTHONHASHSEED") == "0"
        and set(__cpu_dispatch__) <= disabled
        and not any(__cpu_features__.get(f) for f in __cpu_dispatch__)
    )
    libc, version = platform.libc_ver()
    return {"numpy": np.__version__, "kernels": "baseline" if baseline else "dispatched",
            "machine": platform.machine(), "libc": libc, "libc_version": version}

from sacn.messages.data_packet import DataPacket
from sacn.messages.sync_packet import SyncPacket

from rasl.devices.lifx.client import _encode_set_color_packet, parse_target_list
from rasl.devices.sacn.protocol import encode_data

CID_A = bytes(range(16))
CID_B = bytes(range(16, 32))


def sacn() -> dict:
    out = {"library_data": [], "library_terminated": None, "library_sync": None, "rasl_data": []}
    slots = bytes((i * 7) & 0xFF for i in range(512))
    for universe in (1, 0x1234, 63999):
        packet = DataPacket(
            cid=tuple(CID_A), sourceName="rasl oracle", universe=universe, dmxData=tuple(slots),
            priority=120, sequence=77, sync_universe=3,
        )
        out["library_data"].append({"universe": universe, "hex": bytes(packet.getBytes()).hex()})
    terminated = DataPacket(cid=tuple(CID_B), sourceName="x", universe=5, dmxData=tuple(bytes(512)), streamTerminated=True)
    out["library_terminated"] = bytes(terminated.getBytes()).hex()
    out["library_sync"] = bytes(SyncPacket(cid=tuple(CID_A), syncAddr=63999, sequence=200).getBytes()).hex()
    for args in [
        dict(universe=9, sequence=3, priority=100, source_name="rasl", slots=bytes(range(10))),
        dict(universe=7, sequence=42, priority=150, source_name="Wohnzimmer ✓", slots=bytes(range(200)),
             terminated=True, sync_address=9),
        dict(universe=1, sequence=0, priority=0, source_name="", slots=b"", start_code=0xDD),
        dict(universe=63999, sequence=255, priority=200, source_name="x" * 63,
             slots=bytes((i * 13) & 0xFF for i in range(512))),
    ]:
        raw = encode_data(CID_A, **args)
        out["rasl_data"].append({**{k: (v.hex() if isinstance(v, bytes) else v) for k, v in args.items()}, "hex": raw.hex()})
    return out


def lifx() -> list:
    cases = []
    for mac, source_id, sequence, hsbk, duration_ms in [
        (None, 0x12345678, 0, (0, 0, 0, 1500), 0),
        (bytes.fromhex("d073d5010203"), 0xDEADBEEF, 255, (65535, 32768, 12345, 9000), 250),
        (bytes.fromhex("d073d50102030405"), 1, 7, (100, 200, 300, 3500), 60000),
    ]:
        raw = _encode_set_color_packet(
            source_id=source_id, sequence=sequence, mac=mac, hue=hsbk[0], saturation=hsbk[1],
            brightness=hsbk[2], kelvin=hsbk[3], duration_ms=duration_ms, rapid=False,
        )
        cases.append({"mac": mac.hex() if mac else None, "source_id": source_id, "sequence": sequence,
                      "hsbk": list(hsbk), "duration_ms": duration_ms, "hex": raw.hex()})
    return cases


def lifx_targets() -> list:
    cases = []
    for text in ["10.0.0.5", "10.0.0.5:56701", "d0:73:d5:01:02:03@10.0.0.6", "d073d5010203@10.0.0.6:1234",
                 "d0-73-d5-01-02-03-04-05@[fe80::1]:56700", "[::1]", " 10.0.0.1 , ,10.0.0.2 ", ""]:
        cases.append({"text": text, "endpoints": [
            {"ip": e.ip, "port": e.port, "mac": e.mac.hex() if e.mac else None} for e in parse_target_list(text)
        ]})
    for text in ["zz@10.0.0.1", "[::1", ":56700", "10.0.0.1:port", "[::1]x", "10.0.0.1:70000"]:
        try:
            endpoints = parse_target_list(text)
        except ValueError as exc:
            cases.append({"text": text, "error": str(exc)})
            continue
        cases.append({"text": text, "endpoints": [
            {"ip": e.ip, "port": e.port, "mac": e.mac.hex() if e.mac else None} for e in endpoints
        ]})
    return cases


def lifx_rows() -> list:
    import numpy as np

    from rasl.devices.lifx.node import LifxSinkNode

    node = LifxSinkNode(LifxSinkNode.Config(id="l", target="10.0.0.1"))
    rows = [[0.0, 0.0, 0.0, 0.0], [1.0, 1.0, 1.0, 1.0], [0.5, 0.5, 0.5, 0.5], [0.25, 0.75, 0.1, 0.3333],
            [-0.5, 1.5, 0.999999, 0.0001], [0.123456, 0.654321, 0.5000076, 0.2000001]]
    return [{"row": row, "hsbk": list(node._row_to_lifx_color(np.asarray(row, dtype=np.float32)))} for row in rows]


def ddp() -> dict:
    """Datagrams rasl's DDPClient sends to a loopback socket, hex, per case."""
    import socket

    import numpy as np

    from rasl.devices.ddp.client import DDPClient

    def capture(run) -> list[str]:
        rx = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        rx.bind(("127.0.0.1", 0))
        rx.settimeout(0.5)
        client = DDPClient("127.0.0.1", rx.getsockname()[1])
        run(client)
        client.close()
        out = []
        try:
            while True:
                out.append(rx.recv(2048).hex())
        except TimeoutError:
            pass
        rx.close()
        return out

    big = (np.arange(3000) % 251).astype(np.uint8)

    def blocking(c: DDPClient) -> None:
        c.connect()
        c.send(big)

    def every_packet(c: DDPClient) -> None:
        c.connect(blocking=False)
        assert c.send_nonblocking(big, push_every_packet=True) == 0

    def resumed(c: DDPClient) -> None:
        c.connect(blocking=False)
        assert c.send_nonblocking(big, start_offset=1440) == 0

    def wrap(c: DDPClient) -> None:
        c.connect()
        for i in range(17):
            c.send(np.array([i, i, i], dtype=np.uint8))

    def floats(c: DDPClient) -> None:
        c.connect()
        c.send(np.array([-1.0, 0.0, 0.5, 0.999, 1.0, 2.0], dtype=np.float32))

    return {"frame_hex": big.tobytes().hex(), "blocking": capture(blocking), "every_packet": capture(every_packet),
            "resumed": capture(resumed), "wrap": capture(wrap), "floats": capture(floats)}


def govee() -> list:
    """colorwc datagrams from PR 32's encoder (its module once merged, else read from that branch)."""
    try:
        from rasl.devices.govee.client import encode_colorwc
    except ImportError:
        import subprocess
        import types

        source = subprocess.run(
            ["git", "show", "origin/claude/project-thread-aehh36:src/rasl/devices/govee/client.py"],
            check=True, capture_output=True, text=True,
        ).stdout
        module = types.ModuleType("govee_client")
        exec(compile(source, "govee/client.py", "exec"), module.__dict__)
        encode_colorwc = module.encode_colorwc
    return [{"rgb": rgb, "hex": encode_colorwc(*rgb).hex()} for rgb in [(0, 0, 0), (255, 128, 0), (1, 22, 255)]]


def main() -> None:
    _ensure_baseline()
    data = {"_platform": _platform(), "sacn": sacn(), "lifx": lifx(), "lifx_targets": lifx_targets(), "lifx_rows": lifx_rows(),
            "ddp": ddp(), "govee": govee()}
    path = Path(__file__).with_name("oracle.json")
    path.write_text(json.dumps(data, indent=1, ensure_ascii=False) + "\n")


if __name__ == "__main__":
    main()
