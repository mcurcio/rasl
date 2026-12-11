"""UDP client for the Govee LAN API: ``colorwc`` commands sent to one device.

The Govee LAN API is UDP: each command is one JSON datagram, with no framing, sent to the
device's control port (4003). Devices answer queries (``devStatus``, the multicast ``scan``)
on the host's fixed port 4002, not the port a query came from; this client sends only
``colorwc``, which has no answer, so it binds nothing and listens for nothing.

Sending never blocks the event loop: the datagram endpoint is asyncio's, and a send hands a
datagram to the kernel or reports why it could not. UDP tells a sender of a failure only on a
later send (an ICMP "port unreachable" arrives after the datagram left), so an error read with
``take_error`` belongs to an earlier datagram, not necessarily the last one.
"""

from __future__ import annotations

import asyncio
import json

DEFAULT_GOVEE_PORT = 4003
"""The UDP port a Govee device takes commands on."""


def encode_colorwc(r: int, g: int, b: int) -> bytes:
    """One ``colorwc`` datagram setting the whole light to an RGB colour.

    Args:
        r: Red, 0..255.
        g: Green, 0..255.
        b: Blue, 0..255.

    Returns:
        The UTF-8 JSON ``{"msg":{"cmd":"colorwc","data":{"color":{"r","g","b"},"colorTemInKelvin":0}}}``.
        A colour temperature of 0 tells the device to show the RGB colour.

    Raises:
        ValueError: A component is outside 0..255.
    """
    for name, value in (("r", r), ("g", g), ("b", b)):
        if not 0 <= value <= 255:
            raise ValueError(f"{name}={value} is outside 0..255")
    message = {
        "msg": {
            "cmd": "colorwc",
            "data": {"color": {"r": int(r), "g": int(g), "b": int(b)}, "colorTemInKelvin": 0},
        }
    }
    return json.dumps(message, separators=(",", ":")).encode("utf-8")


class _Protocol(asyncio.DatagramProtocol):
    """Hands the endpoint's socket errors to its client."""

    def __init__(self, client: "GoveeLightClient") -> None:
        self._client = client

    def error_received(self, exc: Exception) -> None:
        """Called by asyncio when a send fails, or the socket reports an ICMP error."""
        self._client._error = exc


class GoveeLightClient:
    """Sends ``colorwc`` datagrams to one Govee device's control port.

    ``start`` opens a UDP endpoint connected to the device (resolving a host name off the
    event loop); ``send_color`` sends without blocking; ``take_error`` reports the socket's
    last error since it was last taken.
    """

    def __init__(self, host: str, port: int = DEFAULT_GOVEE_PORT) -> None:
        """A client for the device at ``host`` (an IPv4 address or host name) and UDP ``port``."""
        self.host = host
        self.port = port
        self._transport: asyncio.DatagramTransport | None = None
        self._error: Exception | None = None

    async def start(self) -> None:
        """Open the UDP endpoint. Sends nothing.

        Raises:
            OSError: The host name does not resolve, or the socket cannot be opened or
                connected (no route to the address).
        """
        loop = asyncio.get_running_loop()
        transport, _ = await loop.create_datagram_endpoint(
            lambda: _Protocol(self), remote_addr=(self.host, self.port)
        )
        self._transport = transport

    def close(self) -> None:
        """Close the endpoint. Closing twice, or before ``start``, does nothing."""
        if self._transport is not None:
            self._transport.close()
            self._transport = None

    def send_color(self, r: int, g: int, b: int) -> bool:
        """Send one ``colorwc`` datagram (see ``encode_colorwc``) without blocking.

        Returns:
            True when the datagram was handed to the socket; False when it was not, because a
            datagram sent earlier is still waiting in the endpoint's buffer (the kernel's send
            buffer is full), so this one is dropped rather than queued behind it.

        Raises:
            RuntimeError: The client is not started.
            ValueError: A component is outside 0..255.
        """
        if self._transport is None:
            raise RuntimeError("GoveeLightClient is not started")
        datagram = encode_colorwc(r, g, b)
        if self._transport.get_write_buffer_size() > 0:
            return False
        self._transport.sendto(datagram)
        return True

    def take_error(self) -> Exception | None:
        """The socket's last error since the previous call, or None; clears it.

        A send that fails, and an ICMP error about an earlier datagram (such as
        ``ConnectionRefusedError`` when nothing listens on the device's port), both land here.
        """
        error, self._error = self._error, None
        return error
