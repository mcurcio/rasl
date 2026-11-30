"""Energy: how the change of a picture becomes a smoothed level and a scene-cut flag."""

from __future__ import annotations

import numpy as np
import pytest

from rasl.graph.node import TickContext
from rasl.nodes.effects.energy import EnergyNode
from rasl.signal import BoolPayload, Frame, MatrixPayload

DT = 0.25  # exact in binary, so summed times hit their marks


class _Driver:
    """Pulls one node on a clock that moves by ``dt``, stamping each new frame with it."""

    def __init__(self, dt: float = DT, **settings: object) -> None:
        self.node = EnergyNode(EnergyNode.Config(id="en", **settings))
        self.dt = dt
        self.t = 0.0
        self.pulls = 0

    async def pull(self, data: object | None) -> tuple[float, bool]:
        """One pull: a new frame of ``data`` (a value or an array), or none to re-read."""
        if self.pulls:
            self.t += self.dt
        if data is not None:
            arr = np.broadcast_to(np.asarray(data, dtype=np.float32), (4, 3)).copy()
            self.node.inputs.input._write(Frame(topic="t", timestamp=self.t, payload=MatrixPayload(arr)))
        await self.node.pull(
            TickContext(tick=self.pulls, t=self.t, dt=self.dt if self.pulls else 0.0, wall_time=self.t)
        )
        self.pulls += 1
        energy = self.node.outputs.energy._publish()
        cut = self.node.outputs.cut._publish()
        assert energy is not None and cut is not None and isinstance(cut.payload, BoolPayload)
        assert np.asarray(energy.payload).shape == (1, 1) and np.asarray(cut.payload).shape == (1, 1)
        return float(np.asarray(energy.payload).item()), bool(np.asarray(cut.payload).item())


@pytest.mark.asyncio
async def test_a_static_picture_decays_to_zero() -> None:
    d = _Driver(smoothing="500ms")
    await d.pull(0.0)
    await d.pull(0.5)  # a jump of 0.5, gain 4: target 1
    energies = [(await d.pull(0.5))[0] for _ in range(40)]
    assert energies[0] < 1.0
    assert all(b <= a for a, b in zip(energies, energies[1:]))
    assert energies[-1] < 1e-3


@pytest.mark.asyncio
async def test_a_steady_change_gives_a_steady_energy() -> None:
    d = _Driver(smoothing="0s", gain=2.0, cut_level=1.0)
    await d.pull(0.0)
    levels = [(await d.pull(0.1 * (-1) ** n))[0] for n in range(1, 8)]
    # Alternating by 0.1 then 0.2 apart: first diff 0.1 from 0, then 0.2 each
    np.testing.assert_allclose(levels[1:], 0.4, atol=1e-6)


@pytest.mark.asyncio
async def test_smoothing_moves_towards_the_target() -> None:
    d = _Driver(smoothing="1s", gain=4.0, cut_level=1.0)
    await d.pull(0.0)
    energy, _ = await d.pull(0.25)  # raw 0.25, target 1.0
    np.testing.assert_allclose(energy, 1.0 - np.exp(-DT / 1.0), atol=1e-6)


@pytest.mark.asyncio
async def test_a_hard_switch_fires_cut_for_the_hold_then_clears() -> None:
    d = _Driver(cut_level=0.25, cut_hold="500ms")
    assert (await d.pull(0.0))[1] is False
    assert (await d.pull(0.0))[1] is False
    assert (await d.pull(1.0))[1] is True  # the switch
    assert (await d.pull(1.0))[1] is True
    assert (await d.pull(1.0))[1] is False  # 0.5 s after the cut


@pytest.mark.asyncio
async def test_a_new_cut_restarts_the_hold() -> None:
    d = _Driver(cut_level=0.25, cut_hold="500ms")
    await d.pull(0.0)
    await d.pull(1.0)
    await d.pull(1.0)
    assert (await d.pull(0.0))[1] is True  # second cut
    assert (await d.pull(0.0))[1] is True
    assert (await d.pull(0.0))[1] is False


@pytest.mark.asyncio
async def test_a_shape_change_is_a_cut() -> None:
    d = _Driver(cut_hold="500ms")
    await d.pull(0.5)
    d.t += DT
    small = np.full((2, 3), 0.5, dtype=np.float32)
    d.node.inputs.input._write(Frame(topic="t", timestamp=d.t, payload=MatrixPayload(small)))
    await d.node.pull(TickContext(tick=1, t=d.t, dt=DT, wall_time=d.t))
    cut = d.node.outputs.cut._publish()
    assert cut is not None and bool(np.asarray(cut.payload).item()) is True


