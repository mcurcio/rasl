"""Regenerate (or check) every golden parity trace under ``v2/parity/golden/``.

The goldens are the shipped configs (``family_room.conf``, ``hyperhdr.conf``, ``virtual.conf``)
and one small graph per node type (``v2/parity/graphs/*.conf``), each traced for ``TICKS``
ticks by ``tools.parity.trace``, and the shipped configs again over ``LONG_TICKS`` ticks keeping
every ``LONG_EVERY``-th (about ten minutes at 20 Hz, so slow waveforms, cron minutes and the
stimulus's later phases are covered). They are stored gzipped (no timestamp, so the bytes
repeat), and only made on the platform the tracer checks for.
Run from the repository root::

    uv run python -m tools.parity.goldens            # rewrite every golden
    uv run python -m tools.parity.goldens --check    # exit 1 if any golden is stale or missing
    uv run python -m tools.parity.goldens twinkle    # only the goldens whose name contains this
"""

from __future__ import annotations

import argparse
import gzip
import io
import sys
from pathlib import Path
from typing import List, Optional, Tuple

from tools.parity.baseline import ensure_baseline
from tools.parity.trace import check_platform, trace

TICKS = 300
LONG_TICKS = 12_000
LONG_EVERY = 40
SHIPPED = ("family_room.conf", "hyperhdr.conf", "virtual.conf")
GRAPHS = Path("v2/parity/graphs")
GOLDEN = Path("v2/parity/golden")


def goldens() -> List[Tuple[Path, Path, int, int]]:
    """Every ``(config, golden trace, ticks, record_every)``, shipped configs first."""
    out = [(Path(name), GOLDEN / f"{Path(name).stem}.jsonl.gz", TICKS, 1) for name in SHIPPED]
    out += [
        (Path(name), GOLDEN / "long" / f"{Path(name).stem}.jsonl.gz", LONG_TICKS, LONG_EVERY)
        for name in SHIPPED
    ]
    out += [
        (conf, GOLDEN / "graphs" / f"{conf.stem}.jsonl.gz", TICKS, 1)
        for conf in sorted(GRAPHS.glob("*.conf"))
    ]
    return out


def render(config: Path, ticks: int, record_every: int) -> bytes:
    """The trace of ``config`` as uncompressed JSON Lines."""
    out = io.StringIO()
    trace(config, ticks, out, record_every=record_every)
    return out.getvalue().encode()


def first_difference(golden: Path, committed: bytes, fresh: bytes, width: int = 400) -> str:
    """Where a regenerated golden first differs from the committed one: the row number and
    both rows (cut to ``width`` characters), so a stale check in CI says what changed."""
    old, new = committed.splitlines(), fresh.splitlines()
    for n, (a, b) in enumerate(zip(old, new), start=1):
        if a != b:
            return (
                f"{golden}: row {n} differs\n"
                f"  committed: {a[:width].decode(errors='replace')}\n"
                f"  now:       {b[:width].decode(errors='replace')}"
            )
    return f"{golden}: committed has {len(old)} rows, now {len(new)}"


def main(argv: Optional[List[str]] = None) -> int:
    """Write or check the goldens; returns the exit code."""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--check", action="store_true", help="fail if a golden is stale or missing")
    parser.add_argument("only", nargs="*", help="only goldens whose name contains one of these")
    args = parser.parse_args(argv)
    ensure_baseline("tools.parity.goldens")
    check_platform(force=False)
    stale = []
    for config, golden, ticks, every in goldens():
        if args.only and not any(o in golden.as_posix() for o in args.only):
            continue
        text = render(config, ticks, every)
        if args.check:
            if not golden.exists():
                stale.append(golden)
            else:
                committed = gzip.decompress(golden.read_bytes())
                if committed != text:
                    stale.append(golden)
                    print(first_difference(golden, committed, text), file=sys.stderr)
            continue
        golden.parent.mkdir(parents=True, exist_ok=True)
        golden.write_bytes(gzip.compress(text, compresslevel=9, mtime=0))
        print(f"wrote {golden} ({golden.stat().st_size:,} bytes)")
    for golden in stale:
        print(f"{golden} is stale: rerun python -m tools.parity.goldens", file=sys.stderr)
    return 1 if stale else 0


if __name__ == "__main__":
    raise SystemExit(main())
