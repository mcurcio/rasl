"""Threshold transform node: true once a matrix has stayed below a level for a while."""

from __future__ import annotations

from typing import Literal

import numpy as np
from pydantic import Field

from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import BoolPayload, Frame, MatrixPayload
from rasl.units import Duration

_Measure = Literal["max", "mean"]


@node("ThresholdNode", "Threshold")
class ThresholdNode(BaseNode):
    """Writes true once the input has stayed below ``level`` for ``below_for``.

    Each pull reduces the input matrix, of any shape, to one number: ``max`` takes the
    largest value anywhere in it (the brightest channel), ``mean`` the average of all its
    values. The output ``below`` is a single boolean with hysteresis by time:

    - it turns true once that number has stayed strictly below ``level`` for ``below_for``;
    - it turns false once the number has stayed at or above ``level`` for ``above_for``.

    A change shorter than the time it needs never flips the output. Times follow the
    tick's ``dt``, so the result does not depend on how often the node is pulled. A span
    is counted from the first pull that sees the new condition, so it can end up to one
    pull later than the change itself.

    ``level`` is compared with the payload's stored values as they are: for a color
    payload that is its encoded values (sRGB, linear, ...), not a perceived brightness.
    Values that are not numbers (NaN) are ignored; a matrix with no numbers in it, or
    no values at all, counts as 0 (dark).

    No picture counts as dark: before the first frame, and once no new frame has arrived
    for ``below_for``, the input counts as below, so the output turns true. A new frame is
    one whose timestamp differs from the last one seen (a frame passed on unchanged keeps
    its timestamp, so a re-read of the last frame is not new). Between new frames the last
    frame's value holds. A ``below_for`` shorter than the source's frame period (``0s``
    included) makes every pull between two frames count as no picture, so the output
    can flip back and forth when the node is pulled faster than its source sends.

    So a source must keep re-sending a static picture: one that sends only when the
    picture changes goes quiet on a paused picture, which then counts as no picture.
    Feed the input from one connection: a frame built from several connections carries
    the first one's timestamp, so new frames from the others are not seen as new.

    The output is written on every pull, false on the first one, so a ``Crossfade``
    selector always has a value.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 6; }
            node Reshape pixels { components 3; connect capture; }
            node Color picture rgb { connect pixels; }
            node literal white color:srgb [[1, 1, 1], [1, 1, 1]];
            node TwinkleEffect twinkle { mode whiteness; connect white; }
            node Threshold tv_off {
                level 0.05;
                below_for 30s;
                above_for 2s;
                connect pixels;
            }
            node Crossfade look {
                seconds 2;
                connect picture input0;
                connect twinkle input1;
                connect tv_off selector;
            }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of a Threshold node."""

        level: float = Field(..., ge=0.0, le=1.0, description="Values strictly below this count as below")
        measure: _Measure = Field(
            "max",
            description="How the matrix becomes one number: 'max' (largest value) or 'mean' (average)",
        )
        below_for: Duration = Field(
            Duration("0s"),
            description="How long the input must stay below level before the output turns true",
        )
        above_for: Duration = Field(
            Duration("0s"),
            description="How long the input must stay at or above level before the output turns false",
        )

    inputs = PortGroup.inputs(input=InputPortSpec(MatrixPayload))
    outputs = PortGroup.outputs(below=OutputPortSpec(BoolPayload, count=1))

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._apply_settings(config)
        self._topic = f"threshold.{self.id}"

        self._started = False
        self._state = False
        self._last_stamp: float | None = None
        self._held: tuple[float, float] | None = None  # (max, mean) of the last new frame
        self._since_frame = 0.0
        self._was_below: bool | None = None
        self._below_run = 0.0
        self._above_run = 0.0

    def _apply_settings(self, config: Config) -> None:
        self._level = float(config.level)
        self._measure: _Measure = config.measure
        self._below_for = config.below_for.seconds
        self._above_for = config.above_for.seconds

    def update_config(self, config: Config) -> None:
        """Take new settings while running, keeping the output and the times run so far."""
        self._apply_base_config(config)
        self._apply_settings(config)

    @staticmethod
    def _reduce(frame: Frame) -> tuple[float, float]:
        """The frame's (max, mean), NaN values left out; (0, 0) when no number is left."""
        values = np.asarray(frame.payload, dtype=np.float32)
        values = values[~np.isnan(values)]
        if values.size == 0:
            return 0.0, 0.0
        return float(values.max()), float(values.mean())

    def _held_below(self) -> bool:
        """Whether the last new frame is below ``level`` by the current ``measure``.

        True before the first frame: no picture is dark. Read on every pull, so a config
        reload that changes ``level`` or ``measure`` applies to the held frame at once.
        """
        if self._held is None:
            return True
        largest, mean = self._held
        return (largest if self._measure == "max" else mean) < self._level

    async def pull(self, tick: TickContext) -> None:
        """Update the below and above times by ``tick.dt`` and write the state to ``below``.

        The first pull counts no time and writes false. Writes a ``BoolPayload`` of shape
        (1, 1) on every pull.
        """
        dt = float(tick.dt) if self._started else 0.0

        frame = self.inputs.input.read()
        if frame is not None and frame.timestamp != self._last_stamp:
            self._last_stamp = frame.timestamp
            self._since_frame = 0.0
            self._held = self._reduce(frame)
            no_picture = False
        else:
            self._since_frame += dt
            no_picture = self._since_frame >= self._below_for

        below = self._held_below() or no_picture
        if below:
            self._above_run = 0.0
            self._below_run = self._below_run + dt if self._was_below else 0.0
            if no_picture:
                # The whole gap since the last frame was without a picture
                self._below_run = max(self._below_run, self._since_frame)
        else:
            self._below_run = 0.0
            self._above_run = self._above_run + dt if self._was_below is False else 0.0
        self._was_below = below

        if self._started:
            if not self._state and below and self._below_run >= self._below_for:
                self._state = True
            elif self._state and not below and self._above_run >= self._above_for:
                self._state = False
        self._started = True

        self.outputs.below.write(
            Frame(
                topic=self._topic,
                timestamp=tick.wall_time,
                payload=BoolPayload(np.array([[self._state]], dtype=np.float32)),
                metadata=self._metadata,
            )
        )
