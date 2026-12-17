"""DdpSink: any matrix sent as bytes, clip(0..1) x 255; colours of any model are converted to sRGB on input.

Each test builds a config with ``parse_config`` and ticks it as rasl runs it (``tests.runtime.ticking``), with the
sink's ``DDPClient`` replaced by a fake that keeps the bytes it is given.
"""

from __future__ import annotations

from collections.abc import Iterator

import numpy as np
import pytest

import rasl.devices.ddp.sink as sink
from rasl.color import OklabColorPayload, RgbColorPayload
from rasl.config.build import parse_config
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

    def send_nonblocking(
        self, data: np.ndarray, *, start_offset: int = 0, push_every_packet: bool = False
    ) -> int:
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


def _bytes(levels: np.ndarray) -> np.ndarray:
    return (np.clip(levels, 0.0, 1.0) * 255.0).astype(np.uint8).ravel()


@pytest.mark.asyncio
async def test_an_oklab_colour_arrives_as_its_srgb_bytes(fake_client: type[_FakeClient]) -> None:
    oklab = np.array([[0.5, 0.1, 0.0], [0.8, -0.05, 0.1]], dtype=np.float32)
    _, sent = await _sent(_graph("node literal src color:oklab [[0.5, 0.1, 0.0], [0.8, -0.05, 0.1]];"))
    srgb = np.asarray(OklabColorPayload(oklab).to_model(RgbColorPayload).data)
    assert sent.dtype == np.uint8
    np.testing.assert_array_equal(sent, _bytes(srgb))
    assert not np.array_equal(sent, _bytes(oklab))


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("source", "levels"),
    [
        (
            "node literal src matrix [[1.2, 0.5, -0.1, 0.3], [0.25, 0.75, 1.0, 0.0]];",
            [[1.2, 0.5, -0.1, 0.3], [0.25, 0.75, 1.0, 0.0]],
        ),
        ("node literal src matrix [0.1, 0.2, 0.3, 0.4, 0.5];", [0.1, 0.2, 0.3, 0.4, 0.5]),
    ],
    ids=["4-wide", "flat"],
)
async def test_a_plain_matrix_is_sent_raw(fake_client: type[_FakeClient], source: str, levels: list) -> None:
    _, sent = await _sent(_graph(source))
    np.testing.assert_array_equal(sent, _bytes(np.asarray(levels, dtype=np.float32)))


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "source",
    [
        "node literal src matrix [[1.2, 0.5, -0.1], [0.25, 0.75, 1.0]];",
        "node literal pic color:hsl [[0.5, 1, 0.5], [0.0, 1, 0.25]]; node Color src rgb { connect pic; }",
        "node literal src color:rgb [[1.0, 0.5, 0.0], [0.2, 0.4, 0.6]];",
    ],
    ids=["plain", "color-rgb", "literal-rgb"],
)
async def test_rgb_and_plain_rows_pass_through_unchanged(fake_client: type[_FakeClient], source: str) -> None:
    runtime, sent = await _sent(_graph(source))
    rows = np.asarray(runtime.executor.latest[("src", "out" if "literal src" in source else "color")].payload)
    assert sent.dtype == np.uint8
    np.testing.assert_array_equal(sent, _bytes(rows))


@pytest.mark.asyncio
async def test_a_color_correction_at_gamma_1_drives_it_as_it_is(fake_client: type[_FakeClient]) -> None:
    config = _graph(
        "node literal pic color:srgb [[1, 0.5, 0.2], [0.1, 0.9, 0.4]];",
        "node ColorCorrection src { gamma 1; brightness 0.8; connect pic; }",
    )
    runtime, sent = await _sent(config)
    levels = np.asarray(runtime.executor.latest[("src", "out")].payload)
    np.testing.assert_array_equal(sent, _bytes(levels))


@pytest.mark.asyncio
async def test_colours_of_two_models_merged_into_the_port_each_arrive_as_srgb(
    fake_client: type[_FakeClient],
) -> None:
    """Each colour source is converted to rgb on input before the rows are merged; a plain one beside them is raw."""
    lab_red = OklabColorPayload(np.array([[0.628, 0.2249, 0.1258]], dtype=np.float32))
    config = _graph(
        "node literal a color:srgb [[0, 0, 1]];",
        "node literal b color:oklab [[0.628, 0.2249, 0.1258]];",
        "node literal p matrix [[0.2, 0.4, 0.6]];",
    ).replace(
        "connect src;",
        "connect a pixels[0~1]; connect b pixels[1~2]; connect p pixels[2~3]; input_port pixels;",
    )
    _, sent = await _sent(config)
    red = np.asarray(lab_red.to_model(RgbColorPayload).data)
    np.testing.assert_array_equal(sent, _bytes(np.concatenate([[[0.0, 0.0, 1.0]], red, [[0.2, 0.4, 0.6]]])))
    assert sent[3] >= 250 and sent[4] <= 5  # pixel 1 is red, not the OKLab numbers x 255
