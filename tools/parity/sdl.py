"""Export the GraphQL schema the Python server serves, as SDL, for the Rust server to match.

The Rust server (``rasl-app``) must serve the same schema as Strawberry does today, so the
JS web UI keeps working; ``v2/parity/schema.graphql`` is that schema, printed by Strawberry.
Run from the repository root::

    uv run python -m tools.parity.sdl            # writes v2/parity/schema.graphql
    uv run python -m tools.parity.sdl --check    # exits 1 if the file is stale
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path
from typing import List, Optional

OUT = Path("v2/parity/schema.graphql")


def render() -> str:
    """The schema's SDL, as Strawberry prints it, ending in one newline."""
    from rasl.app.server.graphql_api import schema

    return schema.as_str().rstrip("\n") + "\n"


def main(argv: Optional[List[str]] = None) -> int:
    """Write the SDL, or with ``--check`` compare it to the file; returns the exit code."""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--check", action="store_true", help="fail if the committed SDL is stale")
    args = parser.parse_args(argv)
    text = render()
    if args.check:
        if not OUT.exists() or OUT.read_text() != text:
            print(f"{OUT} is stale: rerun python -m tools.parity.sdl", file=sys.stderr)
            return 1
        return 0
    OUT.write_text(text)
    print(f"wrote {OUT} ({text.count(chr(10))} lines)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
