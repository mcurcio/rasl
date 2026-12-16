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


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--matrices", action="store_true", help="print colour-science's matrices instead")
    args = parser.parse_args()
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

    OUT.write_text(json.dumps(data, indent=1, sort_keys=True) + "\n")
    print(f"wrote {OUT} ({OUT.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
