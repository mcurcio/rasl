"""HueStats transform node: the measurements a hue table holds, each on its own output."""

from __future__ import annotations

import numpy as np

from rasl.color import hue_table
from rasl.color.hue_table import DARK_PEAK, HUE_ROWS, ROWS, TABLE_LAYOUT, HueTablePayload
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame, MatrixPayload

_READINGS = {
    "brightness": (hue_table.brightness, 1.0),
    "dark": (hue_table.dark, 1.0),
    "neutral": (hue_table.neutral, 1.0),
    "coloured": (hue_table.coloured, 1.0),
    "dark_depth": (hue_table.dark_depth, DARK_PEAK),
    "saturation": (hue_table.saturation, None),
}
"""The 1 x 1 outputs: each with the reading of the table it writes and the top of its range (None: no top).

Every reading's range starts at 0; ``hues`` (each row 0..1) is written apart.
"""


@node("HueStatsNode", "HueStats")
class HueStatsNode(BaseNode):
    """Reads a hue table's measurements (``rasl.color.hue_table``): no formula of its own.

    Each output is a 1 x 1 matrix unless said otherwise:

    - ``brightness`` (0..1): the lit cells' mean largest sRGB channel; 0 when none is lit.
      Multiplying full-brightness colours by it gives lights at the level the screen
      shows them.
    - ``dark`` (0..1): the part of the picture that is dark.
    - ``neutral`` (0..1): the part that is lit and neutral.
    - ``coloured`` (0..1): the part that is coloured, so ``dark + neutral + coloured == 1``.
    - ``dark_depth`` (0..0.11): the dark cells' mean largest sRGB channel; 0 when none is dark.
    - ``saturation`` (>= 0): the coloured cells' chroma-weighted mean of chroma over lightness.
    - ``hues`` (360 x 1): the coloured cells' chroma share per 1/360 turn of hue (row i for
      hues i/360 to (i + 1)/360 turn), summing to the coloured part, so ``sum(hues) == coloured``.

    Each reading is clipped only to its own range. Every output is written on every pull once
    a table has come, stamped with the table's timestamp; nothing before. An output nothing
    reads costs nothing downstream.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 432; }
            node Reshape cells { components 3; connect capture; }
            node HueHistogram table { connect cells; }
            node HueStats stats { connect table; }
            node ConsoleSink level { fps 1; connect stats.brightness; }
        }
    """

    class Config(TransformNodeConfig):
        """No settings of its own."""

    inputs = PortGroup.inputs(
        input=InputPortSpec(
            HueTablePayload,
            count=ROWS,
            description=(
                f"Hue table ({TABLE_LAYOUT}). Reads n of every row, peak of rows 0-361, chroma and satw "
                "of rows 0-359"
            ),
        )
    )
    outputs = PortGroup.outputs(
        brightness=OutputPortSpec(
            MatrixPayload,
            components=1,
            count=1,
            description="1 x 1, 0..1: the lit cells' mean largest sRGB channel",
        ),
        dark=OutputPortSpec(MatrixPayload, components=1, count=1, description="1 x 1, 0..1: the dark part"),
        neutral=OutputPortSpec(
            MatrixPayload, components=1, count=1, description="1 x 1, 0..1: the lit neutral part"
        ),
        coloured=OutputPortSpec(
            MatrixPayload, components=1, count=1, description="1 x 1, 0..1: the coloured part"
        ),
        dark_depth=OutputPortSpec(
            MatrixPayload,
            components=1,
            count=1,
            description="1 x 1, 0..0.11: the dark cells' mean largest sRGB channel",
        ),
        saturation=OutputPortSpec(
            MatrixPayload,
            components=1,
            count=1,
            description="1 x 1, >= 0 (no upper limit): the coloured cells' chroma-weighted mean chroma over lightness",
        ),
        hues=OutputPortSpec(
            MatrixPayload,
            components=1,
            count=HUE_ROWS,
            description="360 x 1, each 0..1: the coloured cells' chroma share per 1/360 turn of hue, summing to coloured",
        ),
    )

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._topic = f"hue_stats.{self.id}"

    async def pull(self, tick: TickContext) -> None:
        """Write every measurement of the input's table; nothing before a table has come."""
        frame = self.inputs.input.read()
        if frame is None:
            return
        table = frame.payload
        assert isinstance(table, HueTablePayload)  # the port takes only hue tables

        def write(port: str, values: np.ndarray, top: float | None) -> None:
            """Write ``values`` (clipped to 0..``top``) as a column to ``port``, stamped with the table's timestamp."""
            data = np.clip(values, 0.0, top).astype(np.float32).reshape(-1, 1)
            getattr(self.outputs, port).write(
                Frame(
                    topic=self._topic,
                    timestamp=frame.timestamp,
                    payload=MatrixPayload(data),
                    metadata=self._metadata,
                )
            )

        for port, (reading, top) in _READINGS.items():
            write(port, np.array([reading(table)]), top)
        write("hues", hue_table.hues(table), 1.0)
