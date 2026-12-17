"""Regenerate (or check) the plan dumps under ``v2/parity/plans/``.

A plan dump is what ``GraphBuilder.build`` decided for a config, as JSON: the node order, the
edges, the back edges, the element counts, the output types and each input port's route.
``rasl_graph::testing::plan_dump`` writes the same document from a Rust ``ExecutionPlan``, so
the Rust builder is checked against Python's for the shipped configs and the per-node graphs.
Run from the repository root::

    uv run python -m tools.parity.plans            # rewrite every dump
    uv run python -m tools.parity.plans --check    # exit 1 if any dump is stale or missing
    uv run python -m tools.parity.plans twinkle    # only the dumps whose name contains this

Format (version 1); every map is sorted by key, so the bytes repeat:

- ``format``: 1; ``config``: the config's file name.
- ``order``: the plan's topological order.
- ``edges``: per edge, in the plan's adjacency order, ``[source, source_port, target,
  target_port, source_slice, target_slice, repeat, repeat_until]``; a slice is ``[start, end]``
  with ``end`` null when open, or null for the whole port.
- ``back_edges``: sorted ``[source, source_port, target, target_port]``.
- ``input_counts``, ``output_counts``, ``output_types``: ``{node: {port: value}}``; an output
  count is null where unknown, a type is its payload class name.
- ``routes``: ``{node: {port: route}}``, where a route has ``rows`` and ``cols`` (the buffer's
  fixed shape, null when it follows the source), ``passthrough`` (``[node, port]`` or null),
  ``passthrough_is_back_edge``, ``buffer_type``, ``takes_plain``, ``device_model`` (a class
  name or null) and ``ops``. An op is ``{op: "copy" | "repeat", source, source_port,
  is_back_edge, src: [start, end], dst: [start, end]}``, ends null when open (Python's -1),
  plus ``repeat`` and ``repeat_until`` for a repeat.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

PLAN_FORMAT = 1
SHIPPED = ("family_room.conf", "hyperhdr.conf", "virtual.conf")
GRAPHS = Path("v2/parity/graphs")
PLANS = Path("v2/parity/plans")


def _slice(value: Any) -> Optional[List[Optional[int]]]:
    return None if value is None else [value.start, value.end]


def _end(value: int) -> Optional[int]:
    return None if value < 0 else value


def _nested(entries: Dict[Tuple[str, str], Any]) -> Dict[str, Dict[str, Any]]:
    out: Dict[str, Dict[str, Any]] = {}
    for (node, port), value in sorted(entries.items()):
        out.setdefault(node, {})[port] = value
    return out


def _op(op: Any) -> Dict[str, Any]:
    from rasl.graph.routing import RepeatSliceOp

    out: Dict[str, Any] = {
        "op": "repeat" if isinstance(op, RepeatSliceOp) else "copy",
        "source": op.source,
        "source_port": op.source_port,
        "is_back_edge": op.is_back_edge,
        "src": [op.src_start, _end(op.src_end)],
        "dst": [op.dst_start, _end(op.dst_end)],
    }
    if isinstance(op, RepeatSliceOp):
        out["repeat"] = op.repeat
        out["repeat_until"] = op.repeat_until
    return out


def _route(program: Any) -> Dict[str, Any]:
    return {
        "rows": program.fixed_rows,
        "cols": program.fixed_cols,
        "passthrough": list(program.passthrough) if program.passthrough else None,
        "passthrough_is_back_edge": program.passthrough_is_back_edge,
        "buffer_type": program.buffer_type.__name__,
        "takes_plain": program.takes_plain,
        "device_model": program.device_model.__name__ if program.device_model else None,
        "ops": [_op(op) for op in program.ops],
    }


def dump(plan: Any, config_name: str) -> Dict[str, Any]:
    """The plan dump of a built ``ExecutionPlan``."""
    edges = [
        [
            e.source,
            e.source_port,
            e.target,
            e.target_port,
            _slice(e.source_slice),
            _slice(e.target_slice),
            e.repeat,
            e.repeat_until,
        ]
        for edge_list in plan.adjacency.values()
        for e in edge_list
    ]
    return {
        "format": PLAN_FORMAT,
        "config": config_name,
        "order": list(plan.topological_order),
        "edges": edges,
        "back_edges": [list(e) for e in sorted(plan.back_edges)],
        "input_counts": _nested(dict(plan.input_counts)),
        "output_counts": _nested(dict(plan.output_counts)),
        "output_types": _nested({k: t.__name__ for k, t in plan.output_types.items()}),
        "routes": _nested({k: _route(p) for k, p in plan.input_programs.items()}),
    }


def render(config: Path) -> bytes:
    """The plan dump of ``config`` as JSON text, as the files hold it."""
    from rasl.config.reload import ConfigSession

    plan = ConfigSession(config).plan
    return (json.dumps(dump(plan, config.name), indent=1, sort_keys=True) + "\n").encode()


def plans() -> List[Tuple[Path, Path]]:
    """Every ``(config, plan dump)`` pair, shipped configs first."""
    pairs = [(Path(name), PLANS / f"{Path(name).stem}.json") for name in SHIPPED]
    pairs += [(conf, PLANS / "graphs" / f"{conf.stem}.json") for conf in sorted(GRAPHS.glob("*.conf"))]
    return pairs


def main(argv: Optional[List[str]] = None) -> int:
    """Write or check the dumps; returns the exit code."""
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument("--check", action="store_true", help="fail if a dump is stale or missing")
    parser.add_argument("only", nargs="*", help="only dumps whose name contains one of these")
    args = parser.parse_args(argv)
    stale = []
    for config, path in plans():
        if args.only and not any(o in path.name for o in args.only):
            continue
        text = render(config)
        if args.check:
            if not path.exists() or path.read_bytes() != text:
                stale.append(path)
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(text)
        print(f"wrote {path} ({len(text):,} bytes)")
    for path in stale:
        print(f"{path} is stale: rerun python -m tools.parity.plans", file=sys.stderr)
    return 1 if stale else 0


if __name__ == "__main__":
    raise SystemExit(main())
