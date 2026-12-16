"""Write the numpy RNG fixture that the Rust port's ``rasl-signal::rng`` is checked against.

rasl's random nodes (twinkle, seeded_random, random_map, allocate) draw from numpy's
``Generator`` on a ``PCG64`` bit generator seeded through ``SeedSequence``. The Rust port must
match those draws bit for bit, so this script records them, layer by layer, in one JSON file:

- ``seed_sequence``: for each seed, the entropy pool (``uint32[4]``) and
  ``generate_state(4, uint64)``, which is what ``PCG64(seed)`` turns into its state and increment;
  the PCG64 ``state`` and ``inc`` (128-bit, as decimal strings) right after seeding.
- ``scripts``: for each seed, a list of calls made in order on one ``Generator`` and what each
  returned. Calls share the generator, so the 32-bit draw buffer that ``random(dtype=float32)``
  and bounded ``integers`` keep between calls is exercised (an odd-length float32 draw leaves half
  a 64-bit word for the next call).

Arrays are ``{"dtype", "shape", "data"}`` with ``data`` the little-endian bytes in base64 (the
parity trace's encoding), so floats compare bit for bit. Run from the repository root::

    uv run python -m tools.parity.rng_fixture            # writes v2/parity/fixtures/rng.json
    uv run python -m tools.parity.rng_fixture --check    # exits 1 if the file is stale

The output depends only on numpy's version (recorded in the file), never on time or platform.
"""

from __future__ import annotations

import argparse
import base64
import json
import sys
from pathlib import Path
from typing import Any, Callable

import numpy as np
from numpy.typing import NDArray

OUT = Path("v2/parity/fixtures/rng.json")

# Seeds the shipped configs use (11337, 424242, 7), small edge cases, and seeds wide enough to
# need two, three and five 32-bit entropy words.
SEEDS: list[int] = [0, 1, 7, 42, 11337, 12345, 424242, 2**32 - 1, 2**32, 2**63 + 12345, 2**128 + 99]

# The primary seed gets 10,000 draws per method; the others get a shorter script.
PRIMARY = 42
LONG = 10_000
SHORT = 257


def _array(values: NDArray[Any]) -> dict[str, Any]:
    """Encode ``values`` as dtype, shape and base64 little-endian bytes."""
    arr = np.ascontiguousarray(values)
    le = arr.astype(arr.dtype.newbyteorder("<"), copy=False)
    return {
        "dtype": str(arr.dtype),
        "shape": list(arr.shape),
        "data": base64.b64encode(le.tobytes()).decode(),
    }


Step = tuple[str, dict[str, Any], Callable[[np.random.Generator], NDArray[Any]]]


def _steps(n: int) -> list[Step]:
    """The calls each script makes, in order: ``(method, args as recorded, the call)``.

    ``n`` is the draw count for the long calls. The order interleaves float32 draws of odd length
    with 64-bit calls so the 32-bit buffer carries over between calls.
    """
    # Population/size pairs for choice(replace=False): numpy shuffles a full permutation when
    # pop > 10000 and size > pop // 50, and uses Floyd's algorithm then a shuffle otherwise.
    choice_cases = [
        (1, 1),
        (5, 0),
        (5, 3),
        (10, 10),
        (50, 10),
        (300, 17),
        (300, 299),
        (20_000, 100),
        (20_000, 1_000),
    ]
    steps: list[Step] = [
        ("random_raw", {"size": n}, lambda g: g.bit_generator.random_raw(n)),
        ("random", {"size": n, "dtype": "float64"}, lambda g: g.random(n, dtype=np.float64)),
        ("random", {"size": n + 1, "dtype": "float32"}, lambda g: g.random(n + 1, dtype=np.float32)),
        ("random", {"size": 1, "dtype": "float64"}, lambda g: g.random(1, dtype=np.float64)),
        ("random", {"size": 3, "dtype": "float32"}, lambda g: g.random(3, dtype=np.float32)),
    ]
    for high in (1, 2, 7, 300, 1000, 2**31, 2**32, 2**32 + 1, 2**40, 2**62):
        steps.append(
            (
                "integers",
                {"low": 0, "high": str(high), "size": n, "endpoint": False, "dtype": "int64"},
                lambda g, high=high: g.integers(0, high, size=n, endpoint=False, dtype=np.int64),
            )
        )
    for size in (0, 1, 2, 5, 300, n):
        steps.append(("permutation", {"x": size}, lambda g, size=size: g.permutation(size)))
    steps.append(
        (
            "permutation",
            {"x": "arange(100, 400, dtype=intp)"},
            lambda g: g.permutation(np.arange(100, 400, dtype=np.intp)),
        )
    )
    for pop, k in choice_cases:
        steps.append(
            (
                "choice",
                {"a": f"arange({pop}, dtype=intp)", "size": k, "replace": False},
                lambda g, pop=pop, k=k: g.choice(np.arange(pop, dtype=np.intp), size=k, replace=False),
            )
        )
    steps.append(("random", {"size": 5, "dtype": "float32"}, lambda g: g.random(5, dtype=np.float32)))
    steps.append(("random_raw", {"size": 4}, lambda g: g.bit_generator.random_raw(4)))
    return steps


