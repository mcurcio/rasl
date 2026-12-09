"""PadRows transform node: a matrix with rows of one value appended."""

from __future__ import annotations

from collections.abc import Mapping

import numpy as np
from pydantic import Field

from rasl.graph import InputSize
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.nodes._payload_utils import clone_payload_like
from rasl.signal import MatrixPayload


@node("PadRowsNode", "PadRows")
class PadRowsNode(BaseNode):
    """Appends ``rows`` rows filled with ``value`` (numpy ``pad(mode="constant")`` after the last row). No state.

    ``out`` keeps the input's type and width where that type accepts the padded data, else
    the nearest base that does (``rasl.nodes._payload_utils.clone_payload_like``): OKLab stays
    OKLab, where 0 is black; a hue table becomes a plain matrix. Its count is the input's
    plus ``rows`` (the ``output_counts`` hook gives it; the type follows ``same_as``).

    Computed on every pull once the input has a frame, stamped with its timestamp. Any
    setting change rebuilds the node (it holds no state).

    Example config (an off row, black, after two colours):
        graph {
            node literal colours color:oklab [[0.7, 0.1, 0.05], [0.5, -0.05, -0.1]];
            node PadRows padded { rows 1; connect colours; }
            node Lift lift { connect padded; }
            node ConsoleSink show { fps 1; connect lift; }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of a PadRows node."""

        rows: int = Field(1, ge=1, le=4096, description="Rows appended after the input's last row")
        value: float = Field(0.0, allow_inf_nan=False, description="The value of every appended entry")

    inputs = PortGroup.inputs(input=InputPortSpec(MatrixPayload, description="R x C matrix of any type"))
    outputs = PortGroup.outputs(
        out=OutputPortSpec(
            MatrixPayload, same_as="input", description="(R + rows) x C: the input, then the appended rows"
        )
    )

    def __init__(self, config: Config) -> None:
        """Take the settings."""
        super().__init__(config)
        self._rows = int(config.rows)
        self._value = float(config.value)

    def output_counts(self, inputs: Mapping[str, InputSize]) -> dict[str, InputSize]:
        """``out`` has the input's rows plus ``rows`` and its width, when the plan is built (None while unknown)."""
        size = inputs.get("input")
        if size is None:
            return {"out": InputSize(None, None)}
        return {"out": InputSize(None if size.count is None else size.count + self._rows, size.components)}

    async def pull(self, tick: TickContext) -> None:
        """Write the input with the rows appended; nothing before it has a frame."""
        frame = self.inputs.input.read()
        if frame is None:
            return
        data = frame.payload.data
        padded = np.concatenate([data, np.full((self._rows, data.shape[1]), self._value, dtype=data.dtype)])
        self.outputs.out.write(frame.with_payload(clone_payload_like(frame.payload, padded)))
