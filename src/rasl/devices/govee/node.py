"""Sink node that sets a Govee light's colour over the Govee LAN API (UDP)."""

from __future__ import annotations

from typing import Any

import numpy as np
from pydantic import Field

from rasl.color import ColorPayload, RgbColorPayload
from rasl.devices.govee.client import DEFAULT_GOVEE_PORT, GoveeLightClient
from rasl.graph.node import BaseNode, NodeContext, SinkNodeConfig, TickContext, node, pull_rate
from rasl.graph.ports import InputPortSpec, PortGroup
from rasl.signal import MatrixPayload
from rasl.units import Frequency

RECOVER_AFTER_S = 5.0
"""Seconds without a socket error after which a failing send is logged as recovered. ICMP errors
arrive rate-limited (Linux: about one a second per destination), so a quieter pull or two proves
nothing."""


@node("GoveeLightNode", "GoveeLight")
class GoveeLightNode(BaseNode):
    """Pull-driven sink that sends one RGB colour per pull to a Govee light as ``colorwc``."""

    class Config(SinkNodeConfig):
        """Device address, pull rate and input port name for GoveeLightNode."""

        host: str = Field(..., description="Target Govee device IPv4/hostname")
        port: int = Field(
            DEFAULT_GOVEE_PORT,
            ge=1,
            le=65535,
            description="Govee LAN UDP control port (default 4003)",
        )
        fps: Frequency = Field(Frequency("20hz"), description="Pull rate (e.g. '30', '30hz', '30fps')")
        input_port: str = Field("light", description="Input ColorPayload port name")

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._config = config
        self._host = config.host
        self._port = config.port
        self._input_port = config.input_port
        self._fps = config.fps.hz

        self.inputs = PortGroup.inputs(
            **{
                self._input_port: InputPortSpec(
                    ColorPayload,
                    count=1,
                    description="one colour of any model, converted to rgb: the whole light's colour",
                )
            }
        )

        self._client: GoveeLightClient | None = None
        self._ctx: NodeContext | None = None

        self._frames_sent = 0
        self._frames_dropped = 0
        self._send_errors = 0
        # Log on state changes only, never once per frame.
        self._failing = False
        self._last_error_at = 0.0
        self._frame_problem: tuple[Any, ...] | None = None

    async def start(self, ctx: NodeContext) -> None:
        """Open the UDP endpoint to the device. Sends nothing and waits for no answer.

        Raises:
            OSError: The host name does not resolve to an IPv4 address within a second
                (``TimeoutError`` when it is slow), or the address has no route; the runtime
                retries the start.
        """
        self._ctx = ctx
        client = GoveeLightClient(self._host, self._port)
        await client.start()
        self._client = client
        self._failing = False
        self._frame_problem = None
        ctx.logger.info(
            event="govee_node_started",
            host=self._host,
            port=self._port,
            fps=round(self._fps, 4),
        )

    async def stop(self, ctx: NodeContext) -> None:
        """Close the UDP endpoint and log the sent and dropped frame counts."""
        if self._client is not None:
            self._client.close()
            self._client = None

        ctx.logger.info(
            event="govee_node_stopped",
            host=self._host,
            frames_sent=self._frames_sent,
            frames_dropped=self._frames_dropped,
            send_errors=self._send_errors,
        )

    @pull_rate(lambda self: self._fps)
    async def pull(self, tick: TickContext) -> None:
        """Send the input's latest frame as the light's colour, without blocking.

        Converts the payload to rgb (a plain MatrixPayload is read as RGB), rounds each component
        of its one row to a byte (clipped to 0..1 first) and sends one ``colorwc`` datagram.

        Does nothing when the input has no frame. Counts, and logs once a problem starts (not on
        every frame):

        - ``frames_sent``: datagrams handed to the socket. UDP does not say whether one arrived.
        - ``frames_dropped``: frames never handed to it: not exactly one row, not convertible,
          or the previous datagram still waiting in the socket's buffer.
        - ``send_errors``: socket errors reported, often about an earlier datagram.

        Never raises for an unreachable device. The first socket error logs ``govee_send_failed``;
        ``govee_send_recovered`` follows once ``RECOVER_AFTER_S`` seconds pass without one. Both
        are about errors the socket saw, not about the device: one that is off may report none.
        """
        if self._client is None:
            return

        port = self.inputs.get(self._input_port)
        if port is None:
            return

        frame = port.read()
        if frame is None:
            return

        rgb = self._to_rgb_row(frame.payload)
        if rgb is None:
            self._frames_dropped += 1
            return
        self._frame_problem = None

        if self._client.send_color(*rgb):
            self._frames_sent += 1
        else:
            self._frames_dropped += 1
        error = self._client.take_error()
        now = tick.wall_time

        if error is not None:
            self._send_errors += 1
            self._last_error_at = now
            if not self._failing and self._ctx:
                self._ctx.logger.warning(
                    event="govee_send_failed", host=self._host, port=self._port, error=str(error)
                )
            self._failing = True
        elif self._failing and now - self._last_error_at >= RECOVER_AFTER_S:
            self._failing = False
            if self._ctx:
                self._ctx.logger.info(event="govee_send_recovered", host=self._host, port=self._port)

    def _frame_problem_once(self, event: str, *key: Any, **fields: Any) -> None:
        """Log a frame that cannot be sent, unless the frame before it had the same problem."""
        problem = (event, *key)
        if problem != self._frame_problem and self._ctx:
            self._ctx.logger.warning(event=event, host=self._host, **fields)
        self._frame_problem = problem

    def _to_rgb_row(self, payload: Any) -> tuple[int, int, int] | None:
        """The payload's one row as rgb bytes, or None (logged once per problem) when it cannot be sent."""
        color = self._coerce_color_payload(payload)
        if color is None:
            return None
        if not isinstance(color, RgbColorPayload):
            try:
                color = color.to_model(RgbColorPayload)
            except Exception as exc:
                model = getattr(color, "model", None)
                self._frame_problem_once("govee_convert_failed", model, error=str(exc), source_model=model)
                return None

        arr = np.asarray(color, dtype=np.float32)
        if arr.ndim != 2 or arr.shape[1] != 3:
            shape = tuple(arr.shape)
            self._frame_problem_once("govee_channel_mismatch", shape, observed_shape=shape)
            return None
        rows = int(arr.shape[0])
        if rows != 1:
            self._frame_problem_once("govee_row_count", rows, expected=1, received=rows)
            return None

        r, g, b = (np.clip(arr[0], 0.0, 1.0) * 255.0 + 0.5).astype(np.uint8)
        return int(r), int(g), int(b)

    def _coerce_color_payload(self, payload: Any) -> ColorPayload | None:
        if isinstance(payload, ColorPayload):
            return payload

        if isinstance(payload, MatrixPayload):
            arr = np.asarray(payload, dtype=np.float32)
            if arr.ndim == 1:
                arr = arr.reshape(-1, int(arr.size))
            try:
                return RgbColorPayload(arr)
            except Exception as exc:
                shape = tuple(arr.shape)
                self._frame_problem_once("govee_matrix_convert_failed", shape, error=str(exc), payload_shape=shape)
                return None

        kind = type(payload).__name__
        self._frame_problem_once("govee_invalid_payload", kind, reason="unsupported_type", payload_type=kind)
        return None
