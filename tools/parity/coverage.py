"""List the Python tests that have no Rust test of the same name yet (shared contract 4).

Each stream ports its domain's pytest functions to Rust tests with the same names, so test
coverage is a diff, not a judgment. A Python test ``tests/<domain>/.../test_file.py::test_x``
(or ``::TestClass::test_x``) counts as ported when the domain's crate (``v2/rasl-<domain>``)
has a function ``test_x``, or ``x`` without the prefix, marked as a test anywhere in its ``src/``
or ``tests/``. A Python test ported under other names (split in two, say) is listed in
``v2/parity/test-renames.txt`` as ``<pytest id>  <rust name>[, <rust name> ...]``, and counts
when every one of those names is a test in the crate. A test that
cannot apply in Rust is listed, with a one-line reason, in ``v2/parity/test-exemptions.txt``
as ``<pytest id>  <reason>`` (a ``#`` line is a comment).

Run from the repository root::

    uv run python -m tools.parity.coverage                 # a table per domain
    uv run python -m tools.parity.coverage --missing color # the color tests not ported yet
    uv run python -m tools.parity.coverage --fail          # exit 1 if any test is missing
"""

from __future__ import annotations

import argparse
import ast
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Dict, Iterable, List, Optional, Set

TESTS = Path("tests")
V2 = Path("v2")
EXEMPTIONS = V2 / "parity" / "test-exemptions.txt"
RENAMES = V2 / "parity" / "test-renames.txt"

DOMAINS = ("units", "signal", "color", "graph", "nodes", "devices", "runtime", "config", "app")
"""The Python packages in import order, each ported by the crate ``rasl-<domain>``."""

# A Rust test function: a #[test] (or #[tokio::test], #[rstest], ...) attribute, other
# attributes or comments, then `fn name(`.
_RUST_TEST = re.compile(
    r"#\[\s*(?:[\w:]*::)?(?:test|rstest)\b[^\]]*\]\s*(?:(?:#\[[^\]]*\]|//[^\n]*)\s*)*"
    r"(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+(\w+)\s*[<(]"
)


@dataclass
class Domain:
    """The Python tests of one domain and which of them are ported."""

    name: str
    tests: List[str] = field(default_factory=list)
    ported: Set[str] = field(default_factory=set)
    exempt: Dict[str, str] = field(default_factory=dict)

    @property
    def missing(self) -> List[str]:
        """Pytest ids neither ported nor exempt, in file order."""
        return [t for t in self.tests if t not in self.ported and t not in self.exempt]


def domain_of(path: Path) -> str:
    """The domain a test file belongs to: its first folder under ``tests/``, or for a file
    directly in ``tests/``, the module it tests (``test_units.py`` is ``units``)."""
    parts = path.relative_to(TESTS).parts
    if len(parts) > 1:
        return parts[0]
    stem = path.stem.removeprefix("test_")
    return stem if stem in DOMAINS else "tooling"


def python_tests(path: Path) -> Iterable[str]:
    """Pytest ids of the test functions in one file (``file::test_x``, ``file::Class::test_x``)."""
    tree = ast.parse(path.read_text(), filename=str(path))
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name.startswith("test_"):
            yield f"{path.as_posix()}::{node.name}"
        elif isinstance(node, ast.ClassDef) and node.name.startswith("Test"):
            for item in node.body:
                if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)) and item.name.startswith(
                    "test_"
                ):
                    yield f"{path.as_posix()}::{node.name}::{item.name}"


def rust_tests(crate: Path) -> Set[str]:
    """Names of every test function in a crate's ``src/`` and ``tests/``."""
    names: Set[str] = set()
    for sub in ("src", "tests"):
        for rs in (crate / sub).rglob("*.rs") if (crate / sub).is_dir() else ():
            names.update(_RUST_TEST.findall(rs.read_text()))
    return names


def read_exemptions(path: Path) -> Dict[str, str]:
    """``pytest id -> reason`` from the exemptions file (empty if there is none)."""
    out: Dict[str, str] = {}
    if path.exists():
        for line in path.read_text().splitlines():
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            test_id, _, reason = line.partition(" ")
            out[test_id] = reason.strip() or "(no reason given)"
    return out


def read_renames(path: Path) -> Dict[str, List[str]]:
    """``pytest id -> the Rust test names it was ported as`` from the renames file."""
    return {
        t: [n.strip() for n in names.split(",") if n.strip()] for t, names in read_exemptions(path).items()
    }


def is_ported(test_id: str, names: Set[str], renames: Dict[str, List[str]]) -> bool:
    """Whether the crate whose test names are ``names`` ports ``test_id``."""
    if test_id in renames:
        return all(n in names for n in renames[test_id])
    name = test_id.rsplit("::", 1)[1]
    return name in names or name.removeprefix("test_") in names


def survey() -> Dict[str, Domain]:
    """Every domain's tests, what is ported and what is exempt."""
    exemptions = read_exemptions(EXEMPTIONS)
    renames = read_renames(RENAMES)
    domains: Dict[str, Domain] = {}
    for path in sorted(TESTS.rglob("test_*.py")):
        domain = domains.setdefault(domain_of(path), Domain(domain_of(path)))
        domain.tests.extend(python_tests(path))
    for domain in domains.values():
        names = rust_tests(V2 / f"rasl-{domain.name}")
        domain.ported = {t for t in domain.tests if is_ported(t, names, renames)}
        domain.exempt = {t: r for t, r in exemptions.items() if t in domain.tests}
    return domains


def main(argv: Optional[List[str]] = None) -> int:
    """Print the table, or one domain's missing tests; returns the exit code."""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--missing", metavar="DOMAIN", help="list this domain's tests not yet ported")
    parser.add_argument("--fail", action="store_true", help="exit 1 if any test is neither ported nor exempt")
    args = parser.parse_args(argv)
    domains = survey()
    order = [d for d in DOMAINS if d in domains] + sorted(set(domains) - set(DOMAINS))

    if args.missing:
        domain = domains.get(args.missing)
        if domain is None:
            print(f"no tests for domain {args.missing!r}; domains: {', '.join(order)}", file=sys.stderr)
            return 2
        for test_id in domain.missing:
            print(test_id)
        return 0

    print(f"{'domain':<10} {'crate':<14} {'python':>7} {'ported':>7} {'exempt':>7} {'missing':>8}")
    totals = [0, 0, 0, 0]
    for name in order:
        d = domains[name]
        row = [len(d.tests), len(d.ported), len(d.exempt), len(d.missing)]
        totals = [a + b for a, b in zip(totals, row)]
        print(f"{name:<10} {'rasl-' + name:<14} {row[0]:>7} {row[1]:>7} {row[2]:>7} {row[3]:>8}")
    print(f"{'total':<10} {'':<14} {totals[0]:>7} {totals[1]:>7} {totals[2]:>7} {totals[3]:>8}")
    return 1 if args.fail and totals[3] else 0


if __name__ == "__main__":
    raise SystemExit(main())
