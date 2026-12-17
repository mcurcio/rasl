"""HueDistance transform node: how far apart two hue tables are."""

from __future__ import annotations

import numpy as np

from rasl.color.hue_table import ROWS, TABLE_LAYOUT, HueTablePayload, distance
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame, MatrixPayload


@node("HueDistanceNode", "HueDistance")
class HueDistanceNode(BaseNode):
    """The distance between two hue tables, ``a`` and ``b`` (``hue_table.distance``).

    The distance is symmetric: swapping ``a`` and ``b`` gives the same value. Its hue part is
    the circular earth mover's distance between the two hue distributions in turns / 0.5 (the
    farthest two hues are half a turn apart), weighted by the smaller coloured part. ``out`` is a
    1 x 1 matrix >= 0, written on every pull once ``a`` has a frame, stamped with the newer
    of ``a``'s and ``b``'s timestamps; it is 0 while ``b`` has no frame (a warm-up: a
    feedback loop's ``b`` has none on its first tick). For a still picture against its
    smoothed self it sees only capture noise; it does not grow with the frame rate or the
    cell count.

    Inside the shipped ``HueSmooth`` graph type, ``a`` is the newest picture's table and
    ``b`` HueSmooth's own output wired back; the distance, smoothed, is the drift that
    speeds the smoothing up.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 432; }
            node Reshape cells { components 3; connect capture; }
            node HueHistogram table { connect cells; }
            node Smooth shown { smooth_period 1s; connect table input; }
            node HueDistance change { connect table a; connect shown b; }
            node ConsoleSink show { fps 1; connect change; }
        }
    """

    class Config(TransformNodeConfig):
        """No settings of its own."""

    inputs = PortGroup.inputs(
        a=InputPortSpec(
            HueTablePayload,
            count=ROWS,
            description=f"A hue table ({TABLE_LAYOUT}). Reads n of every row and peak of rows 0-360",
        ),
        b=InputPortSpec(
            HueTablePayload,
            count=ROWS,
            description=f"The other hue table, read as a is; 0 out while it has no frame ({TABLE_LAYOUT})",
        ),
    )
    outputs = PortGroup.outputs(
        out=OutputPortSpec(
            MatrixPayload, components=1, count=1, description="1 x 1, >= 0: the distance; 0 for equal tables"
        )
    )

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._topic = f"hue_distance.{self.id}"

    async def pull(self, tick: TickContext) -> None:
        """Write the distance between ``a`` and ``b``, stamped with the newer frame; nothing before ``a`` has a frame."""
        frame = self.inputs.a.read()
        if frame is None:
            return
        other = self.inputs.b.read()
        value, stamp = 0.0, frame.timestamp
        if other is not None:
            stamp = max(stamp, other.timestamp)
            x, y = frame.payload, other.payload
            assert isinstance(x, HueTablePayload) and isinstance(
                y, HueTablePayload
            )  # the ports take only tables
            value = distance(x, y)
        self.outputs.out.write(
            Frame(
                topic=self._topic,
                timestamp=stamp,
                payload=MatrixPayload(np.array([[value]], dtype=np.float32)),
                metadata=self._metadata,
            )
        )
