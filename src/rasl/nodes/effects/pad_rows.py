"""PadRows transform node: a matrix with rows of one value appended."""

from __future__ import annotations

from collections.abc import Mapping

from pydantic import Field

from rasl.graph import InputSize
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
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
        raise NotImplementedError

    def output_counts(self, inputs: Mapping[str, InputSize]) -> dict[str, InputSize]:
        """``out`` has the input's rows plus ``rows`` and its width, when the plan is built (None while unknown)."""
        raise NotImplementedError

    async def pull(self, tick: TickContext) -> None:
        """Write the input with the rows appended; nothing before it has a frame."""
        raise NotImplementedError
