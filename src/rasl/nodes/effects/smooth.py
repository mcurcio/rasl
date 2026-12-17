"""Frame smoothing transform node."""

from __future__ import annotations

from typing import TYPE_CHECKING, Literal, Optional, Sequence

import numpy as np
from numpy.typing import NDArray
from pydantic import Field

from rasl.color import ColorPayload, difference, wrap_hues
from rasl.graph.node import BaseNode, PlanWarning, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.nodes._payload_utils import clone_payload_like
from rasl.signal import Frame, MatrixPayload, share
from rasl.units import Duration

if TYPE_CHECKING:
    from rasl.graph import ExecutionPlan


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
    - ``steps``: ``tick`` moves the output on every pull; ``frame`` only when the
      input frame is new (a new timestamp), by the tick time since the last new
      one, so the output holds still between frames. With ``tick``, an output that
      moved between input frames is stamped with the tick's time, so it reads as new.

    The optional ``rate`` input (per second, one value for all or one per value)
    adds to the baseline ``1 / smooth_period`` and makes the output follow faster;
    NaN or negative values read as 0. While ``smooth_period`` is 0 smoothing is off
    and the input does nothing (the plan warns, ``rasl/smooth-rate-unused``). It is a feedback port: it reads the frame its
    source wrote by the end of the previous tick, so a node fed from this one's
    output can drive it. With a single rate every value moves by one share, so a
    weighted average of past inputs stays one.

    A colour frame eases in its own model, and the output keeps that model. A hue column
    (HSL, OkHSL, OkHSV and HSBK column 0, OKLCH column 2) moves the short way round the
    wheel, so a hue of 0.95 easing to 0.05 passes through 0, never through 0.5, and stays
    in 0..1. A frame of another model than the last one (a plain matrix counts as none)
    passes through unchanged and starts the state again, as a change of shape does.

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
        input=InputPortSpec(MatrixPayload),
        reset=InputPortSpec(
            MatrixPayload,
            description="Optional boolean/mask to clear accumulator",
        ),
        rate=InputPortSpec(
            MatrixPayload,
            description=(
                "Optional extra follow rate per second, added to the baseline 1 / smooth_period: one value "
                "for all, or one per value; does nothing while smooth_period is 0; read from the previous "
                "tick (feedback)"
            ),
            feedback=True,
        ),
    )
    outputs = PortGroup.outputs(output=OutputPortSpec(MatrixPayload, same_as="input"))

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._apply_settings(config)

        self._state: NDArray[np.float32] | None = None
        self._model: str | None = None  # the colour model of the state; None for plain numbers
        self._last_stamp: float | None = None
        self._out_stamp: float | None = None  # the timestamp last written
        self._since = 0.0  # steps frame: tick time since the last new input frame, seconds

    def _apply_settings(self, config: Config) -> None:
        self._tau_seconds = config.smooth_period.seconds
        self._slew_seconds = config.slew_period.seconds
        self._bypass_epsilon = float(config.bypass_epsilon)
        self._steps = config.steps

    @classmethod
    def plan_warnings(cls, plan: "ExecutionPlan", node_ids: Sequence[str]) -> list[PlanWarning]:
        """One ``rasl/smooth-rate-unused`` warning for each Smooth whose ``rate`` input is connected while its ``smooth_period`` is 0: smoothing is off, so the rate does nothing."""
        return [
            PlanWarning(
                node_id,
                "rasl/smooth-rate-unused",
                f"'{node_id}' has rate connected but smooth_period 0: smoothing is off, so rate does nothing; "
                "give smooth_period a time above 0 for rate to add to 1 / smooth_period",
            )
            for node_id in node_ids
            if "rate" in plan.wiring(node_id).inputs and plan.nodes[node_id]._tau_seconds <= 0  # type: ignore[attr-defined]
        ]

    def update_config(self, config: Config) -> None:
        """Take new settings while running, keeping the smoothed state.

        A config reload calls this in place of a restart, so the output goes on
        from where it was instead of jumping back to the input.
        """
        self._apply_base_config(config)
        self._apply_settings(config)

    async def pull(self, tick: TickContext) -> None:
        """Move the smoothed state towards the input and write it to ``output``.

        The first frame, and any frame whose shape or colour model differs from the state's,
        passes through unchanged and becomes the state. Values selected by a ``reset`` frame
        are set to the input: a single nonzero value selects all of them, otherwise the frame
        is a mask with one entry per value (repeated or cut to fit). The rest move by
        ``share`` of the step, with ``rate`` added to ``1 / smooth_period``, capped by the
        slew limit; a hue column steps the short way round and stays in 0..1
        (``rasl.color.difference`` and ``wrap_hues``). The step is ``tick.dt`` with
        ``steps tick``; with ``steps frame`` it is the tick time since the last new input frame
        (a new timestamp), and a pull with no new frame writes the held state unchanged. The
        output keeps the input's payload type, and the timestamp of the last new input frame,
        except that with ``steps tick`` an output that moved with no new input frame is stamped
        with the tick's ``wall_time`` (and keeps that stamp while it holds), so a node that
        reads only new stamps sees every change. Writes nothing when ``input`` has no frame.

        Raises:
            ValueError: A ``rate`` frame with neither one value nor one per input value.
        """
        if self._steps == "frame":
            self._since += float(tick.dt)
        frame = self.inputs.input.read()
        if frame is None:
            return

        payload = frame.payload
        data = self._to_matrix(payload)
        rate = self._read_rate(data.shape)

        model = payload.model if isinstance(payload, ColorPayload) else None
        state, initialized = self._ensure_state(data, model)
        new = frame.timestamp != self._last_stamp
        self._last_stamp = frame.timestamp

        reset_frame = self.inputs.reset.read()
        reset_mask = self._extract_reset_mask(reset_frame, data.size)
        reset_applied = False
        if reset_mask is not None:
            mask = reset_mask.reshape(data.shape)
            np.copyto(state, data, where=mask)
            reset_applied = True

        if self._steps == "tick":
            step = float(tick.dt)
        else:
            step = self._since
            if new or initialized:
                self._since = 0.0

        moved_alone = False  # steps tick: the output moved with no new input frame
        if (initialized and not reset_applied) or (self._steps == "frame" and not new):
            output_matrix = state.copy()
        elif new:
            output_matrix = self._blend(state, data, step, rate)
        else:
            before = state.copy()
            output_matrix = self._blend(state, data, step, rate)
            moved_alone = not np.array_equal(output_matrix, before)

        # A new input frame's stamp is passed on; an output that moved on its own is stamped with
        # the tick's time, so a reader that waits for a new stamp sees it; one that held keeps its stamp
        if new or self._out_stamp is None:
            self._out_stamp = frame.timestamp
        elif moved_alone:
            self._out_stamp = tick.wall_time
        out = frame.with_payload(clone_payload_like(payload, output_matrix))
        if out.timestamp != self._out_stamp:
            out = Frame(
                topic=out.topic, timestamp=self._out_stamp, payload=out.payload, metadata=out.metadata
            )
        self.outputs.output.write(out)

    def _read_rate(self, shape: tuple[int, ...]) -> float | NDArray[np.float32]:
        """The extra follow rate per second: 0 with no ``rate`` frame, one number for a
        one-value frame, else one per value shaped as the input."""
        frame = self.inputs.rate.read()
        if frame is None:
            return 0.0
        raw = np.asarray(frame.payload, dtype=np.float32).reshape(-1)
        if raw.size == 1:
            return float(raw[0])
        size = int(np.prod(shape))
        if raw.size != size:
            raise ValueError(
                f"Smooth's rate has {raw.size} values; it takes 1 (for all) or {size} (one per value)"
            )
        return raw.reshape(shape)

    def _blend(
        self,
        state: NDArray[np.float32],
        target: NDArray[np.float32],
        dt: float,
        rate: float | NDArray[np.float32],
    ) -> NDArray[np.float32]:
        delta = difference(target, state, self._model)

        if self._bypass_epsilon > 0.0:
            max_diff = float(np.max(np.abs(delta)))
            if max_diff <= self._bypass_epsilon:
                return state.copy()

        if isinstance(rate, np.ndarray):
            delta *= share(dt, self._tau_seconds, rate)
        else:
            alpha = share(dt, self._tau_seconds, rate)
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
        np.copyto(state, wrap_hues(state, self._model))
        return state.copy()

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
        model: str | None,
    ) -> tuple[NDArray[np.float32], bool]:
        if self._state is None or self._state.shape != data.shape or self._model != model:
            self._state = data.copy()
            self._model = model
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
