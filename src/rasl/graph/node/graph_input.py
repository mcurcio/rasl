"""The plan node an input port of a node of a graph type runs as (rasl-e1a.4).

A node of a graph type (``graph Blend { input a; ... }``) is expanded at build into its
type's nodes (``rasl.config.expand``). Each of its input ports becomes one plan node,
``<node>/<input>`` (``tint/a``): what the outside ``connect`` lines fill, with their rows,
slices and repeats, and what the type's inner lines read by the input's name.

The class is not registered (no ``@node``), so no config can name it: only the config
builder makes one.
"""

from __future__ import annotations

from rasl.graph.node.base import BaseNode
from rasl.graph.node.config import TransformNodeConfig
from rasl.graph.node.tick import TickContext
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import FramePayload, MatrixPayload


class GraphInputNode(BaseNode):
    """An input port of a node of a graph type: a pass-through plan node `<node>/<input>`.

    One input ``in`` (any payload type; its element count is what its edges supply), one
    output ``out`` that passes on the frame it receives (``same_as="in"``: typed as what
    feeds ``in``, with its element count). It declares a matrix, so its rows are counted
    like any matrix output's; that is also its type when nothing feeds it.
    """

    class Config(TransformNodeConfig):
        """No settings: only the plan id."""

    inputs = PortGroup.inputs(**{"in": InputPortSpec(FramePayload)})
    outputs = PortGroup.outputs(out=OutputPortSpec(MatrixPayload, same_as="in"))

    async def pull(self, tick: TickContext) -> None:
        """Write the frame ``in`` received to ``out``, its values unchanged (over a copy of
        its data, since this node did not build it); nothing when it has none."""
        port = self.inputs.get("in")
        frame = port.read() if port is not None else None
        if frame is not None:
            self.outputs.out.write(frame.detach())
