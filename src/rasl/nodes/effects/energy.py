"""Energy transform node: how much a picture is changing, and when it cuts to a new scene."""

from __future__ import annotations

import math

import numpy as np
from pydantic import Field

from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import BoolPayload, Frame, MatrixPayload
from rasl.units import Duration

# A source that sends nothing for this long no longer counts as changing.
_STALE_S = 0.25


@node("EnergyNode", "Energy")
class EnergyNode(BaseNode):
    """Measures how fast the input picture changes, and flags a hard cut.

    Each new frame is compared with the previous new frame: the raw change is the mean
    absolute difference of their values, over every value of the matrix (0 for the first
    frame). A new frame is one whose timestamp differs from the last one seen, so a
    re-read of the last frame adds no change and cannot fire a cut. Values are compared as
    stored: for a color payload that is its encoded values (sRGB, linear, ...). NaN values
    are left out of the mean.

    Two outputs, both written on every pull:

    - ``energy``: a 1 x 1 matrix in 0..1, the raw change times ``gain`` (clipped to 0..1),
      smoothed with an exponential filter of time constant ``smoothing`` by the tick's
      ``dt``, so it does not depend on how often the node is pulled. Between new frames
      the filter keeps heading for the last frame's value, and for 0 once the source has
      been silent for a quarter of a second. A static picture therefore decays to 0.
    - ``cut``: a 1 x 1 boolean, true from the frame whose raw change reached ``cut_level``
      until ``cut_hold`` has passed. A new cut during the hold restarts it. False on the
      first pull.

    A frame of a different shape than the previous one counts as a cut and restarts the
    comparison from the new frame; it adds no change to ``energy``.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 6; }
            node Reshape pixels { components 3; connect capture; }
            node Energy motion {
                gain 4;
                smoothing 500ms;
                cut_level 0.25;
                cut_hold 300ms;
                connect pixels;
            }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of an Energy node."""

        gain: float = Field(4.0, gt=0.0, description="Scales the raw change into 0..1 (clipped)")
        smoothing: Duration = Field(
            Duration("500ms"),
            description="Time constant of the exponential smoothing of energy; 0s turns it off",
        )
        cut_level: float = Field(
            0.25, ge=0.0, le=1.0, description="Raw change per new frame at or above which a scene cut fires"
        )
        cut_hold: Duration = Field(Duration("300ms"), description="How long the cut output stays true")

    inputs = PortGroup.inputs(input=InputPortSpec(MatrixPayload))
    outputs = PortGroup.outputs(
        energy=OutputPortSpec(MatrixPayload, count=1),
        cut=OutputPortSpec(BoolPayload, count=1),
    )

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._apply_settings(config)
        self._topic = f"energy.{self.id}"

        self._started = False
        self._last_stamp: float | None = None
        self._previous: np.ndarray | None = None
        self._raw = 0.0  # raw change of the last new frame
        self._since_frame = 0.0
        self._energy = 0.0
        self._cut_left = 0.0

    def _apply_settings(self, config: Config) -> None:
        self._gain = float(config.gain)
        self._smoothing = config.smoothing.seconds
        self._cut_level = float(config.cut_level)
        self._cut_hold = config.cut_hold.seconds

    def update_config(self, config: Config) -> None:
        """Take new settings while running, keeping the energy, the last frame and the cut hold."""
        self._apply_base_config(config)
        self._apply_settings(config)

    def _observe(self, values: np.ndarray) -> bool:
        """Take a new frame's values; set the raw change and return whether it is a cut.

        Keeps a copy of ``values``: the array behind a frame may be a port's buffer that its
        producer fills again (rasl-pd0.12).
        """
        previous, self._previous = self._previous, values.copy()
        if previous is None:
            self._raw = 0.0
            return False
        if previous.shape != values.shape:
            self._raw = 0.0
            return True
        diff = np.abs(values - previous)
        valid = ~np.isnan(diff)
        self._raw = float(diff[valid].mean()) if valid.any() else 0.0
        return self._raw >= self._cut_level

    async def pull(self, tick: TickContext) -> None:
        """Update the energy and the cut hold by ``tick.dt`` and write both outputs.

        The first pull counts no time and writes false on ``cut``. Writes a (1, 1)
        ``MatrixPayload`` on ``energy`` and a (1, 1) ``BoolPayload`` on ``cut`` every pull.
        """
        dt = float(tick.dt) if self._started else 0.0
        self._cut_left = max(0.0, self._cut_left - dt)

        frame = self.inputs.input.read()
        cut = False
        if frame is not None and frame.timestamp != self._last_stamp:
            self._last_stamp = frame.timestamp
            self._since_frame = 0.0
            cut = self._observe(np.asarray(frame.payload, dtype=np.float32))
        else:
            self._since_frame += dt

        target = 0.0 if self._since_frame >= _STALE_S else min(1.0, self._gain * self._raw)
        if self._smoothing <= 0.0:
            self._energy = target
        else:
            self._energy += (target - self._energy) * (1.0 - math.exp(-dt / self._smoothing))
        if cut:
            self._cut_left = self._cut_hold
        self._started = True

        self.outputs.energy.write(
            Frame(
                topic=self._topic,
                timestamp=tick.wall_time,
                payload=MatrixPayload(np.array([[self._energy]], dtype=np.float32)),
                metadata=self._metadata,
            )
        )
        self.outputs.cut.write(
            Frame(
                topic=self._topic,
                timestamp=tick.wall_time,
                payload=BoolPayload(np.array([[cut or self._cut_left > 0.0]], dtype=np.float32)),
                metadata=self._metadata,
            )
        )
