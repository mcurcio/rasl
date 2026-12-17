"""Run numpy on its baseline float kernels, so goldens do not depend on the CPU.

numpy picks its float kernels by CPU (SVML on AVX-512, its own SIMD code elsewhere), and the
results change with them: a float32 ULP or so mostly, far more where a formula is
ill-conditioned (Okhsl's saturation of a dark blue moves by 0.04 between kernels). With every
dispatched feature disabled (``NPY_DISABLE_CPU_FEATURES``), numpy calls the C library's maths,
as the Rust port does. The approach is S3's (``v2/rasl-color/fixtures/gen.py``).

Matrix products (``data @ matrix`` in MatrixMultiply and the colour conversions) go to
OpenBLAS, which picks its own kernel by CPU: SkylakeX on AVX-512, Haswell on AVX2 (an AMD
EPYC CI runner), and they round differently. ``OPENBLAS_CORETYPE`` pins the plain SSE3 kernel
(``Prescott``: no FMA, runs on every x86_64), and ``OPENBLAS_NUM_THREADS=1`` the summation
order (bead rasl-p8f).
"""

from __future__ import annotations

import os
import subprocess
import sys

_FLAG = "RASL_PARITY_BASELINE"
BLAS = {"OPENBLAS_CORETYPE": "Prescott", "OPENBLAS_NUM_THREADS": "1"}
"""The OpenBLAS settings every golden is made with."""


def ensure_baseline(module: str) -> None:
    """Re-run ``python -m module`` with numpy's dispatched CPU features disabled, unless this
    process already runs that way. Call it first thing in ``main``, before numpy is imported
    for the work. Returns only in the baseline process."""
    if os.environ.get(_FLAG) == "1":
        return
    dispatched = subprocess.run(
        [
            sys.executable,
            "-c",
            "from numpy._core._multiarray_umath import __cpu_dispatch__ as d; print(' '.join(d))",
        ],
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()
    env = dict(os.environ, NPY_DISABLE_CPU_FEATURES=dispatched, PYTHONHASHSEED="0", **BLAS, **{_FLAG: "1"})
    sys.stdout.flush()
    os.execve(sys.executable, [sys.executable, "-m", module, *sys.argv[1:]], env)


def kernels() -> str:
    """``baseline`` when numpy in this process runs on its baseline kernels, else
    ``dispatched``: every feature numpy dispatches must be named in
    ``NPY_DISABLE_CPU_FEATURES``, the hash seed and OpenBLAS's kernel pinned."""
    from numpy._core._multiarray_umath import __cpu_dispatch__, __cpu_features__

    disabled = set(os.environ.get("NPY_DISABLE_CPU_FEATURES", "").replace(",", " ").split())
    pinned = os.environ.get("PYTHONHASHSEED") == "0" and all(os.environ.get(k) == v for k, v in BLAS.items())
    if not pinned or not set(__cpu_dispatch__) <= disabled:
        return "dispatched"
    return "dispatched" if any(__cpu_features__.get(f) for f in __cpu_dispatch__) else "baseline"
