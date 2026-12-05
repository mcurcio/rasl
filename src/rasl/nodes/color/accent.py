"""Accent transform node: a picture's single most colourful lit cell."""

from __future__ import annotations

import numpy as np
from numpy.typing import NDArray
from pydantic import Field

from rasl.color import ColorPayload, RgbColorPayload, convert, picture_cells
from rasl.color.hue_table import MIN_SATURATION, MIN_SATURATION_CEILING, MIN_SATURATION_FLOOR, is_dark
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame


def accent(cells: NDArray[np.float32]) -> NDArray[np.float32]:
    """The cell of highest OKLCH chroma among ``cells`` (N x 3 sRGB, N >= 1) that are not dark, as 1 x 3.

    When every cell is dark, the most colourful of them all.
    """
    lab = convert(cells, "srgb", "oklab")
    chroma = np.hypot(lab[:, 1], lab[:, 2])
    pool = ~is_dark(cells)
    if not pool.any():
        pool = np.ones_like(pool)
    return cells[int(np.where(pool, chroma, -1.0).argmax())][None, :].astype(np.float32)


@node("AccentNode", "Accent")
class AccentNode(BaseNode):
    """The cell of highest OKLCH chroma that is not dark (``hue_table.is_dark``), as it came in.

    When every cell is dark, the most colourful of them all. Taken from the newest
    picture, not smoothed. The input is read as ``HueHistogram`` reads it: a color payload
    of any model, or a plain N x 3 matrix taken as sRGB (clipped to 0..1, NaN read as 0).
    ``out`` (1 x 3 sRGB) is written on every pull once a picture has come, stamped with
    that picture's timestamp; nothing before. An empty picture writes nothing new.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 432; }
            node Reshape cells { components 3; connect capture; }
            node Accent sparkle { connect cells; }
            node ConsoleSink show { fps 1; connect sparkle; }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of an Accent node."""

        min_saturation: float = Field(
            MIN_SATURATION,
            ge=MIN_SATURATION_FLOOR,
            le=MIN_SATURATION_CEILING,
            description=(
                "OKLCH chroma over lightness under which a lit cell is neutral, and never the accent; "
                "give it HueHistogram's value so the two agree on what has colour"
            ),
        )

    inputs = PortGroup.inputs(
        input=InputPortSpec(
            ColorPayload, description="The picture's cells, N x 3 of any model; a plain N x 3 matrix is taken as sRGB"
        )
    )
    outputs = PortGroup.outputs(out=OutputPortSpec(RgbColorPayload, count=1))

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._topic = f"accent.{self.id}"
        self._last_stamp: float | None = None  # the timestamp of the last picture seen
        self._accent: NDArray[np.float32] | None = None  # the newest picture's accent, 1 x 3
        self._stamp = 0.0  # that picture's timestamp

    def update_config(self, config: Config) -> None:
        """Take a new ``min_saturation`` while running, from the next picture on."""
        self._apply_base_config(config)

    async def pull(self, tick: TickContext) -> None:
        """On a new picture, find its accent; then write it.

        Raises:
            ValueError: If the input is a plain matrix that is not N x 3.
        """
        frame = self.inputs.input.read()
        if frame is not None and frame.timestamp != self._last_stamp:
            self._last_stamp = frame.timestamp
            cells = picture_cells(frame.payload)
            if cells.shape[0]:
                self._accent = accent(cells)
                self._stamp = frame.timestamp
        if self._accent is not None:
            self.outputs.out.write(
                Frame(
                    topic=self._topic,
                    timestamp=self._stamp,
                    payload=RgbColorPayload(self._accent.copy()),
                    metadata=self._metadata,
                )
            )
