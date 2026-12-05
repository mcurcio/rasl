"""share: the one exponential share every smoothing node takes."""

from __future__ import annotations

import math

import numpy as np
import pytest

from rasl.signal import share


def test_one_period_moves_a_step_by_one_minus_one_over_e() -> None:
    assert share(0.5, 0.5) == pytest.approx(1.0 - math.exp(-1.0))


@pytest.mark.parametrize("period", [0.0, -1.0])
def test_a_period_of_zero_or_less_takes_the_target_at_once(period: float) -> None:
    assert share(0.1, period) == 1.0
    assert share(0.0, period) == 1.0  # the period rule wins over dt <= 0
    assert share(0.1, period, 5.0) == 1.0


@pytest.mark.parametrize("dt", [0.0, -1.0])
def test_no_time_moves_nothing(dt: float) -> None:
    assert share(dt, 0.2) == 0.0
    assert share(dt, 0.2, 10.0) == 0.0


def test_a_rate_adds_to_one_over_the_period() -> None:
    dt, period, rate = 0.02, 1.0, 40.0
    assert share(dt, period, rate) == pytest.approx(1.0 - math.exp(-dt * (1.0 / period + rate)))


@pytest.mark.parametrize("rate", [math.nan, -3.0])
def test_a_nan_or_negative_rate_reads_as_zero(rate: float) -> None:
    assert share(0.05, 0.1, rate) == share(0.05, 0.1)


def test_an_array_rate_gives_a_float32_array_of_its_shape() -> None:
    rate = np.array([[0.0, 2.0], [np.nan, -1.0], [10.0, 0.5]], dtype=np.float32)
    out = share(0.1, 0.5, rate)
    assert isinstance(out, np.ndarray)
    assert out.dtype == np.float32 and out.shape == (3, 2)
    for got, r in zip(out.ravel(), rate.ravel()):
        r = float(r) if r > 0.0 else 0.0
        assert got == pytest.approx(1.0 - math.exp(-0.1 * (1.0 / 0.5 + r)), rel=1e-6)


def test_an_array_rate_follows_the_period_and_dt_rules() -> None:
    rate = np.ones((2, 1), dtype=np.float32)
    np.testing.assert_array_equal(share(0.1, 0.0, rate), np.ones((2, 1), dtype=np.float32))
    np.testing.assert_array_equal(share(0.0, 0.3, rate), np.zeros((2, 1), dtype=np.float32))
    assert share(0.0, 0.3, rate).dtype == np.float32
