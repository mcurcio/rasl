"""GoveeLight: one colour per pull, sent as a ``colorwc`` UDP datagram, never stalling the loop.

Each test builds a config with ``parse_config`` and ticks it as rasl runs it
(``tests.runtime.ticking``) against a real UDP socket on 127.0.0.1 standing in for the device.
"""

from __future__ import annotations

import asyncio
import json
import socket
import time
from collections.abc import Iterator
from types import SimpleNamespace

import numpy as np
import pytest
import structlog
from structlog.testing import capture_logs

from rasl.color import OklabColorPayload, RgbColorPayload
from rasl.config.build import parse_config
from rasl.config.document import ConfigError
from rasl.devices.govee.client import encode_colorwc
from rasl.devices.govee.node import GoveeLightNode
from rasl.runtime import Runtime
from tests.devices.govee.test_client import closed_port
from tests.runtime.ticking import ticking


@pytest.fixture
def device() -> Iterator[socket.socket]:
    """A UDP socket on 127.0.0.1 standing in for a Govee device's control port."""
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(("127.0.0.1", 0))
    sock.setblocking(False)
    yield sock
    sock.close()


def _config(source: str, port: int) -> str:
    return (
        "graph {\n"
        f"    {source}\n"
        f'    node GoveeLight lamp {{ host "127.0.0.1"; port {port}; fps 10; connect src; }}\n'
        "}\n"
    )


async def _received(sock: socket.socket) -> list[bytes]:
    """Every datagram waiting on ``sock``, after a moment for loopback to deliver them."""
    await asyncio.sleep(0.05)
    datagrams = []
    while True:
        try:
            datagrams.append(sock.recv(4096))
        except BlockingIOError:
            return datagrams


def _events(logs: list[dict], name: str) -> list[dict]:
    return [entry for entry in logs if entry.get("event") == name]


async def test_an_srgb_colour_is_sent_as_its_bytes(device: socket.socket) -> None:
    runtime = Runtime(parse_config(_config("node literal src color:srgb [[0, 0.5, 1]];", device.getsockname()[1])))
    async with ticking(runtime) as ticker:
        await ticker.tick(0.0)
        datagrams = await _received(device)
    assert datagrams == [encode_colorwc(0, 128, 255)]


async def test_an_oklab_colour_is_converted_to_rgb(device: socket.socket) -> None:
    lab = [[0.628, 0.2249, 0.1258]]
    runtime = Runtime(parse_config(_config(f"node literal src color:oklab {lab};", device.getsockname()[1])))
    async with ticking(runtime) as ticker:
        await ticker.tick(0.0)
        datagrams = await _received(device)
    rgb = np.asarray(OklabColorPayload(np.array(lab, dtype=np.float32)).to_model(RgbColorPayload).data)[0]
    expected = (np.clip(rgb, 0.0, 1.0) * 255.0 + 0.5).astype(np.uint8)
    assert json.loads(datagrams[0])["msg"]["data"]["color"] == dict(zip("rgb", map(int, expected)))


def test_a_source_of_more_than_one_colour_is_refused_when_the_config_loads() -> None:
    with pytest.raises(ConfigError, match="src.out supplies 2 elements, but lamp.light takes 1"):
        parse_config(_config("node literal src color:srgb [[0, 0, 1], [1, 0, 0]];", 4003))


def test_a_frame_of_more_than_one_row_is_dropped_and_logged_once_per_count() -> None:
    node = GoveeLightNode(GoveeLightNode.Config(id="lamp", host="127.0.0.1"))
    with capture_logs() as logs:
        node._ctx = SimpleNamespace(logger=structlog.get_logger())  # type: ignore[assignment]
        two = RgbColorPayload(np.zeros((2, 3), dtype=np.float32))
        three = RgbColorPayload(np.zeros((3, 3), dtype=np.float32))
        one = RgbColorPayload(np.ones((1, 3), dtype=np.float32))
        results = [node._to_rgb_row(p) for p in (two, two, three, one, two)]
    assert results == [None, None, None, (255, 255, 255), None]
    assert [e["received"] for e in _events(logs, "govee_row_count")] == [2, 3, 2]


async def test_an_unreachable_device_logs_once_never_raises_and_recovers() -> None:
    port = closed_port()
    runtime = Runtime(parse_config(_config("node literal src color:srgb [[1, 0, 0]];", port)))
    with capture_logs() as logs:
        async with ticking(runtime) as ticker:
            for n in range(10):
                await ticker.tick(n * 0.1)
                await asyncio.sleep(0.01)  # let the ICMP answer arrive
            device = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            device.bind(("127.0.0.1", port))
            device.setblocking(False)
            try:
                for n in range(10, 15):
                    await ticker.tick(n * 0.1)
                    await asyncio.sleep(0.01)
                datagrams = await _received(device)
            finally:
                device.close()
    assert "lamp" not in runtime.executor.disabled
    assert len(_events(logs, "govee_send_failed")) == 1
    assert len(_events(logs, "govee_send_recovered")) == 1
    assert datagrams and datagrams[-1] == encode_colorwc(255, 0, 0)
    stopped = _events(logs, "govee_node_stopped")[0]
    assert stopped["frames_dropped"] >= 1 and stopped["frames_sent"] >= 1


@pytest.mark.parametrize("host", ["127.0.0.1", "192.0.2.1"], ids=["silent-peer", "no-such-host"])
async def test_start_and_pulls_do_not_block_the_loop(device: socket.socket, host: str) -> None:
    """The old TCP client blocked 2 s in start and on every reconnect (rasl-pd0.22).

    ``192.0.2.1`` is TEST-NET-1: nothing answers there, not even with a refusal.
    """
    config = _config("node literal src color:srgb [[0, 1, 0]];", device.getsockname()[1])
    runtime = Runtime(parse_config(config.replace('"127.0.0.1"', f'"{host}"')))
    began = time.monotonic()
    async with ticking(runtime) as ticker:
        for n in range(20):
            await ticker.tick(n * 0.1)
    assert time.monotonic() - began < 0.5
