"""SelectColumns transform node: chosen columns of a matrix, as a plain matrix."""

from __future__ import annotations

from collections.abc import Mapping
from typing import Annotated

import numpy as np
from pydantic import Field

from rasl.graph import InputCountError, InputSize
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import MatrixPayload

_OUT = "R x len(columns): the chosen columns"


@node("SelectColumnsNode", "SelectColumns")
class SelectColumnsNode(BaseNode):
    """Takes chosen columns of every row, in the order given (numpy ``take(axis=1)``). No state.

    ``out`` is R x len(``columns``), a plain matrix: a new layout, so the input's type is
    dropped (a hue table's ``n`` column is a plain R x 1 matrix). A column may be taken more
    than once. Each index is checked against the input's width when the plan is built, where
    that width is known, else on each frame.

    Computed on every pull once the input has a frame, stamped with its timestamp. Any
    setting change rebuilds the node (it holds no state).

    Example config:
        graph {
            node literal m matrix [[1, 2, 3], [4, 5, 6]];
            node SelectColumns pick { columns [2, 0]; connect m; }
            node ConsoleSink show { fps 1; connect pick; }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of a SelectColumns node."""

        columns: list[Annotated[int, Field(ge=0)]] = Field(
            ..., min_length=1, description="Column indices to take, in output order (0 is the first)"
        )

    inputs = PortGroup.inputs(input=InputPortSpec(MatrixPayload, description="R x C matrix of any type"))
    outputs = PortGroup.outputs(out=OutputPortSpec(MatrixPayload, count_of="input", description=_OUT))

    def __init__(self, config: Config) -> None:
        """Take the columns; ``out`` declares their count as its width."""
        super().__init__(config)
        self._columns = np.asarray(config.columns, dtype=np.intp)
        self.outputs = PortGroup.outputs(
            out=OutputPortSpec(
                MatrixPayload, count_of="input", components=len(config.columns), description=_OUT
            )
        )

    def output_counts(self, inputs: Mapping[str, InputSize]) -> dict[str, InputSize]:
        """Check the columns against the input's width when the plan is built; ``out``'s size is declared.

        Raises:
            InputCountError: On ``input``, when its width is known and a column is not under it.
        """
        size = inputs.get("input")
        width = None if size is None else size.components
        if width is not None and int(self._columns.max()) >= width:
            raise InputCountError("input", f"SelectColumns {self.id}: {self._why(width)}")
        return {"out": InputSize(None if size is None else size.count, int(self._columns.size))}

    def _why(self, width: int) -> str:
        """What is wrong with the columns for an input ``width`` wide."""
        return f"columns {self._columns.tolist()} reach past the input's {width} columns (0..{width - 1})"

    async def pull(self, tick: TickContext) -> None:
        """Write the chosen columns of the input's frame; nothing before it has one.

        Raises:
            ValueError: If a column is not under the frame's width (a width the graph could
                not check when it was built).
        """
        frame = self.inputs.input.read()
        if frame is None:
            return
        data = frame.payload.data
        if int(self._columns.max()) >= data.shape[1]:
            raise ValueError(f"SelectColumns {self.id}: {self._why(int(data.shape[1]))}")
        self.outputs.out.write(frame.with_payload(MatrixPayload(np.take(data, self._columns, axis=1))))
