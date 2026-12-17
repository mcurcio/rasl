"""Exponential smoothing over time: the one formula for how far a filter moves in a step.

An exponential filter with time constant ``period`` moves a held value toward its target
by the share ``1 - exp(-dt / period)`` in a step of ``dt`` seconds, so after one period a
step is 63% taken up and after three 95%, whatever the step size: the result over a span
of time does not depend on how often the filter is stepped. An extra ``rate`` (per second)
adds to ``1 / period``, which makes the filter follow faster.

Every node that smooths over time (``Smooth``, ``Energy``) takes its share from here.

Example:
    >>> round(share(0.5, 0.5), 3)
    0.632
    >>> share(0.1, 0.0)
    1.0
"""

from __future__ import annotations

import math
from typing import overload

import numpy as np
from numpy.typing import NDArray


@overload
def share(dt: float, period: float, rate: float = 0.0) -> float: ...


@overload
def share(dt: float, period: float, rate: NDArray[np.float32]) -> NDArray[np.float32]: ...


def share(
    dt: float, period: float, rate: float | NDArray[np.float32] = 0.0
) -> float | NDArray[np.float32]:
    """The share of the way to its target a filter moves in a step: ``1 - exp(-dt * (1 / period + rate))``.

    Args:
        dt: The step, in seconds. 0 or less gives 0 (no time, no move), whatever ``rate``.
        period: The time constant, in seconds. 0 or less turns smoothing off: the share is
            1 (the target is taken at once), whatever ``rate``.
        rate: Extra follow rate per second, added to ``1 / period``: one number, or an
            array (one rate per value; the result has its shape, float32). A NaN or
            negative rate reads as 0.

    Returns:
        A share in 0..1: a float for a number ``rate``, else a float32 array of ``rate``'s shape.
    """
    if period <= 0.0:
        return np.ones(np.shape(rate), dtype=np.float32) if isinstance(rate, np.ndarray) else 1.0
    if dt <= 0.0:
        return np.zeros(np.shape(rate), dtype=np.float32) if isinstance(rate, np.ndarray) else 0.0
    if isinstance(rate, np.ndarray):
        extra = np.asarray(rate, dtype=np.float64)
        extra = np.where(extra > 0.0, extra, 0.0)  # NaN and negative read as 0
        return (-np.expm1(-dt * (1.0 / period + extra))).astype(np.float32)
    extra_rate = float(rate) if rate > 0.0 else 0.0  # NaN and negative read as 0
    return -math.expm1(-dt * (1.0 / period + extra_rate))
