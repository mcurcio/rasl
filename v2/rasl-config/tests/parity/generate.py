"""Write ``expected.json``: what Python's config stages make of each ``*.conf`` here.

Run from the repository root after adding or changing a case:

    uv run python v2/rasl-config/tests/parity/generate.py

``--check`` (CI's parity job) writes nothing and exits 1 if ``expected.json`` is stale.

The stages stop short of building nodes (``parse_document``, ``read_graph_lines``, ``expand``,
``ui_settings``, ``runtime_settings``), so no case depends on which node types are ported.
``tests/parity.rs`` runs the same stages in Rust and compares: the plan ids, or the error
exactly as ``str(ConfigError)`` prints it.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

from knobly import memory_source

from rasl.config.document import ConfigError, _processor, _render
from rasl.config.expand import expand
from rasl.config.settings import runtime_settings, ui_settings
from rasl.config.structure import read_graph_lines

HERE = Path(__file__).parent


SEPARATOR = "#--- "
"""A line that starts another file of the case: ``#--- <path>``. The text before the first one
is the root file, named ``config`` as ``parse_document`` names a text."""


def files_of(text: str) -> dict[str, str]:
    """A case's files, by path: the root ``config``, then each ``#--- <path>`` section."""
    files: dict[str, str] = {}
    path, lines = "config", []
    for line in text.splitlines(keepends=True):
        if line.startswith(SEPARATOR):
            files[path] = "".join(lines)
            path, lines = line[len(SEPARATOR) :].strip(), []
        else:
            lines.append(line)
    files[path] = "".join(lines)
    return files


def outcome(text: str) -> dict[str, object]:
    """What Python's config stages make of ``text`` (loaded as ``parse_document`` loads a text,
    with the other files of the case beside it)."""
    try:
        tree = _render(_processor(memory_source(files_of(text))).load("config"))
        expansion = expand(read_graph_lines(tree))
        ui = ui_settings(tree)
        runtime = runtime_settings(tree)
    except ConfigError as error:
        return {"error": str(error)}
    return {
        "nodes": [node.path_id for node in expansion.nodes],
        "ui": [ui.enabled, ui.host, ui.port],
        "runtime": [runtime.max_consecutive_errors, runtime.debug_frames, str(runtime.transition)],
    }


def main() -> int:
    """Write ``expected.json``, or with ``--check`` exit 1 if it is not what Python makes now."""
    # A case named ``<name>.xfail.conf`` is a known difference: Rust must not match it yet
    cases = {case.stem: outcome(case.read_text(encoding="utf-8")) for case in sorted(HERE.glob("*.conf"))}
    text = json.dumps(cases, indent=2, ensure_ascii=False) + "\n"
    path = HERE / "expected.json"
    if "--check" in sys.argv[1:]:
        if path.read_text(encoding="utf-8") != text:
            print(f"{path} is stale: run generate.py and commit it", file=sys.stderr)
            return 1
        print(f"{len(cases)} cases, current", file=sys.stderr)
        return 0
    path.write_text(text, encoding="utf-8")
    print(f"{len(cases)} cases", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