def _seed_sequence(seed: int) -> dict[str, Any]:
    """Record what ``SeedSequence(seed)`` and ``PCG64(seed)`` hold right after seeding."""
    ss = np.random.SeedSequence(seed)
    state = np.random.PCG64(seed).state["state"]
    return {
        "seed": str(seed),
        "pool": _array(ss.pool),
        "generate_state_u64x4": _array(ss.generate_state(4, np.uint64)),
        "pcg64_state": str(state["state"]),
        "pcg64_inc": str(state["inc"]),
    }


def _script(seed: int, constructor: str) -> dict[str, Any]:
    """Run the step list on one generator built by ``constructor`` and record each result.

    The primary seed's ``Generator(PCG64(seed))`` script makes the long draws; every other script
    makes the short ones.
    """
    n = LONG if seed == PRIMARY and constructor != "default_rng" else SHORT
    if constructor == "default_rng":
        gen = np.random.default_rng(seed)
    else:
        gen = np.random.Generator(np.random.PCG64(seed))
    calls = []
    for method, args, call in _steps(n):
        calls.append({"method": method, "args": args, "result": _array(np.asarray(call(gen)))})
    return {"seed": str(seed), "constructor": constructor, "calls": calls}


def build() -> dict[str, Any]:
    """Build the whole fixture document."""
    scripts = [_script(seed, "Generator(PCG64(seed))") for seed in SEEDS]
    # default_rng(seed) builds the same generator; its scripts prove that for the Rust port.
    scripts += [_script(seed, "default_rng") for seed in SEEDS]
    return {
        "about": "numpy RNG fixture for rasl-signal::rng; written by tools/parity/rng_fixture.py, do not edit",
        "numpy": np.__version__,
        "encoding": "arrays are {dtype, shape, data}: data is base64 of the little-endian bytes",
        "seed_sequence": [_seed_sequence(seed) for seed in SEEDS],
        "scripts": scripts,
    }


def render() -> str:
    """The fixture as the exact text written to disk."""
    return json.dumps(build(), indent=1, sort_keys=False) + "\n"


def main(argv: list[str] | None = None) -> int:
    """Write the fixture, or with ``--check`` compare it to the file on disk; returns the exit code."""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--check", action="store_true", help="fail if the committed fixture is stale")
    parser.add_argument("--out", type=Path, default=OUT)
    args = parser.parse_args(argv)
    text = render()
    if args.check:
        if not args.out.exists() or args.out.read_text() != text:
            print(f"{args.out} is stale: rerun python -m tools.parity.rng_fixture", file=sys.stderr)
            return 1
        return 0
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(text)
    print(f"wrote {args.out} ({len(text):,} bytes, numpy {np.__version__})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
