"""HueHistogram transform node: one picture in, its hue table out."""

from __future__ import annotations

from pydantic import Field

from rasl.color import ColorPayload
from rasl.color.hue_table import (
    MIN_SATURATION,
    MIN_SATURATION_CEILING,
    MIN_SATURATION_FLOOR,
    ROWS,
    TABLE_LAYOUT,
    HueTablePayload,
    measure,
    read_cells,
)
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame


@node("HueHistogramNode", "HueHistogram")
class HueHistogramNode(BaseNode):
    """Sums a picture's cells by hue into a hue table (``rasl.color.hue_table.measure``).

    Each cell is dark (largest sRGB channel under 0.11), neutral (lit, with OKLCH chroma
    under ``min_saturation`` times its lightness: grey, white, a faint tint) or coloured,
    in the hue bin of its OKLCH hue in turns (0..1 round the wheel): 360 bins, bin i for
    hues i/360 to (i + 1)/360 turn (``hue_table.HUE_BINNING``).

    The input is a color payload of any model, or a plain matrix of N x 3 rows taken as
    sRGB (``hue_table.read_cells``: NaN read as 0, values kept inside their own model). A new picture is one whose
    timestamp differs from the last one seen. ``out`` is written on every pull once a
    picture has come, stamped with that picture's timestamp, so a re-read of the same
    picture is not new to the nodes after this one; nothing is written before. An empty
    picture writes nothing new (the last table holds).

    A config reload takes a new ``min_saturation`` from the next picture on.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 432; }
            node Reshape cells { components 3; connect capture; }
            node HueHistogram table { min_saturation 0.07; connect cells; }
            node ConsoleSink show { fps 1; connect table; }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of a HueHistogram node."""

        min_saturation: float = Field(
            MIN_SATURATION,
            ge=MIN_SATURATION_FLOOR,
            le=MIN_SATURATION_CEILING,
            description=(
                "OKLCH chroma over lightness under which a lit cell counts as neutral (grey, white, a faint tint); "
                "at least 0.02, above 8-bit grey noise"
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
            HueTablePayload, count=ROWS, description=f"The picture's hue table ({TABLE_LAYOUT})"
        )
    )

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._min_saturation = float(config.min_saturation)
        self._topic = f"hue_histogram.{self.id}"
        self._last_stamp: float | None = None  # the timestamp of the last picture seen
        self._table: HueTablePayload | None = None  # the newest picture's table
        self._stamp = 0.0  # that picture's timestamp

    def update_config(self, config: Config) -> None:
        """Take a new ``min_saturation`` while running."""
        self._apply_base_config(config)
        self._min_saturation = float(config.min_saturation)

    async def pull(self, tick: TickContext) -> None:
        """On a new picture, measure it; then write its table to ``out``.

        Raises:
            ValueError: If the input is a plain matrix that is not N x 3.
        """
        frame = self.inputs.input.read()
        if frame is not None and frame.timestamp != self._last_stamp:
            self._last_stamp = frame.timestamp
            cells = read_cells(frame.payload)
            if cells.peak.shape[0]:
                self._table = measure(cells, self._min_saturation)
                self._stamp = frame.timestamp
        if self._table is not None:
            self.outputs.out.write(
                Frame(
                    topic=self._topic,
                    timestamp=self._stamp,
                    payload=self._table.detached(),
                    metadata=self._metadata,
                )
            )
