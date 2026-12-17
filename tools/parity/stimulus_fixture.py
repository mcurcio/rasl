"""Write the sACN stimulus fixture: the packets the Python tracer delivers, for rasl-parity's
``SacnStimulus`` to be checked against (``v2/parity/fixtures/stimulus.json``).

Run from the repository root::

    uv run python -m tools.parity.stimulus_fixture            # write it
    uv run python -m tools.parity.stimulus_fixture --check    # exit 1 if it is stale
"""

from __future__ import annotations

import argparse
import base64
import json
import sys
from pathlib import Path
from typing import List, Optional

from tools.parity.trace import SacnStimulus

OUT = Path("v2/parity/fixtures/stimulus.json")
UNIVERSES = [2, 1]  # given unsorted: the stimulus sorts them
TICKS = 610  # two periods and a bit


def render() -> str:
    """The fixture: per tick, the packets' fields, decoded back from their E1.31 bytes."""
    from rasl.devices.sacn import protocol

    stimulus = SacnStimulus()
    ticks = []
    for tick in range(TICKS):
        packets = []
        for raw in stimulus.packets(UNIVERSES, tick):
            frame = protocol.decode(raw)
            assert frame is not None
            packets.append(
                {
                    "cid": frame.cid.hex(),
                    "source_name": frame.source_name,
                    "universe": frame.universe,
                    "sequence": frame.sequence,
                    "priority": frame.priority,
                    "terminated": frame.terminated,
                    "slots": base64.b64encode(bytes(frame.slots)).decode(),
                }
            )
        ticks.append(packets)
    doc = {"universes": UNIVERSES, "ticks": ticks}
    return json.dumps(doc, separators=(",", ":")) + "\n"


def main(argv: Optional[List[str]] = None) -> int:
    """Write the fixture, or check it; returns the exit code."""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args(argv)
    text = render()
    if args.check:
        if not OUT.exists() or OUT.read_text() != text:
            print(f"{OUT} is stale: rerun python -m tools.parity.stimulus_fixture", file=sys.stderr)
            return 1
        return 0
    OUT.write_text(text)
    print(f"wrote {OUT} ({len(text):,} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
