"""DdpSink: sRGB rows sent as bytes, clip(0..1) x 255; colours of another model are refused when the graph is built.

Each test builds a config with ``parse_config`` and ticks it as rasl runs it (``tests.runtime.ticking``), with the
sink's ``DDPClient`` replaced by a fake that keeps the bytes it is given.
"""

from __future__ import annotations

from collections.abc import Iterator

import numpy as np
import pytest

import rasl.devices.ddp.sink as sink
from rasl.config.build import parse_config
from rasl.config.document import ConfigError
from rasl.runtime import Runtime
from tests.runtime.ticking import ticking


class _FakeClient:
    """Keeps every frame of bytes the sink sends."""

    sent: list[np.ndarray] = []

    def __init__(self, target: str) -> None:
        self.target = target

    def connect(self, *, blocking: bool = True) -> None:
        """Nothing to connect."""

    def close(self) -> None:
        """Nothing to close."""

    def send_nonblocking(self, data: np.ndarray, *, start_offset: int = 0, push_every_packet: bool = False) -> int:
        """Keep ``data``; report the whole frame sent."""
        _FakeClient.sent.append(np.asarray(data).copy())
        return 0


@pytest.fixture
def fake_client(monkeypatch: pytest.MonkeyPatch) -> Iterator[type[_FakeClient]]:
    _FakeClient.sent = []
    monkeypatch.setattr(sink, "DDPClient", _FakeClient)
    yield _FakeClient


def _graph(*nodes: str) -> str:
    lines = [*nodes, 'node DdpSink leds { target "192.0.2.20"; fps 10; connect src; }']
    return "graph {\n" + "".join(f"    {line}\n" for line in lines) + "}\n"


async def _sent(config: str) -> tuple[Runtime, np.ndarray]:
    """The runtime of ``config`` after two ticks, and the last bytes the sink sent."""
    runtime = Runtime(parse_config(config))
    async with ticking(runtime) as ticker:
        await ticker.tick(0.0)
        await ticker.tick(0.1)
    assert _FakeClient.sent
    return runtime, _FakeClient.sent[-1]


@pytest.mark.parametrize(
    "source",
    [
        "node literal pic color:srgb [[1, 0, 0]]; node Color src hsl { connect pic; }",
        "node literal src color:oklab [[0.5, 0.1, 0.0]];",
    ],
)
def test_colours_of_another_model_are_refused_at_load(source: str) -> None:
    with pytest.raises(ConfigError, match="does not accept"):
        parse_config(_graph(source))


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "source",
    [
        "node literal src matrix [[1.2, 0.5, -0.1], [0.25, 0.75, 1.0]];",
        "node literal pic color:hsl [[0.5, 1, 0.5], [0.0, 1, 0.25]]; node Color src rgb { connect pic; }",
    ],
    ids=["plain", "color-rgb"],
)
async def test_srgb_rows_are_sent_as_clip_0_1_times_255(fake_client: type[_FakeClient], source: str) -> None:
    runtime, sent = await _sent(_graph(source))
    rows = np.asarray(runtime.executor.latest[("src", "out" if "literal src" in source else "color")].payload)
    assert sent.dtype == np.uint8
    np.testing.assert_array_equal(sent, (np.clip(rows, 0.0, 1.0) * 255.0).astype(np.uint8).ravel())


@pytest.mark.asyncio
async def test_a_color_correction_at_gamma_1_drives_it_as_it_is(fake_client: type[_FakeClient]) -> None:
    config = _graph(
        "node literal pic color:srgb [[1, 0.5, 0.2], [0.1, 0.9, 0.4]];",
        "node ColorCorrection src { gamma 1; brightness 0.8; connect pic; }",
    )
    runtime, sent = await _sent(config)
    levels = np.asarray(runtime.executor.latest[("src", "out")].payload)
    np.testing.assert_array_equal(sent, (np.clip(levels, 0.0, 1.0) * 255.0).astype(np.uint8).ravel())
