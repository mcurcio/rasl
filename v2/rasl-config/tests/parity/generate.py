"""Write ``expected.json``: what Python's config stages make of each ``*.conf`` here.

Run from the repository root after adding or changing a case:

    uv run python v2/rasl-config/tests/parity/generate.py

The stages stop short of building nodes (``parse_document``, ``read_graph_lines``, ``expand``,
``ui_settings``, ``runtime_settings``), so no case depends on which node types are ported.
``tests/parity.rs`` runs the same stages in Rust and compares: the plan ids, or the error
exactly as ``str(ConfigError)`` prints it.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

from rasl.config.document import ConfigError, parse_document
from rasl.config.expand import expand
from rasl.config.settings import runtime_settings, ui_settings
from rasl.config.structure import read_graph_lines

HERE = Path(__file__).parent


def outcome(text: str) -> dict[str, object]:
    """What Python's config stages make of ``text``."""
    try:
        tree = parse_document(text)
        expansion = expand(read_graph_lines(tree))
        ui = ui_settings(tree)
        runtime = runtime_settings(tree)
    except ConfigError as error:
        return {"error": str(error)}
    return {
        "nodes": [node.path_id for node in expansion.nodes],
        "ui": [ui.enabled, ui.host, ui.port],
        "runtime": [runtime.max_consecutive_errors, runtime.debug_frames],
    }


def main() -> int:
    """Write ``expected.json``."""
    cases = {case.stem: outcome(case.read_text(encoding="utf-8")) for case in sorted(HERE.glob("*.conf"))}
    (HERE / "expected.json").write_text(json.dumps(cases, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"{len(cases)} cases", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
