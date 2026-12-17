"""Write rasl-color's parity fixtures from the Python runtime: the yardstick for `tests/parity.rs`.

Run from the repository root (it imports `rasl`):

    uv run python v2/rasl-color/fixtures/gen.py            # writes v2/rasl-color/fixtures/color.json
    uv run python v2/rasl-color/fixtures/gen.py --matrices # prints colour-science's XYZ matrices

For every model, a grid of inputs (inside and just outside its range) plus seeded random ones,
and Python's ``convert`` of them to every other model; then ``srgb_decode``/``srgb_encode`` of
float64 values, and ``peak_light``/``scale_light`` for each model. Float32 arrays are written as
base64 of their little-endian bytes, float64 the same with 8 bytes a value.

numpy picks its float kernels by CPU (SVML on AVX-512, its own SIMD code elsewhere), and the
Python results change with them: a few float32 ULP mostly, far more where a formula is
ill-conditioned (Okhsl's saturation of a dark blue moves by 0.04 between kernels). So this
script runs numpy on its baseline kernels only (``NPY_DISABLE_CPU_FEATURES`` set to every
dispatched feature, re-running itself), which call the C library's maths as Rust does.
"""

from __future__ import annotations

import os
import subprocess
import sys

if __name__ == "__main__" and "RASL_FIXTURE_BASELINE" not in os.environ:
    dispatched = subprocess.run(
        [sys.executable, "-c", "from numpy._core._multiarray_umath import __cpu_dispatch__ as d; print(' '.join(d))"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()
    env = dict(os.environ, NPY_DISABLE_CPU_FEATURES=dispatched, RASL_FIXTURE_BASELINE="1")
    os.execve(sys.executable, [sys.executable, *sys.argv], env)

import argparse  # noqa: E402
import base64  # noqa: E402
import itertools  # noqa: E402
import json  # noqa: E402
import platform  # noqa: E402
import warnings  # noqa: E402
from pathlib import Path  # noqa: E402

import numpy as np  # noqa: E402

warnings.filterwarnings("ignore")

from rasl.color import convert, peak_light, scale_light, srgb_decode, srgb_encode  # noqa: E402
from rasl.color.models import MODEL_COLUMNS, MODELS  # noqa: E402
from rasl.signal import get_payload_type  # noqa: E402

OUT = Path(__file__).with_name("color.json")
SEED = 20261216


def b64(values: np.ndarray, dtype: type) -> str:
    return base64.b64encode(np.ascontiguousarray(values, dtype=np.dtype(dtype).newbyteorder("<")).tobytes()).decode()


def grid(*axes: list[float]) -> np.ndarray:
    return np.array(list(itertools.product(*axes)), dtype=np.float32)


UNIT = [-0.05, 0.0, 0.2, 0.5, 0.8, 1.0, 1.05]
SIGNED = [-0.4, -0.15, -0.02, 0.0, 0.02, 0.15, 0.4]
CHROMA = [-0.02, 0.0, 0.03, 0.1, 0.2, 0.35, 0.5]


def inputs(model: str, rng: np.random.Generator) -> np.ndarray:
    """A grid over the model's components plus seeded random rows."""
    n = len(MODEL_COLUMNS[model])
    if model == "oklab":
        rows = grid(UNIT, SIGNED, SIGNED)
        rand = np.column_stack([rng.uniform(0, 1, 128), rng.uniform(-0.4, 0.4, (128, 2))])
    elif model == "oklch":
        rows = grid(UNIT, CHROMA, UNIT)
        rand = np.column_stack([rng.uniform(0, 1, 128), rng.uniform(0, 0.4, 128), rng.uniform(0, 1, 128)])
    elif n == 4:
        coarse = [-0.05, 0.0, 0.5, 1.0, 1.05]
        rows = grid(coarse, coarse, coarse, coarse)
        rand = rng.uniform(0, 1, (128, 4))
    else:
        rows = grid(UNIT, UNIT, UNIT)
        rand = rng.uniform(0, 1, (128, 3))
    return np.concatenate([rows, rand.astype(np.float32)]).astype(np.float32)


def matrices() -> None:
    import colour
    import colour.models.rgb.rgb_colourspace as rc
    from colour.models import oklab

    seen: list[np.ndarray] = []
    original = rc.vecmul

    def spy(m, v):  # type: ignore[no-untyped-def]
        seen.append(np.asarray(m, dtype=np.float64))
        return original(m, v)

    rc.vecmul = spy
    x = np.array([[0.3, 0.4, 0.5]])
    for name, call in [
        ("sRGB_to_XYZ", lambda: colour.sRGB_to_XYZ(x)),
        ("XYZ_to_sRGB", lambda: colour.XYZ_to_sRGB(x)),
        ("RGB_to_XYZ sRGB", lambda: colour.RGB_to_XYZ(x, "sRGB")),
        ("XYZ_to_RGB sRGB", lambda: colour.XYZ_to_RGB(x, "sRGB")),
    ]:
        seen.clear()
        call()
        print(name, [m.tolist() for m in seen])
    for name in ["MATRIX_1_XYZ_TO_LMS", "MATRIX_1_LMS_TO_XYZ", "MATRIX_2_LMS_TO_LAB", "MATRIX_2_LAB_TO_LMS"]:
        print(name, getattr(oklab, name).tolist())


def pictures(rng: np.random.Generator) -> list[tuple[str, np.ndarray]]:
    """Pictures for the hue table: every reading path (sRGB, a light model, a converted model, OKLab
    out of gamut, faults: NaN, inf, a huge chroma) and noisy stills."""
    k = np.linspace(0.0, 1.0, 144)
    h = np.radians(20.0 + 70.0 * k)
    sunset_lab = np.column_stack([0.55 + 0.3 * k, (0.17 - 0.03 * k) * np.cos(h), (0.17 - 0.03 * k) * np.sin(h)])
    sunset = np.clip(convert(sunset_lab.astype(np.float32), "oklab", "srgb"), 0.0, 1.0)
    mix = np.repeat(
        np.array([[1, 0, 0], [0, 0, 1], [0.5, 0.5, 0.5], [0, 0, 0], [0.6, 0.45, 0.4], [0, 0, 0.08], [0.02, 0.03, 0.02]], np.float32),
        [20, 15, 30, 18, 25, 20, 16],
        axis=0,
    )
    noisy = [np.clip(sunset + rng.normal(0.0, 2 / 255, sunset.shape), 0.0, 1.0).astype(np.float32) for _ in range(3)]
    faults = np.array([[0.2, np.nan, 1.5], [-0.1, 0.5, 0.25], [np.inf, 0.2, 0.1], [0.3, 0.2, -np.inf]], np.float32)
    oklab = np.column_stack([rng.uniform(0, 1, 144), rng.uniform(-0.45, 0.45, (144, 2))]).astype(np.float32)
    oklab[:4] = [[0.6, -0.3, 0.05], [0.6, 1e30, 0.0], [0.6, np.inf, 0.0], [0.6, -np.inf, 1e30]]
    oklch = np.column_stack([rng.uniform(0, 1, 144), rng.uniform(0, 0.3, 144), rng.uniform(0, 1, 144)]).astype(np.float32)
    oklch[:2] = [[0.6, 1e30, 0.25], [0.6, np.inf, 0.25]]
    grey_noise = np.clip(0.5 + rng.normal(0.0, 2 / 255, (576, 3)), 0, 1).astype(np.float32)
    return [
        ("srgb", sunset.astype(np.float32)),
        ("srgb", mix),
        ("srgb", rng.random((144, 3)).astype(np.float32)),
        ("srgb", (rng.random((144, 3)) * 0.3).astype(np.float32)),
        *[("srgb", n) for n in noisy],
        ("srgb", faults),
        ("srgb", grey_noise),
        ("oklab", oklab),
        ("oklch", oklch),
        ("linear", rng.random((144, 3)).astype(np.float32)),
        ("rec709_rgb_prime", rng.random((144, 3)).astype(np.float32)),
        ("hsl", rng.random((144, 3)).astype(np.float32)),
        ("hsbk", rng.random((144, 4)).astype(np.float32)),
    ]


def hue_tables(rng: np.random.Generator) -> dict[str, object]:
    """Each picture's cells, its tables at two ``min_saturation``s and their readings; the distance
    of every pair of tables; ``slot_colors`` of sums of their rows."""
    from rasl.color import hue_table as ht
    from rasl.color.base import ColorPayload
    from rasl.signal.bins import SlotKind

    out: dict[str, object] = {"pictures": [], "distances": None}
    tables = []
    readings = ("lit", "dark", "neutral", "coloured", "brightness", "dark_depth", "saturation")
    for model, rows in pictures(rng):
        cells = ht.read_cells(ColorPayload(rows, model=model))
        entry: dict[str, object] = {
            "model": model,
            "rows": b64(rows, np.float32),
            "lab": b64(cells.lab, np.float64),
            "peak": b64(cells.peak, np.float64),
            "tables": [],
        }
        for min_saturation in (0.07, 0.02):
            table = ht.measure(cells, min_saturation)
            tables.append(table)
            entry["tables"].append(  # type: ignore[union-attr]
                {
                    "min_saturation": min_saturation,
                    "data": b64(table.data, np.float32),
                    "coloured_cells": b64(ht.is_coloured(cells, min_saturation).astype(np.float64), np.float64),
                    "readings": {name: getattr(ht, name)(table) for name in readings},
                    "hues": b64(ht.hues(table), np.float64),
                }
            )
        out["pictures"].append(entry)  # type: ignore[union-attr]
    out["distances"] = b64(np.array([[ht.distance(x, y) for y in tables] for x in tables]), np.float64)
    sums, kinds = [], []
    for table in tables[:8]:
        values = table.data.astype(np.float64)
        for rows, kind in (
            (slice(0, 180), SlotKind.RANGE),
            (slice(150, 360), SlotKind.RANGE),
            (slice(360, 361), SlotKind.EXTRA),
            (slice(361, 362), SlotKind.EXTRA),
            (slice(0, 0), SlotKind.EMPTY),
        ):
            sums.append(values[rows].sum(axis=0))
            kinds.append(int(kind))
    sums_array = np.array(sums)
    out["slot_sums"] = b64(sums_array, np.float64)
    out["slot_kinds"] = kinds
    out["slot_colors"] = b64(ht.slot_colors(sums_array, [SlotKind(k) for k in kinds]), np.float64)
    return out


# The parity reference until cutover (owner, 2026-12-17; rasl-c3m): Python on this machine and C
# library, with numpy's baseline kernels only. tests/parity.rs checks fixtures name it.
REFERENCE_MACHINE = "x86_64"
REFERENCE_LIBC = "glibc 2.39"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--matrices", action="store_true", help="print colour-science's matrices instead")
    parser.add_argument(
        "--any-host",
        action="store_true",
        help=f"write fixtures on a host other than the reference ({REFERENCE_MACHINE}, {REFERENCE_LIBC})",
    )
    args = parser.parse_args()
    host = (platform.machine(), " ".join(platform.libc_ver()))
    if not args.matrices and not args.any_host and host != (REFERENCE_MACHINE, REFERENCE_LIBC):
        sys.exit(
            f"fixtures are written on {REFERENCE_MACHINE} with {REFERENCE_LIBC}, the parity reference "
            f"(owner, 2026-12-17; rasl-c3m); this host is {host[0]} with {host[1] or 'no glibc'}. "
            "Another C library or CPU moves Python's numbers. Pass --any-host to write them anyway."
        )
    if args.matrices:
        matrices()
        return

    import colour

    rng = np.random.default_rng(SEED)
    models = sorted(MODELS)
    data: dict[str, object] = {
        "generator": "v2/rasl-color/fixtures/gen.py",
        "numpy": np.__version__,
        "colour": colour.__version__,
        "machine": platform.machine(),
        # numpy's baseline loops call the C library's float functions: its version moves results
        "libc": " ".join(platform.libc_ver()),
        "numpy_disabled_cpu_features": os.environ.get("NPY_DISABLE_CPU_FEATURES", ""),
        "inputs": {},
        "convert": {},
    }
    ins: dict[str, np.ndarray] = {m: inputs(m, rng) for m in models}
    for m in models:
        data["inputs"][m] = {"rows": int(ins[m].shape[0]), "data": b64(ins[m], np.float32)}  # type: ignore[index]
    for src, dst in itertools.permutations(models, 2):
        out = convert(ins[src], src, dst)
        assert out.dtype == np.float32 and out.shape == (ins[src].shape[0], len(MODEL_COLUMNS[dst]))
        data["convert"][f"{src}>{dst}"] = b64(out, np.float32)  # type: ignore[index]

    values = np.concatenate([np.linspace(-0.3, 1.5, 181), rng.uniform(0, 1, 200), [0.04045, 0.0031308]])
    data["srgb"] = {
        "values": b64(values, np.float64),
        "decode": b64(srgb_decode(values), np.float64),
        "encode": b64(srgb_encode(values), np.float64),
    }

    light: dict[str, object] = {}
    factors = rng.uniform(0, 1.5, 512)
    for m in models:
        cls = get_payload_type(f"color:{m}")
        rows = convert(rng.uniform(0, 1, (512, 3)).astype(np.float32), "srgb", m)
        entry = {"rows": b64(rows, np.float32), "peak": b64(peak_light(cls(rows)), np.float64)}
        if m in {"srgb", "linear", "rec709_rgb_prime", "oklab", "oklch"}:
            entry["factors"] = b64(factors, np.float64)
            entry["scaled"] = b64(scale_light(cls(rows), factors), np.float32)
        light[m] = entry
    data["light"] = light
    data["hue_table"] = hue_tables(rng)

    OUT.write_text(json.dumps(data, indent=1, sort_keys=True) + "\n")
    print(f"wrote {OUT} ({OUT.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
