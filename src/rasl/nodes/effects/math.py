"""Element-wise math operations transform node.

This module provides MathNode, which performs element-wise mathematical
operations between two input arrays or between an input and a constant.
"""

from __future__ import annotations

from collections.abc import Mapping
from typing import Literal

import numpy as np
from numpy.typing import NDArray
from pydantic import Field

from rasl.color import ColorPayload, as_model, clamp_to_model, difference
from rasl.graph import InputCountError, InputSize
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import FramePayload, MatrixPayload

Operation = Literal["multiply", "add", "subtract", "min", "max", "screen", "lerp"]


@node("MathNode", "Math")
class MathNode(BaseNode):
    """Transform node for element-wise math operations.

    Combines two inputs (a and b) using a configurable operation.
    If only one input is connected, the other can use a constant value.

    Operations:
        - multiply: a * b
        - add: a + b
        - subtract: a - b
        - min: min(a, b)
        - max: max(a, b)
        - screen: 1 - (1-a) * (1-b)  (additive blend)
        - lerp: a + (b - a) * mix  (linear interpolation)

    Colours: the output carries the colour model of the first of ``a`` and ``b`` that a model's type feeds
    (the plan fixes it when the graph is built: ``OutputPort.carries``), so OKLab times a number is OKLab. A
    colour operand of another model is converted to it on input; plain rows are numbers. The operations work
    value by value, except ``lerp``, which steps a hue column the short way round the hue wheel
    (``rasl.color.difference``). With ``clamp``, the result is clamped to the model's range (a hue wraps, OKLab
    ``a`` and ``b`` are unlimited), else to 0..1. A Bool or a hue table never sets the type.

    Example config:
        graph {
            node literal base_color matrix [[1.0, 0.5, 0.2]];
            node literal brightness matrix [[0.5, 0.5, 0.5]];
            node literal input matrix [[0.2, 0.2, 0.2]];

            node Math apply_brightness {
                operation multiply;
                connect base_color a;
                connect brightness b;
            }

            node Math add_offset {
                operation add;
                constant_b 0.1;
                connect input a;
            }
        }
    """

    class Config(TransformNodeConfig):
        """Configuration for MathNode."""

        operation: Operation = Field("multiply", description="Math operation to perform")
        constant_a: float | None = Field(None, description="Constant value for input a if not connected")
        constant_b: float | None = Field(None, description="Constant value for input b if not connected")
        mix: float = Field(0.5, ge=0.0, le=1.0, description="Mix factor for lerp operation")
        clamp: bool = Field(
            True,
            description="Keep the result inside the output's range: a colour's model range (hue wrapped, OKLab a and b unlimited), else 0..1",
        )

    inputs = PortGroup.inputs(
        a=InputPortSpec(MatrixPayload),
        b=InputPortSpec(MatrixPayload),
    )
    outputs = PortGroup.outputs(out=OutputPortSpec(MatrixPayload, same_as=("a", "b"), keeps="color"))

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._apply_settings(config)

    def update_config(self, config: Config) -> None:
        """Take every setting while running: operation, constant_a, constant_b, mix and clamp.

        Math holds no state, and its output's count and width do not depend on its settings, so no reload is refused.
        """
        self._apply_base_config(config)
        self._apply_settings(config)

    def _apply_settings(self, config: Config) -> None:
        """Take Math's own settings (at construction, and in ``update_config``)."""
        self._operation = config.operation
        self._constant_a = config.constant_a
        self._constant_b = config.constant_b
        self._mix = config.mix
        self._clamp = config.clamp

    async def pull(self, tick: TickContext) -> None:
        """Combine the two inputs element by element and write the result."""
        frame_a = self.inputs.a.read()
        frame_b = self.inputs.b.read()
        carried = self.outputs.out.carries
        model_type = carried if getattr(carried, "model_name", None) is not None else None
        a = None if frame_a is None else self._numbers(frame_a.payload, model_type)
        b = None if frame_b is None else self._numbers(frame_b.payload, model_type)

        # A constant stands in for an input that is not there, at the other's shape
        if a is None and self._constant_a is not None and b is not None:
            a = np.full_like(b, self._constant_a)
        if b is None and self._constant_b is not None and a is not None:
            b = np.full_like(a, self._constant_b)

        # Need at least one real input
        if a is None and b is None:
            return

        # If only one input, use it as both (for unary-like operations)
        if a is None:
            a = b
        if b is None:
            b = a
        assert a is not None and b is not None

        a, b = self._align(a, b)
        model = None if model_type is None else model_type.model_name
        result = self._apply_operation(a, b, model)

        if self._clamp:
            result = clamp_to_model(result, model) if model is not None else np.clip(result, 0.0, 1.0)

        frame = frame_a if frame_a is not None else frame_b
        assert frame is not None
        result = result.astype(np.float32, copy=False)
        self.outputs.out.write(
            frame.with_payload(MatrixPayload(result) if model_type is None else model_type(result))
        )

    @staticmethod
    def _numbers(payload: FramePayload, model_type: type[ColorPayload] | None) -> NDArray[np.float32]:
        """An operand's numbers: a colour read in the carried model (converted on input), plain rows as they are."""
        if model_type is not None and isinstance(payload, ColorPayload):
            payload = as_model(payload, model_type)
        return np.asarray(payload, dtype=np.float32)

    def output_counts(self, inputs: Mapping[str, InputSize]) -> dict[str, InputSize]:
        """The output's element count, when the plan is built (owner, 2026-11-21).

        Also its width: the wider input's. The connected input's count when only one is connected (the other being a
        constant, or the same input); with both, they must be equal or one of them 1
        (broadcast), and the output has the larger.

        Raises:
            InputCountError: On ``b``, when both are connected with other counts, neither 1.
        """
        a, b = inputs["a"].count, inputs["b"].count
        # The output is as wide as the wider input (one column broadcasts against several)
        widths = [w for w in (inputs["a"].components, inputs["b"].components) if w is not None]
        width = max(widths) if widths else None
        if a is None or b is None:
            return {"out": InputSize(a if b is None else b, width)}
        if a != b and 1 not in (a, b):
            raise InputCountError(
                "b",
                f"Math inputs must have one element count, or one of them 1, got a={a}, b={b}",
            )
        return {"out": InputSize(max(a, b), width)}

    @staticmethod
    def _align(
        a: NDArray[np.float32], b: NDArray[np.float32]
    ) -> tuple[NDArray[np.float32], NDArray[np.float32]]:
        """Bring two inputs to one shape.

        Equal shapes are used as they are. Shapes numpy can broadcast (one
        column against several, one row against many) are broadcast. Otherwise
        the smaller input is repeated to fill the larger one's shape.
        """
        if a.shape == b.shape:
            return a, b
        try:
            broadcast_a, broadcast_b = np.broadcast_arrays(a, b)
            return broadcast_a, broadcast_b
        except ValueError:
            if a.size < b.size:
                return np.resize(a, b.shape), b
            return a, np.resize(b, a.shape)

    def _apply_operation(
        self, a: NDArray[np.float32], b: NDArray[np.float32], model: str | None = None
    ) -> NDArray[np.float32]:
        """Apply the configured operation."""
        op = self._operation

        if op == "multiply":
            return a * b
        elif op == "add":
            return a + b
        elif op == "subtract":
            return a - b
        elif op == "min":
            return np.minimum(a, b)
        elif op == "max":
            return np.maximum(a, b)
        elif op == "screen":
            # Screen blend: 1 - (1-a) * (1-b)
            return 1.0 - (1.0 - a) * (1.0 - b)
        elif op == "lerp":
            # Linear interpolation: a + (b - a) * mix, a hue the short way round
            return a + difference(b, a, model) * self._mix
        else:
            # Default to multiply
            return a * b
