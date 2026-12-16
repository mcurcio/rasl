"""Write oracle.json: device packets made by Python, which the Rust tests compare byte for byte.

Run from the repository root: ``uv run python v2/rasl-devices/tests/fixtures/gen_oracle.py``.
The sACN packets come from the ``sacn`` library (the oracle the Python tests use) and from
rasl's own encoder; the LIFX, Govee and DDP packets from rasl's Python clients.
"""

from __future__ import annotations

import json
from pathlib import Path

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
    return cases


def lifx_rows() -> list:
    import numpy as np

    from rasl.devices.lifx.node import LifxSinkNode

    node = LifxSinkNode(LifxSinkNode.Config(id="l", target="10.0.0.1"))
    rows = [[0.0, 0.0, 0.0, 0.0], [1.0, 1.0, 1.0, 1.0], [0.5, 0.5, 0.5, 0.5], [0.25, 0.75, 0.1, 0.3333],
            [-0.5, 1.5, 0.999999, 0.0001], [0.123456, 0.654321, 0.5000076, 0.2000001]]
    return [{"row": row, "hsbk": list(node._row_to_lifx_color(np.asarray(row, dtype=np.float32)))} for row in rows]


def main() -> None:
    data = {"sacn": sacn(), "lifx": lifx(), "lifx_targets": lifx_targets(), "lifx_rows": lifx_rows()}
    path = Path(__file__).with_name("oracle.json")
    path.write_text(json.dumps(data, indent=1, ensure_ascii=False) + "\n")


if __name__ == "__main__":
    main()
