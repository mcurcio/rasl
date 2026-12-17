"""Accent transform node: a picture's single most colourful coloured cell."""

from __future__ import annotations

import numpy as np
from numpy.typing import NDArray
from pydantic import Field

from rasl.color import ColorPayload, OklabColorPayload
from rasl.color.hue_table import (
    MIN_SATURATION,
    MIN_SATURATION_CEILING,
    MIN_SATURATION_FLOOR,
    Cells,
    is_coloured,
    read_cells,
)
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame


def accent(cells: Cells, min_saturation: float) -> NDArray[np.float32]:
    """1 x 3 OKLab: the coloured cell (``hue_table.is_coloured``) of highest OKLCH chroma, as read; [[0, 0, 0]] when none is coloured.

    Args:
        cells: The picture's cells (``hue_table.read_cells``; any N, 0 included).
        min_saturation: Chroma over lightness under which a lit cell is neutral, > 0.
    """
    pool = is_coloured(cells, min_saturation)
    if not pool.any():
        return np.zeros((1, 3), dtype=np.float32)
    chroma = np.hypot(cells.lab[:, 1], cells.lab[:, 2])
    return cells.lab[int(np.where(pool, chroma, -1.0).argmax())][None, :].astype(np.float32)


@node("AccentNode", "Accent")
class AccentNode(BaseNode):
    """The coloured cell of highest OKLCH chroma, in OKLab; black when no cell is coloured.

    A cell is coloured by the same test ``HueHistogram`` sorts cells by
    (``hue_table.is_coloured``: not dark, OKLCH chroma at least ``min_saturation`` times its
    lightness), so with the same ``min_saturation`` the accent is black exactly when the
    picture's table has no coloured part: an all-neutral or all-dark picture never gets a
    made-up grey accent. Taken from the newest picture, not smoothed. The input is read as
    ``HueHistogram`` reads it (``hue_table.read_cells``): a color payload of any model, or a
    plain N x 3 matrix taken as sRGB, each NaN read as 0 and the rows kept inside their own
    model. An OKLab picture is read as it is, so its accent is one of its own rows. ``out`` (1 x 3 OKLab) is written on every pull
    once a picture has come, stamped with that picture's timestamp; nothing before. An
    empty picture writes nothing new. A config reload takes a new ``min_saturation`` from
    the next picture on.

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
                "beside a HueHistogram, set both from one graph-type param (as Palette does) so they agree on what has colour"
            ),
        )

    inputs = PortGroup.inputs(
        input=InputPortSpec(
            ColorPayload,
            description="The picture's cells, N x 3 of any model; a plain N x 3 matrix is taken as sRGB",
        )
    )
    outputs = PortGroup.outputs(
        out=OutputPortSpec(
            OklabColorPayload,
            count=1,
            description="1 x 3 OKLab: the most colourful coloured cell; black when none is coloured",
        )
    )

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._min_saturation = float(config.min_saturation)
        self._topic = f"accent.{self.id}"
        self._last_stamp: float | None = None  # the timestamp of the last picture seen
        self._accent: NDArray[np.float32] | None = None  # the newest picture's accent, 1 x 3
        self._stamp = 0.0  # that picture's timestamp

    def update_config(self, config: Config) -> None:
        """Take a new ``min_saturation`` while running, from the next picture on."""
        self._apply_base_config(config)
        self._min_saturation = float(config.min_saturation)

    async def pull(self, tick: TickContext) -> None:
        """On a new picture, find its accent; then write it.

        Raises:
            ValueError: If the input is a plain matrix that is not N x 3.
        """
        frame = self.inputs.input.read()
        if frame is not None and frame.timestamp != self._last_stamp:
            self._last_stamp = frame.timestamp
            cells = read_cells(frame.payload)
            if cells.peak.shape[0]:
                self._accent = accent(cells, self._min_saturation)
                self._stamp = frame.timestamp
        if self._accent is not None:
            self.outputs.out.write(
                Frame(
                    topic=self._topic,
                    timestamp=self._stamp,
                    payload=OklabColorPayload(self._accent.copy()),
                    metadata=self._metadata,
                )
            )
