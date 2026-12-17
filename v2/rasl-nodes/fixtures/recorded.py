"""Print the values that rasl-nodes' tests record from the Python nodes.

The effect-node tests that say "recorded from the Python node" hold constants this script
prints; rerun it after a change to one of those nodes and paste the new values in:

    uv run python v2/rasl-nodes/fixtures/recorded.py

Run it from the repository root so it uses the numpy that ``uv.lock`` pins. Bands converts
colours through numpy's float32 ``cbrt``, which some CPU kernels compute differently: if its
values move on another machine, set ``NPY_DISABLE_CPU_FEATURES`` as
``v2/rasl-color/fixtures/gen.py`` describes.
"""

from __future__ import annotations

import asyncio

import numpy as np

from rasl.color import RgbColorPayload
from rasl.graph.node import TickContext
from rasl.nodes.effects.allocate import AllocateNode
from rasl.nodes.effects.bands import BandsNode
from rasl.nodes.effects.random_map import RandomMapNode
from rasl.nodes.effects.seeded_random import SeededRandomNode
from rasl.nodes.effects.twinkle import TwinkleEffectNode
from rasl.signal import Frame, MatrixPayload


def _tick(n: int, t: float, dt: float) -> TickContext:
    return TickContext(tick=n, t=t, dt=dt, wall_time=t)


def _frame(payload: object, t: float = 0.0) -> Frame:
    return Frame(topic="t", timestamp=t, payload=payload)


def _out(node: object) -> np.ndarray:
    out = node.outputs.out._publish()  # type: ignore[attr-defined]
    assert out is not None
    return np.asarray(out.payload.data)


def _hex(values: np.ndarray) -> str:
    return ", ".join(f"0x{int(b):x}" for b in np.asarray(values, np.float32).view(np.uint32))


async def seeded_random() -> None:
    """seeded_random.rs, matches_numpy_bit_for_bit: float32 bits, seed 12345, 6 channels."""
    for settings in (
        {"output_type": "phase"},
        {"output_type": "uniform", "min_value": 0.2, "max_value": 0.8},
        {"output_type": "speed"},
        {"output_type": "binary", "density": 0.3},
    ):
        node = SeededRandomNode(SeededRandomNode.Config(id="r", seed=12345, output_channels=6, **settings))
        await node.pull(_tick(0, 0.0, 0.0))
        print(f"  {settings}: [{_hex(_out(node).reshape(-1))}]")


async def twinkle() -> None:
    """twinkle.rs, test_per_pixel_values_and_output_match_numpy: seed 7, three pixels, t = 0.37 s."""
    picture = np.array([[0.8, 0.2, 0.1], [0.1, 0.6, 0.3], [0.2, 0.3, 0.9]], np.float32)
    for mode in ("brightness", "whiteness"):
        node = TwinkleEffectNode(
            TwinkleEffectNode.Config(id="t", seed=7, frequency_hz=1, min_speed=1, max_speed=3, mode=mode)
        )
        node.inputs.input._write(_frame(RgbColorPayload(picture)))
        await node.pull(_tick(0, 0.37, 0.0))
        if mode == "brightness":
            print(f"  phase offsets: {node._phase_offsets.tolist()}")
            print(f"  speed multipliers: {node._speed_multipliers.tolist()}")
        print(f"  {mode} out: {_out(node).reshape(-1).tolist()}")


async def bands() -> None:
    """bands.rs, test_bands_matches_numpy: 37 lights, repeat 2, blend 0.3, drift 3, third pull."""
    node = BandsNode(BandsNode.Config(id="b", count=37, repeat=2, blend=0.3, drift=3.0))
    colors = np.array([[1.0, 0.1, 0.1], [0.1, 1.0, 0.1], [0.1, 0.1, 1.0]], np.float32)
    node.inputs.colors._write(_frame(RgbColorPayload(colors)))
    node.inputs.shares._write(_frame(MatrixPayload(np.array([[3.0], [2.0], [1.0]], np.float32))))
    t = 0.0
    for n in range(3):
        t += 0.025
        await node.pull(_tick(n, t, 0.025))
        out = node.outputs.out._publish()
    assert out is not None
    print(f"  OKLab out: {np.asarray(out.payload.data, np.float32).reshape(-1).tolist()}")


async def allocate() -> None:
    """allocate.rs, matches_numpy_draw_for_draw: count 20, seed 1, three pulls; the row of each light."""
    node = AllocateNode(AllocateNode.Config(id="l", count=20, seed=1))
    for n, shares in enumerate(([0.3, 0.1, 0.6], [0.5, 0.2, 0.3], [0.1, 0.0, 0.4, 0.5])):
        # each colour row holds its own index, so the output names the row each light took
        rows = np.arange(len(shares), dtype=np.float32).reshape(-1, 1)
        node.inputs.colors._write(_frame(MatrixPayload(rows), n))
        node.inputs.shares._write(_frame(MatrixPayload(np.array(shares, np.float32).reshape(-1, 1)), n))
        await node.pull(_tick(n, 0.0, 0.0))
        print(f"  pull {n}: {_out(node)[:, 0].astype(int).tolist()}")


async def random_map() -> None:
    """random_map.rs: the rows picked (the first 12) for inputs whose rows hold their own index."""
    for count, settings in (
        (4, {"channel_count": 2, "seed": 5}),
        (10, {"seed": 7}),
        (4, {"channel_count": 50, "seed": 3}),
    ):
        node = RandomMapNode(RandomMapNode.Config(id="rm", **settings))
        node.inputs.input._write(_frame(MatrixPayload(np.arange(count, dtype=np.float32).reshape(-1, 1))))
        await node.pull(_tick(0, 0.0, 0.0))
        print(f"  {count} rows, {settings}: {_out(node)[:12, 0].astype(int).tolist()}")


async def main() -> None:
    """Print every recorded set, after the numpy version."""
    print(f"numpy {np.__version__}")
    for fn in (seeded_random, twinkle, bands, allocate, random_map):
        print(f"{fn.__name__}: {(fn.__doc__ or '').strip()}")
        await fn()


if __name__ == "__main__":
    asyncio.run(main())
