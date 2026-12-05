"""Random channel mapping transform node."""

from __future__ import annotations

from typing import Optional

import numpy as np
from numpy.typing import NDArray
from pydantic import Field

from rasl.color import ColorPayload
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.nodes._payload_utils import clone_payload_like
from rasl.signal import MatrixPayload


@node("RandomMapNode", "RandomMap")
class RandomMapNode(BaseNode):
    """Scatters the input's rows over the output at random, the same way on every frame.

    The mapping is drawn once, on the first frame, and kept. When the output has at most
    as many rows as the input (the default: as many), it is a shuffle: a random
    permutation drawn without replacement, so every input row lands on at most one
    output row (exactly one when the counts match). A ``Bands`` output fed through it
    keeps its proportions exactly: a band of 30% of the lights is still 30% of them, now
    at random places along the string. Only when more output rows than input rows are
    asked for is it drawn with replacement, each output row taking any input row (some
    rows then appear more often than others, and some may not appear at all).

    ``seed`` makes the mapping repeat from run to run; without it each start draws a new
    one.

    Example config:
        graph {
            node literal tints color:srgb [[1, 0.1, 0.1], [0.1, 0.1, 1]];
            node literal weights matrix [[3], [1]];
            node Bands stripes { count 530; blend 0; connect tints colors; connect weights shares; }
            node RandomMap shuffle { seed 7; connect stripes; }
        }
    """

    class Config(TransformNodeConfig):
        """Configuration for RandomMapNode."""

        channel_count: int | None = Field(
            None,
            ge=1,
            description="Number of output channels/elements; defaults to input count.",
        )
        seed: int | None = Field(
            None,
            description="Optional random seed for deterministic mappings.",
        )

    inputs = PortGroup.inputs(
        input=InputPortSpec((MatrixPayload, ColorPayload)),
    )
    outputs = PortGroup.outputs(out=OutputPortSpec(MatrixPayload, same_as="input"))

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._channel_override = config.channel_count
        self._input_count: Optional[int] = None
        self._output_count: Optional[int] = config.channel_count
        self._mapping: NDArray[np.int64] | None = None
        self._rng = np.random.default_rng(config.seed)

    async def pull(self, tick: TickContext) -> None:
        """Write the input's rows, picked through a fixed random index mapping, to ``out``.

        The mapping is drawn on the first frame: a permutation without replacement when
        ``channel_count`` is at most the input's row count, with replacement otherwise.
        The output has ``channel_count`` rows (the input's count by default) and the
        input's payload type (a color stays that color model). Writes nothing when the
        input has no frame.

        Raises:
            ValueError: The payload is empty, or its row count differs from the first frame's.
        """
        frame = self.inputs.input.read()
        if frame is None:
            return

        payload = frame.payload
        data = np.asarray(payload.data, dtype=np.float32)
        if data.ndim != 2:
            raise ValueError(f"Expected 2D payload data, got shape {data.shape!r}")

        input_count = data.shape[0]
        if input_count <= 0:
            raise ValueError("RandomMap requires payloads with at least one element")

        self._validate_input_count(input_count)
        self._ensure_mapping(input_count)
        assert self._mapping is not None  # For type checkers

        mapped = data[self._mapping, :]
        # The same kind of payload as came in: a color stays that color model
        new_payload = clone_payload_like(payload, mapped)
        self.outputs.out.write(frame.with_payload(new_payload))

    def _validate_input_count(self, input_count: int) -> None:
        if self._input_count is None:
            self._input_count = input_count
            return
        if input_count != self._input_count:
            raise ValueError(
                f"RandomMap input channel count changed from {self._input_count} to {input_count}"
            )

    def _ensure_mapping(self, input_count: int) -> None:
        if self._mapping is not None:
            return

        output_count = self._channel_override or input_count
        if output_count <= 0:
            raise ValueError("RandomMap channel_count must be positive")
        if input_count <= 0:
            raise ValueError("RandomMap requires at least one input channel")

        self._output_count = output_count
        if output_count <= input_count:  # a shuffle: each input row at most once
            self._mapping = self._rng.permutation(input_count)[:output_count].astype(np.int64)
        else:
            self._mapping = self._rng.integers(0, input_count, size=output_count, endpoint=False, dtype=np.int64)
