"""List the Python tests that have no Rust test of the same name yet (shared contract 4).

Each stream ports its domain's pytest functions to Rust tests with the same names, so test
coverage is a diff, not a judgment. A Python test ``tests/<domain>/.../test_file.py::test_x``
(or ``::TestClass::test_x``) counts as ported when the domain's crate (``v2/rasl-<domain>``)
has a function ``test_x``, or ``x`` without the prefix, marked as a test anywhere in its ``src/``
or ``tests/``. A test marked ``#[ignore]`` does not count.

A bare-name match is ambiguous when two Python tests of one domain share the name (in two
classes, say): neither counts until ``v2/parity/test-renames.txt`` names its Rust test.

A Python test ported under other names (split in two, say), or in another crate, is listed in
``v2/parity/test-renames.txt`` as ``<pytest id>  <rust name>[, <rust name> ...]``, and counts
when every one of those names is a test; a name written ``rasl-<crate>::<name>`` is looked up in
that crate instead of the domain's, and a name may carry its inline module path
(``duration::test_x``).

A stream may keep its lines in ``v2/parity/test-map/<stream>.renames.txt`` and
``<stream>.exemptions.txt`` instead, so they are reviewed in its own pull request.

``v2/parity/test-exemptions.txt`` lists ``<pytest id>  <reason>`` (a ``#`` line is a comment):

* a reason ``deferred rasl-<crate>: ...`` moves the test to that crate. It counts as ported
  once that crate has a test of the same name (or the renames file's names); until then it is
  *deferred*, reported in its own column and failing ``--fail`` like a missing test.
* any other reason exempts a test that cannot apply in Rust.

Run from the repository root::

    uv run python -m tools.parity.coverage                 # a table per domain
    uv run python -m tools.parity.coverage --missing color # the color tests not ported yet
    uv run python -m tools.parity.coverage --fail          # exit 1 if any test is missing
"""

from __future__ import annotations

import argparse
import ast
import bisect
import re
import sys
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable, Dict, Iterable, List, Optional, Set, Tuple

TESTS = Path("tests")
V2 = Path("v2")
EXEMPTIONS = V2 / "parity" / "test-exemptions.txt"
RENAMES = V2 / "parity" / "test-renames.txt"
PER_STREAM = V2 / "parity" / "test-map"
"""Per-stream files, ``<stream>.exemptions.txt`` and ``<stream>.renames.txt``, read with the two
shared ones, so a stream's lines land, and are reviewed, in its own pull request."""

DOMAINS = ("units", "signal", "color", "graph", "nodes", "devices", "runtime", "config", "app")
"""The Python packages in import order, each ported by the crate ``rasl-<domain>``."""

_ATTRS = r"((?:(?:#\[[^\]]*\]|//[^\n]*)\s*)*)"
_RUST_TEST = re.compile(
    _ATTRS
    + r"#\[\s*(?:[\w:]*::)?(?:test|rstest)\b[^\]]*\]\s*"
    + _ATTRS
    + r"(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+(\w+)\s*[<(]"
)
"""A test function: the attributes and comments before and after its ``#[test]`` (or
``#[tokio::test]``, ``#[rstest]``, ...), then ``fn name(``."""
_BLOCK_COMMENT = re.compile(r"/\*.*?\*/", re.S)
_BRACES = re.compile(r"\bmod\s+(\w+)\s*(?=\{)|[{}]|//[^\n]*")
_IGNORE = re.compile(r"#\[\s*(?:ignore\b|cfg_attr\s*\([^\]]*\bignore\b)")
_DEFERRED = re.compile(r"deferred\s+(rasl-[a-z]+)\b")


@dataclass
class Domain:
    """The Python tests of one domain and which of them are ported."""

    name: str
    tests: List[str] = field(default_factory=list)
    ported: Set[str] = field(default_factory=set)
    exempt: Dict[str, str] = field(default_factory=dict)
    deferred: Dict[str, str] = field(default_factory=dict)
    """Pytest id -> the crate it moved to, for moved tests that crate does not have yet."""
    ambiguous: Set[str] = field(default_factory=set)
    """Pytest ids whose bare name another test of the domain shares, with no renames line."""

    @property
    def missing(self) -> List[str]:
        """Pytest ids neither ported, exempt nor deferred, in file order."""
        done = self.ported | set(self.exempt) | set(self.deferred)
        return [t for t in self.tests if t not in done]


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


def _modules(text: str) -> List[Tuple[int, str]]:
    """``(offset, inline module path)`` at each brace of a Rust file, so the module enclosing an
    offset is the path at the last brace before it. Approximate: braces in strings count."""
    out: List[Tuple[int, str]] = [(0, "")]
    stack: List[Optional[str]] = []
    pending: Optional[str] = None
    for m in _BRACES.finditer(text):
        if m.group(1):
            pending = m.group(1)
            continue
        if m.group(0) == "{":
            stack.append(pending)
        elif stack:
            stack.pop()
        pending = None
        out.append((m.end(), "::".join(n for n in stack if n)))
    return out


def rust_tests(crate: Path) -> Set[str]:
    """Names of every test function in a crate's ``src/`` and ``tests/``, except ``#[ignore]``d
    ones: each bare, and also as ``module::name`` inside inline modules."""
    names: Set[str] = set()
    for sub in ("src", "tests"):
        for rs in (crate / sub).rglob("*.rs") if (crate / sub).is_dir() else ():
            # Blank block comments, keeping offsets and newlines, so a commented-out test is not one.
            text = _BLOCK_COMMENT.sub(lambda c: re.sub(r"[^\n]", " ", c.group(0)), rs.read_text())
            mods = _modules(text)
            starts = [o for o, _ in mods]
            for m in _RUST_TEST.finditer(text):
                if _IGNORE.search(m.group(1)) or _IGNORE.search(m.group(2)):
                    continue
                name = m.group(3)
                names.add(name)
                module = mods[bisect.bisect_right(starts, m.start()) - 1][1]
                if module:
                    names.add(f"{module}::{name}")
    return names


