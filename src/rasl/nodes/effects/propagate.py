"""Propagate transform node: delays each row of a matrix more than the one before it."""

from __future__ import annotations

import numpy as np
from numpy.typing import NDArray
from pydantic import Field

from rasl.color import ColorPayload
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.nodes._payload_utils import clone_payload_like
from rasl.signal import Frame, MatrixPayload
from rasl.units import Duration


@node("PropagateNode", "Propagate")
class PropagateNode(BaseNode):
    """Turns a change in the input into a wave that travels along the rows.

    Row ``i`` of the output is row ``i`` of the input as it was a while ago. The wait grows
    in a straight line from nothing at row 0 to ``spread`` at the last row:
    ``delay = spread x i / (N - 1)`` for ``N`` rows (one row has no delay). So a change in
    the input shows on row 0 at once and reaches the last row ``spread`` later, passing
    every row in between in order. With ``reverse`` the delay grows the other way: the last
    row is first and row 0 is last.

    The input is a matrix with one row per pixel; any number of components, and colour
    payloads too. The output has the same payload type and shape. Rows are copied as they
    were, never blended between two moments: each row takes the newest input held at or
    before its own moment, so with a source slower than the pull rate a row can hold one
    value for several pulls.

    Time is the sum of the tick's ``dt``, pulls without a frame included, so the delays do
    not depend on how often the node is pulled. Each pull records the input at that moment. Until the history reaches back
    far enough for a row, that row shows the oldest input held (the first frame at the
    start). A change in the input's shape clears the history, and the node starts again from
    the new frame. A pull with no frame at all writes nothing. Each written frame is stamped
    with the tick's wall time, since the rows change from pull to pull while the input holds.

    Memory: the history holds the pulls of the last ``spread`` plus one, so it is at most
    ``spread x pull rate + 2`` copies of the input (3 s at 40 Hz is about 122 copies of a
    530 x 3 float32 matrix, about 0.8 MB). A shorter ``spread`` on a config reload trims it
    at once. Every pull costs one search and one gather over the rows, with no loop in
    Python.

    Example config:
        graph {
            node Waveform source { output_channels 1590; }
            node Reshape pixels { components 3; connect source; }
            node Color picture rgb { connect pixels; }
            node Propagate wave {
                spread 3s;
                connect picture input;
            }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of a Propagate node."""

        spread: Duration = Field(
            ..., description="The delay of the last row; row i waits spread x i / (N - 1)"
        )
        reverse: bool = Field(
            False,
            description="When true the delay grows from the last row back to the first",
        )

    inputs = PortGroup.inputs(input=InputPortSpec((MatrixPayload, ColorPayload)))
    outputs = PortGroup.outputs(out=OutputPortSpec(MatrixPayload, same_as="input"))

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._apply_settings(config)
        self._topic = f"propagate.{self.id}"

        self._now = 0.0
        self._started = False
        # History: frames in time order at [_start:_end] of the two arrays.
        self._times = np.empty(0, dtype=np.float64)
        self._data: NDArray[np.float32] | None = None
        self._start = 0
        self._end = 0
        self._weights: NDArray[np.float64] | None = None  # i / (N - 1) per row

    def _apply_settings(self, config: Config) -> None:
        self._spread = config.spread.seconds
        self._reverse = bool(config.reverse)

    def update_config(self, config: Config) -> None:
        """Take new settings while running, keeping the history and trimming it to the new spread."""
        self._apply_base_config(config)
        self._apply_settings(config)
        self._trim()

    def _trim(self) -> None:
        """Drop frames older than the newest one at or before ``now - spread`` (it is kept)."""
        if self._end == self._start:
            return
        times = self._times[self._start : self._end]
        keep_from = int(np.searchsorted(times, self._now - self._spread, side="right")) - 1
        if keep_from > 0:
            self._start += keep_from

    def _reset(self, shape: tuple[int, ...]) -> None:
        """Empty the history and size it for frames of ``shape``."""
        self._start = 0
        self._end = 0
        self._times = np.empty(8, dtype=np.float64)
        self._data = np.empty((8, *shape), dtype=np.float32)
        rows = shape[0]
        self._weights = np.arange(rows, dtype=np.float64) / (rows - 1) if rows > 1 else np.zeros(rows)

    def _append(self, matrix: NDArray[np.float32]) -> None:
        """Add ``matrix`` as the newest frame at the current time, making room first."""
        assert self._data is not None
        capacity = self._times.shape[0]
        if self._end == capacity:
            held = self._end - self._start
            if self._start >= capacity // 2:
                # Mostly dead space at the front: slide the live frames down.
                self._times[:held] = self._times[self._start : self._end]
                self._data[:held] = self._data[self._start : self._end]
            else:
                self._times = np.concatenate([self._times[self._start : self._end], np.empty(capacity)])
                self._data = np.concatenate([self._data[self._start : self._end], np.empty_like(self._data)])
            self._start, self._end = 0, held
        self._times[self._end] = self._now
        self._data[self._end] = matrix
        self._end += 1

    async def pull(self, tick: TickContext) -> None:
        """Record the input at the current time and write each row as it was ``delay`` ago.

        Time advances by ``tick.dt`` on every pull but the first, with or without a frame.
        The output keeps the input's payload type and shape, stamped ``tick.wall_time``.
        Writes nothing when ``input`` has no frame.
        Raises ValueError when the input is not a 1D or 2D matrix.
        """
        if self._started:
            self._now += float(tick.dt)
        self._started = True

        frame = self.inputs.input.read()
        if frame is None:
            return

        payload = frame.payload
        matrix = np.asarray(payload, dtype=np.float32)
        if matrix.ndim == 1:
            matrix = matrix.reshape(-1, 1)
        elif matrix.ndim != 2:
            raise ValueError(f"PropagateNode expects 1D or 2D payloads, got shape {matrix.shape!r}")

        if self._data is None or self._data.shape[1:] != matrix.shape:
            self._reset(matrix.shape)
        self._append(matrix)
        self._trim()

        assert self._data is not None and self._weights is not None
        weights = self._weights[::-1] if self._reverse else self._weights
        targets = self._now - self._spread * weights
        times = self._times[self._start : self._end]
        # Newest frame at or before each row's moment; the oldest held when none is.
        picks = np.searchsorted(times, targets, side="right") - 1
        np.maximum(picks, 0, out=picks)
        picks += self._start
        out = self._data[picks, np.arange(matrix.shape[0])]

        self.outputs.out.write(
            Frame(
                topic=self._topic,
                timestamp=tick.wall_time,
                payload=clone_payload_like(payload, out),
                metadata=self._metadata,
            )
        )
