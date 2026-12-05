"""HueDistance transform node: how far apart two hue tables are."""

from __future__ import annotations

import numpy as np

from rasl.color.hue_table import ROWS, HueTablePayload, distance
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame, MatrixPayload


@node("HueDistanceNode", "HueDistance")
class HueDistanceNode(BaseNode):
    """The distance between the newest picture's table and the one shown (``hue_table.distance``).

    ``out`` is a 1 x 1 matrix >= 0, stamped with ``input``'s timestamp, written on every
    pull once ``input`` has a frame; 0 while ``shown`` has none. For a still picture it
    sees only capture noise; it does not grow with the frame rate or the cell count.

    Inside the shipped ``HueSmooth`` graph type, ``shown`` is HueSmooth's own output wired
    back, and the distance, smoothed, is the drift that speeds the smoothing up.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 432; }
            node Reshape cells { components 3; connect capture; }
            node HueHistogram table { connect cells; }
            node Smooth shown { smooth_period 1s; connect table input; }
            node HueDistance change { connect table input; connect shown shown; }
            node ConsoleSink show { fps 1; connect change; }
        }
    """

    class Config(TransformNodeConfig):
        """No settings of its own."""

    inputs = PortGroup.inputs(
        input=InputPortSpec(HueTablePayload, count=ROWS, description="The newest picture's table"),
        shown=InputPortSpec(HueTablePayload, count=ROWS, description="The table shown"),
    )
    outputs = PortGroup.outputs(out=OutputPortSpec(MatrixPayload, components=1, count=1))

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._topic = f"hue_distance.{self.id}"

    async def pull(self, tick: TickContext) -> None:
        """Write the distance from ``input`` to ``shown``; nothing before ``input`` has a frame."""
        frame = self.inputs.input.read()
        if frame is None:
            return
        shown = self.inputs.shown.read()
        value = 0.0
        if shown is not None:
            x, y = frame.payload, shown.payload
            assert isinstance(x, HueTablePayload) and isinstance(y, HueTablePayload)  # the ports take only tables
            value = distance(x, y)
        self.outputs.out.write(
            Frame(
                topic=self._topic,
                timestamp=frame.timestamp,
                payload=MatrixPayload(np.array([[value]], dtype=np.float32)),
                metadata=self._metadata,
            )
        )