def _with_streams(path: Path, suffix: str) -> List[Path]:
    """``path`` and every per-stream file ending in ``suffix``."""
    return [path, *sorted(PER_STREAM.glob(f"*{suffix}"))] if PER_STREAM.is_dir() else [path]


def read_exemptions(path: Path, suffix: str = ".exemptions.txt") -> Dict[str, str]:
    """``pytest id -> reason`` from a file and the per-stream files ending in ``suffix``; a test
    listed twice is an error."""
    out: Dict[str, str] = {}
    for one in _with_streams(path, suffix):
        if not one.exists():
            continue
        for line in one.read_text().splitlines():
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            test_id, _, reason = line.partition(" ")
            if test_id in out:
                raise SystemExit(f"{one}: {test_id} is listed twice")
            out[test_id] = reason.strip() or "(no reason given)"
    return out


def read_renames(path: Path) -> Dict[str, List[str]]:
    """``pytest id -> the Rust test names it was ported as`` from the renames file."""
    return {
        t: [n.strip() for n in names.split(",") if n.strip()]
        for t, names in read_exemptions(path, ".renames.txt").items()
    }


Names = Callable[[str], Set[str]]
"""Test names of a crate (``rasl-<x>``), read once per crate."""


def is_ported(test_id: str, crate: str, names: Names, renames: Dict[str, List[str]]) -> bool:
    """Whether ``crate`` ports ``test_id`` by name, or the renames file's names exist."""
    if test_id in renames:
        found = []
        for name in renames[test_id]:
            head, _, rest = name.partition("::")
            where, name = (head, rest) if head.startswith("rasl-") else (crate, name)
            found.append(name in names(where))
        return all(found)
    name = test_id.rsplit("::", 1)[1]
    have = names(crate)
    return name in have or name.removeprefix("test_") in have


def survey() -> Dict[str, Domain]:
    """Every domain's tests, what is ported, exempt, deferred or ambiguous."""
    exemptions = read_exemptions(EXEMPTIONS)
    renames = read_renames(RENAMES)
    cache: Dict[str, Set[str]] = {}

    def names(crate: str) -> Set[str]:
        if crate not in cache:
            cache[crate] = rust_tests(V2 / crate)
        return cache[crate]

    domains: Dict[str, Domain] = {}
    for path in sorted(TESTS.rglob("test_*.py")):
        domain = domains.setdefault(domain_of(path), Domain(domain_of(path)))
        domain.tests.extend(python_tests(path))
    for domain in domains.values():
        bare = Counter(t.rsplit("::", 1)[1] for t in domain.tests)
        for test_id in domain.tests:
            reason = exemptions.get(test_id)
            moved = _DEFERRED.match(reason) if reason else None
            crate = moved.group(1) if moved else f"rasl-{domain.name}"
            if test_id not in renames and bare[test_id.rsplit("::", 1)[1]] > 1:
                domain.ambiguous.add(test_id)
                if moved:
                    domain.deferred[test_id] = crate
                elif reason:
                    domain.exempt[test_id] = reason
            elif is_ported(test_id, crate, names, renames):
                domain.ported.add(test_id)
            elif moved:
                domain.deferred[test_id] = crate
            elif reason:
                domain.exempt[test_id] = reason
    return domains


def main(argv: Optional[List[str]] = None) -> int:
    """Print the table, or one domain's missing tests; returns the exit code."""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--missing", metavar="DOMAIN", help="list this domain's tests not yet ported")
    parser.add_argument("--fail", action="store_true", help="exit 1 if any test is missing or deferred")
    args = parser.parse_args(argv)
    domains = survey()
    order = [d for d in DOMAINS if d in domains] + sorted(set(domains) - set(DOMAINS))

    if args.missing:
        domain = domains.get(args.missing)
        if domain is None:
            print(f"no tests for domain {args.missing!r}; domains: {', '.join(order)}", file=sys.stderr)
            return 2
        for test_id in domain.missing:
            note = "  (ambiguous name: add a renames line)" if test_id in domain.ambiguous else ""
            print(f"{test_id}{note}")
        for test_id, crate in domain.deferred.items():
            print(f"{test_id}  (deferred to {crate})")
        return 0

    heads = ("python", "ported", "exempt", "deferred", "missing")
    print(f"{'domain':<10} {'crate':<14} " + " ".join(f"{h:>8}" for h in heads))
    totals = [0] * len(heads)
    for name in order:
        d = domains[name]
        row = [len(d.tests), len(d.ported), len(d.exempt), len(d.deferred), len(d.missing)]
        totals = [a + b for a, b in zip(totals, row)]
        print(f"{name:<10} {'rasl-' + name:<14} " + " ".join(f"{n:>8}" for n in row))
    print(f"{'total':<10} {'':<14} " + " ".join(f"{n:>8}" for n in totals))
    ambiguous = sum(len(set(d.missing) & d.ambiguous) for d in domains.values())
    if ambiguous:
        print(f"{ambiguous} missing tests share a name with another test of their domain: see --missing")
    return 1 if args.fail and (totals[3] or totals[4]) else 0


if __name__ == "__main__":
    raise SystemExit(main())
