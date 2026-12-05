"""Frame smoothing transform node."""

from __future__ import annotations

import math
from typing import Literal, Optional

import numpy as np
from numpy.typing import NDArray
from pydantic import Field

from rasl.color import ColorPayload
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.nodes._payload_utils import clone_payload_like
from rasl.signal import BoolPayload, MatrixPayload
from rasl.units import Duration


@node("SmoothNode", "Smooth")
class SmoothNode(BaseNode):
    """Exponentially smooths incoming frames with optional slew limiting.

    The node keeps an accumulator per channel, blends new samples in with an
    exponential moving average, and emits the smoothed payload. A `reset` port
    can clear parts (or all) of the accumulator so the next frame passes
    through unchanged.

    Both settings are times, and both follow the tick's ``dt``, so the result
    over a span of time is the same whatever rate the node is pulled at:

    - ``smooth_period``: how quickly the output follows the input. After one
      period the output has covered about 63% of a step; after three, 95%.
    - ``slew_period``: a speed limit on top of that. A full-scale change
      (0 to 1) takes at least this long, so ``slew_period 2s`` means a channel
      can never fade faster than black to full in two seconds.

    Example config:
        graph {
            node Waveform source { output_channels 8; }
            node Smooth soft {
                smooth_period 200ms;
                slew_period 2s;
                connect source input;
            }
        }
    """

    class Config(TransformNodeConfig):
        """Configuration for SmoothNode."""

        smooth_period: Duration = Field(
            Duration("50ms"),
            description="Response time (e.g., '50ms', '1s'); '0ms' disables smoothing",
        )
        slew_period: Duration = Field(
            Duration("0ms"),
            description=(
                "Shortest time a full-scale change (0 to 1) may take (e.g., '500ms', '2s'); "
                "smaller changes take proportionally less; '0ms' disables"
            ),
        )
        bypass_epsilon: float = Field(
            0.0,
            ge=0.0,
            description="If difference is below this threshold, reuse previous output",
        )
        steps: Literal["tick", "frame"] = Field(
            "tick",
            description=(
                "When the output moves: 'tick' every pull, by the tick's time; 'frame' only on a new "
                "input frame (a new timestamp), by the tick time since the last new one"
            ),
        )

    inputs = PortGroup.inputs(
        input=InputPortSpec((MatrixPayload, ColorPayload)),
        reset=InputPortSpec(
            (BoolPayload, MatrixPayload),
            description="Optional boolean/mask to clear accumulator",
        ),
        rate=InputPortSpec(
            MatrixPayload,
            description=(
                "Optional extra follow rate per second, added to 1 / smooth_period: one value for all, "
                "or one per value; read from the previous tick (feedback)"
            ),
            feedback=True,
        ),
    )
    outputs = PortGroup.outputs(output=OutputPortSpec(MatrixPayload, same_as="input"))

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._apply_settings(config)

        self._state: NDArray[np.float32] | None = None

    def _apply_settings(self, config: Config) -> None:
        self._tau_seconds = config.smooth_period.seconds
        self._slew_seconds = config.slew_period.seconds
        self._bypass_epsilon = float(config.bypass_epsilon)
        self._steps = config.steps

    def update_config(self, config: Config) -> None:
        """Take new settings while running, keeping the smoothed state.

        A config reload calls this in place of a restart, so the output goes on
        from where it was instead of jumping back to the input.
        """
        self._apply_base_config(config)
        self._apply_settings(config)

    async def pull(self, tick: TickContext) -> None:
        """Move the smoothed state towards the input and write it to ``output``.

        The first frame, and any frame whose shape differs from the state's, passes through
        unchanged and becomes the state. Values selected by a ``reset`` frame are set to the
        input: a single nonzero value selects all of them, otherwise the frame is a mask with
        one entry per value (repeated or cut to fit). The rest move by the exponential share for
        ``tick.dt``, capped by the slew limit. The output keeps the input's payload type. Writes
        nothing when ``input`` has no frame.
        """
        if self._steps != "tick" or self.inputs.rate.read() is not None:
            raise NotImplementedError("Smooth: steps frame and the rate input come with the engine slice")
        frame = self.inputs.input.read()
        if frame is None:
            return

        payload = frame.payload
        data = self._to_matrix(payload)

        state, initialized = self._ensure_state(data)

        reset_frame = self.inputs.reset.read()
        reset_mask = self._extract_reset_mask(reset_frame, data.size)
        reset_applied = False
        if reset_mask is not None:
            mask = reset_mask.reshape(data.shape)
            np.copyto(state, data, where=mask)
            reset_applied = True

        if initialized and not reset_applied:
            output_matrix = state.copy()
        else:
            output_matrix = self._blend(state, data, tick.dt)

        new_payload = clone_payload_like(payload, output_matrix)
        self.outputs.output.write(frame.with_payload(new_payload))

    def _blend(
        self,
        state: NDArray[np.float32],
        target: NDArray[np.float32],
        dt: float,
    ) -> NDArray[np.float32]:
        delta = target - state

        if self._bypass_epsilon > 0.0:
            max_diff = float(np.max(np.abs(delta)))
            if max_diff <= self._bypass_epsilon:
                return state.copy()

        alpha = self._compute_alpha(dt)

        if alpha <= 0.0:
            return state.copy()

        if alpha < 1.0:
            delta *= alpha

        if self._slew_seconds > 0.0:
            # The most a value may move in this step: the share of a full-scale
            # change that dt is of the slew period. Scaling by dt makes the
            # limit the same however often the node is pulled.
            limit = dt / self._slew_seconds
            np.clip(delta, -limit, limit, out=delta)

        state += delta
        return state.copy()

    def _compute_alpha(self, dt: float) -> float:
        if self._tau_seconds <= 0.0:
            return 1.0
        if dt <= 0.0:
            return 0.0
        return 1.0 - math.exp(-dt / self._tau_seconds)

    def _to_matrix(self, payload: MatrixPayload) -> NDArray[np.float32]:
        arr = np.asarray(payload, dtype=np.float32)
        if arr.ndim == 1:
            arr = arr.reshape(-1, 1)
        elif arr.ndim != 2:
            raise ValueError(f"SmoothNode expects 1D or 2D payloads, got shape {arr.shape!r}")
        return arr

    def _ensure_state(
        self,
        data: NDArray[np.float32],
    ) -> tuple[NDArray[np.float32], bool]:
        if self._state is None or self._state.shape != data.shape:
            self._state = data.copy()
            return self._state, True
        return self._state, False

    def _extract_reset_mask(
        self,
        frame,
        length: int,
    ) -> Optional[NDArray[np.bool_]]:
        if frame is None:
            return None
        payload = frame.payload
        raw = np.asarray(payload, dtype=np.float32).reshape(-1)
        if raw.size == 0:
            return None
        if raw.size == 1:
            if raw[0] == 0.0:
                return None
            return np.ones(length, dtype=bool)

        if raw.size != length:
            raw = np.resize(raw, length)

        mask = raw != 0.0
        return mask if np.any(mask) else None