@pytest.mark.asyncio
async def test_re_reads_do_not_count() -> None:
    d = _Driver(dt=0.05, smoothing="0s", cut_level=1.0)
    await d.pull(0.0)
    energy, _ = await d.pull(0.1)  # raw 0.1, gain 4
    np.testing.assert_allclose(energy, 0.4, atol=1e-6)
    for _ in range(3):  # within the stale span the last value holds, no new change adds
        energy, _ = await d.pull(None)
        np.testing.assert_allclose(energy, 0.4, atol=1e-6)
    for _ in range(3):  # silent for over a quarter of a second: no longer changing
        energy, _ = await d.pull(None)
    assert energy == 0.0
    energy, cut = await d.pull(0.1)  # same values as the last frame: zero change
    assert energy == 0.0 and cut is False


@pytest.mark.asyncio
async def test_a_re_read_never_fires_a_cut() -> None:
    d = _Driver(cut_level=0.25, cut_hold="250ms")
    await d.pull(0.0)
    await d.pull(1.0)
    states = [(await d.pull(None))[1] for _ in range(4)]
    assert states == [False] * 4


@pytest.mark.asyncio
@pytest.mark.parametrize("dt", [0.05, 0.1])
async def test_smoothing_follows_dt_not_the_pull_rate(dt: float) -> None:
    d = _Driver(dt=dt, smoothing="1s", gain=1.0, cut_level=1.0)
    await d.pull(0.0)
    energy = 0.0
    for n in range(1, int(round(0.5 / dt)) + 1):
        energy, _ = await d.pull(0.2 * (n % 2))  # a steady raw change of 0.2
    # first diff is 0.2 too (0 -> 0.2), so every frame has raw 0.2
    np.testing.assert_allclose(energy, 0.2 * (1.0 - np.exp(-0.5)), atol=1e-4)


@pytest.mark.asyncio
async def test_update_config_keeps_state() -> None:
    d = _Driver(smoothing="1s", cut_hold="2s")
    await d.pull(0.0)
    energy_before, _ = await d.pull(1.0)
    d.node.update_config(EnergyNode.Config(id="en", smoothing="1s", cut_hold="2s", gain=8.0))
    energy, cut = await d.pull(1.0)
    assert cut is True  # the hold survived the reload
    assert 0.0 < energy < energy_before  # decays from where it was, not from zero


@pytest.mark.asyncio
async def test_a_cut_during_the_hold_restarts_it_counted_by_dt() -> None:
    d = _Driver(dt=0.125, cut_level=0.25, cut_hold="500ms")
    await d.pull(0.0)
    assert (await d.pull(1.0))[1] is True  # first cut, at 0.125 s
    await d.pull(1.0)
    assert (await d.pull(0.0))[1] is True  # second cut at 0.375 s, mid-hold: hold until 0.875 s
    states = [(await d.pull(0.0))[1] for _ in range(4)]  # 0.5, 0.625, 0.75, 0.875 s
    assert states == [True, True, True, False]


@pytest.mark.asyncio
async def test_a_source_that_refills_one_buffer_still_counts_its_changes() -> None:
    node = EnergyNode(EnergyNode.Config(id="en", smoothing="0s", gain=1.0, cut_level=0.5, cut_hold="0s"))
    buffer = np.zeros((4, 3), dtype=np.float32)
    seen = []
    for n in range(6):
        buffer[:] = float(n % 2)  # the producer refills its port buffer in place
        node.inputs.input._write(Frame(topic="t", timestamp=0.02 * n, payload=MatrixPayload(buffer)))
        await node.pull(TickContext(tick=n, t=0.02 * n, dt=0.02 if n else 0.0, wall_time=0.02 * n))
        energy, cut = node.outputs.energy._publish(), node.outputs.cut._publish()
        assert energy is not None and cut is not None
        seen.append((float(np.asarray(energy.payload).item()), bool(np.asarray(cut.payload).item())))
    assert seen == [(0.0, False)] + [(1.0, True)] * 5


@pytest.mark.asyncio
async def test_the_first_frame_has_no_change_and_energy_is_clipped_to_one() -> None:
    d = _Driver(smoothing="0s", gain=4.0, cut_level=1.0)
    assert (await d.pull(1.0))[0] == 0.0
    assert (await d.pull(0.0))[0] == 1.0  # raw 1 x gain 4, clipped


@pytest.mark.asyncio
async def test_a_change_exactly_at_cut_level_fires() -> None:
    d = _Driver(cut_level=0.25)
    await d.pull(0.0)
    assert (await d.pull(0.25))[1] is True  # 0.25 is exact in binary


@pytest.mark.asyncio
async def test_nan_values_are_left_out_of_the_change() -> None:
    d = _Driver(smoothing="0s", gain=1.0, cut_level=1.0)
    await d.pull(0.0)
    half = np.full((4, 3), 0.5, dtype=np.float32)
    half[0, 0] = np.nan
    energy, _ = await d.pull(half)
    np.testing.assert_allclose(energy, 0.5, atol=1e-6)
