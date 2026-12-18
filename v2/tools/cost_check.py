#!/usr/bin/env python3
"""Hold what nesting graphs costs, in instructions counted by Valgrind's callgrind.

Timing is too noisy on shared CI runners, so each check counts the instructions two
functions of one ignored test (`counted`) execute, and compares them:

- `nesting_cost`: the same ticks on 1000 sources and sinks written flat and nested one
  pair to a graph. Nested may cost at most 2% more (owner, 2026-12-18: "Gate at 2% now").
- `load_cost`: loading a chain of graph types 250 deep and one 500 deep. Twice the depth
  may cost at most 4 times as much: the ids spell their paths, so the work grows with the
  square of the depth (owner, 2026-12-18: "Accept, keep path names"); walking the chain
  again for each level cost 5.1 times (alpha before rasl-5u93).

Run from v2/ with valgrind installed: `python3 tools/cost_check.py`. Exits 1 when a check
fails, 2 when it cannot count.
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
import tempfile
from pathlib import Path

# (test target, counted function, base function, most counted / base, what it holds)
CHECKS = [
    ("nesting_cost", "nested_ticks", "flat_ticks", 1.02, "nesting adds at most 2% to a tick"),
    ("load_cost", "load_deeper", "load_deep", 4.0, "twice the depth loads in at most 4x"),
]


def test_binaries(targets: list[str]) -> dict[str, str]:
    """Build the test targets in release and return each one's executable."""
    command = ["cargo", "test", "--release", "--locked", "-p", "rasl-app", "--no-run"]
    command += [arg for target in targets for arg in ("--test", target)]
    command += ["--message-format=json"]
    built = subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True).stdout
    found = {}
    for line in built.splitlines():
        message = json.loads(line)
        target = message.get("target", {})
        if message.get("executable") and target.get("name") in targets:
            found[target["name"]] = message["executable"]
    return found


def counts(binary: str, names: list[str]) -> dict[str, int]:
    """Run the binary's `counted` test under callgrind, collecting only inside `names`,
    and return each one's inclusive instruction count."""
    with tempfile.TemporaryDirectory() as tmp:
        out = Path(tmp) / "callgrind.out"
        command = ["valgrind", "--tool=callgrind", f"--callgrind-out-file={out}"]
        command += [f"--toggle-collect=*::{name}" for name in names]
        command += [binary, "--ignored", "--exact", "counted", "--test-threads=1"]
        subprocess.run(command, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        annotated = subprocess.run(
            ["callgrind_annotate", "--inclusive=yes", str(out)],
            check=True,
            stdout=subprocess.PIPE,
            text=True,
        ).stdout
    found: dict[str, int] = {}
    for name in names:
        pattern = re.compile(rf"^\s*([\d,]+) \(.*::{re.escape(name)}(?:\s|$)", re.MULTILINE)
        match = pattern.search(annotated)
        if match:
            found[name] = int(match.group(1).replace(",", ""))
    return found


def main() -> int:
    binaries = test_binaries([target for target, *_ in CHECKS])
    failed = False
    for target, counted, base, limit, holds in CHECKS:
        if target not in binaries:
            print(f"{target}: no test binary built", file=sys.stderr)
            return 2
        found = counts(binaries[target], [counted, base])
        if counted not in found or base not in found:
            print(f"{target}: callgrind counted {sorted(found)}, not {counted} and {base}", file=sys.stderr)
            return 2
        ratio = found[counted] / found[base]
        verdict = "ok" if ratio <= limit else "FAILED"
        print(
            f"{target}: {counted} {found[counted]:,} / {base} {found[base]:,} = {ratio:.4f} "
            f"(limit {limit}: {holds}) {verdict}"
        )
        failed |= ratio > limit
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
