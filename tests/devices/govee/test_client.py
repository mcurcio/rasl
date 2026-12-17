"""GoveeLightClient: one ``colorwc`` JSON datagram per send, over UDP, never blocking.

The device is a real UDP socket on 127.0.0.1; a closed port is one bound and released.
"""

from __future__ import annotations

import asyncio
import socket
from collections.abc import Iterator

import pytest

from rasl.devices.govee.client import GoveeLightClient, encode_colorwc


@pytest.fixture
def device() -> Iterator[socket.socket]:
    """A UDP socket on 127.0.0.1 standing in for a Govee device's control port."""
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(("127.0.0.1", 0))
    sock.settimeout(1.0)
    yield sock
    sock.close()


def closed_port() -> int:
    """A UDP port on 127.0.0.1 that nothing listens on."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


# The Node-RED flow "Control Govee Lights via LAN API" (flows.nodered.org/flow/748d349df8dc4543ebf6ea2f74a08a46)
# sends this template over UDP to port 4003; here filled with r=255, g=16, b=0. An independent source, kept as
# exact bytes: key order and spacing included.
NODE_RED_COLORWC = b'{"msg":{"cmd":"colorwc","data":{"color":{"r":255,"g":16,"b":0},"colorTemInKelvin":0}}}'


def test_colorwc_is_byte_for_byte_what_other_lan_clients_send() -> None:
    assert encode_colorwc(255, 16, 0) == NODE_RED_COLORWC


@pytest.mark.parametrize("rgb", [(256, 0, 0), (0, -1, 0)])
def test_colorwc_refuses_a_component_outside_a_byte(rgb: tuple[int, int, int]) -> None:
    with pytest.raises(ValueError, match="outside 0..255"):
        encode_colorwc(*rgb)


async def test_each_send_is_one_datagram_to_the_device(device: socket.socket) -> None:
    client = GoveeLightClient("127.0.0.1", device.getsockname()[1])
    await client.start()
    try:
        assert client.send_color(0, 0, 255)
        assert client.send_color(10, 20, 30)
        first = await asyncio.to_thread(device.recv, 4096)
        second = await asyncio.to_thread(device.recv, 4096)
    finally:
        client.close()
    assert first == encode_colorwc(0, 0, 255)
    assert second == encode_colorwc(10, 20, 30)
    assert client.take_error() is None


async def test_a_closed_port_is_reported_on_a_later_send_and_clears_when_taken() -> None:
    client = GoveeLightClient("127.0.0.1", closed_port())
    await client.start()
    try:
        error: Exception | None = None
        for _ in range(50):  # the ICMP answer arrives after the datagram left
            client.send_color(1, 2, 3)
            await asyncio.sleep(0.01)
            error = client.take_error()
            if error is not None:
                break
        assert isinstance(error, ConnectionRefusedError)
        assert client.take_error() is None
    finally:
        client.close()


async def test_send_before_start_is_refused() -> None:
    with pytest.raises(RuntimeError, match="not started"):
        GoveeLightClient("127.0.0.1").send_color(0, 0, 0)


async def test_close_twice_does_nothing(device: socket.socket) -> None:
    client = GoveeLightClient("127.0.0.1", device.getsockname()[1])
    await client.start()
    client.close()
    client.close()
