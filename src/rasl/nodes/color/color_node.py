"""Universal color conversion node.

This module provides ColorNode, a configurable transform node that converts
between color spaces using the colour-science library. OKLCH is the default
output model for perceptually uniform color mixing.

Pull-based: Reads input, converts color model, writes output.

Example config:
    node Color mixer {}           # Default: oklch output
    node Color toRgb rgb {}       # Output sRGB ('rgb' means sRGB; linear light is 'linear')
    node Color toHsl hsl {}       # Output HSL
"""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from typing import Any, Literal

import numpy as np

from rasl.color import (
    ColorPayload,
    HsbkColorPayload,
    HslColorPayload,
    LinearRgbColorPayload,
    OkhslColorPayload,
    OkhsvColorPayload,
    OklabColorPayload,
    OklchColorPayload,
    Rec709RgbPrimeColorPayload,
    RgbColorPayload,
    RgbwColorPayload,
)
from rasl.graph import InputSize
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import LevelsPayload, MatrixPayload

# Map model names to payload classes
FRAME_CLASSES: dict[str, type[ColorPayload]] = {
    "oklch": OklchColorPayload,
    "oklab": OklabColorPayload,
    "okhsl": OkhslColorPayload,
    "okhsv": OkhsvColorPayload,
    "hsbk": HsbkColorPayload,
    "srgb": RgbColorPayload,
    "rgbw": RgbwColorPayload,
    "rgb": RgbColorPayload,
    "hsl": HslColorPayload,
    "linear": LinearRgbColorPayload,
    "rec709": Rec709RgbPrimeColorPayload,
    "rec709_rgb_prime": Rec709RgbPrimeColorPayload,
}

# Valid model names for config validation
ColorModel = Literal[
    "oklch",
    "oklab",
    "okhsl",
    "okhsv",
    "hsbk",
    "srgb",
    "rgbw",
    "rgb",
    "hsl",
    "linear",
    "rec709",
    "rec709_rgb_prime",
]


@node("ColorNode", "Color")
class ColorNode(BaseNode):
    """Universal color space converter.

    Converts any input to the specified color model.

    The color model can be specified as a positional argument in the config:
        node Color mixer {}           # Default: oklch output
        node Color toRgb rgb {}       # Output sRGB ('rgb' means sRGB; linear light is 'linear')
        node Color toHsl hsl {}       # Output HSL

    Or as a config property:
        node Color toRgb { model srgb; }

    Attributes:
        inputs: Single 'color' port: a color of any model, converted; a plain matrix,
            labelled with the model as it is. Device levels (``LevelsPayload``) are refused
            when the graph is built: no model reads them right.
        outputs: Single 'color' port emitting the converted color payload.
    """

    class Config(TransformNodeConfig):
        """Configuration for ColorNode.

        Attributes:
            model: Target color model (required).
        """

        model: ColorModel  # type: ignore[assignment]

        @classmethod
        def from_positional(cls, words: Sequence[str], written: Sequence[str]) -> dict[str, Any]:
            """``node Color <name> <model>``: the one value is the output model."""
            if len(words) > 1:
                raise ValueError(
                    f"a Color node takes one value after its name, the color model (got {len(words)})"
                )
            return {"model": words[0]} if words else {}

    # Class-level ports
    inputs = PortGroup.inputs(color=InputPortSpec(MatrixPayload, refuses=(LevelsPayload,)))
    outputs = PortGroup.outputs(color=OutputPortSpec(ColorPayload))

    def __init__(self, config: Config) -> None:
        """Initialize the ColorNode.

        Args:
            config: Validated configuration with target model.
        """
        super().__init__(config)
        self._model = config.model
        self._frame_cls = self._frame_class_for(self._model)
        # A plain single-column matrix is regrouped into this model's elements, so its
        # values must divide by the model's width (checked at load when known). A plain
        # matrix of other widths must already be as wide as the model (checked per frame)
        width = getattr(self._frame_cls, "components", None)
        # A plain matrix is labelled with this model, as it is: device levels (ColorCorrection's)
        # are no colour in any model, so they are refused rather than mislabelled
        self.inputs = PortGroup.inputs(
            color=InputPortSpec(
                MatrixPayload,
                values_multiple_of=width if isinstance(width, int) else None,
                refuses=(LevelsPayload,),
            )
        )
        # The output declares its model's own type, so a port that takes only some models
        # (rgb|oklab) judges it when the graph is built
        self.outputs = PortGroup.outputs(color=OutputPortSpec(self._frame_cls))

    def output_counts(self, inputs: Mapping[str, InputSize]) -> dict[str, int | None]:
        """The output's element count, when the plan is built: the input's, or, for a
        plain single-column matrix regrouped into this model's elements, its values divided
        by the model's width."""
        size = inputs["color"]
        width = getattr(self._frame_cls, "components", None)
        if size.count is None:
            return {"color": None}
        if size.components == 1 and isinstance(width, int) and width > 1:
            return {"color": size.count // width}
        return {"color": size.count}

    @staticmethod
    def _frame_class_for(model: str) -> type[ColorPayload]:
        cls = FRAME_CLASSES.get(model)
        if cls is None:
            raise ValueError(f"Unsupported color model '{model}'")
        return cls

    async def pull(self, tick: TickContext) -> None:
        """Read input, convert color model, write output."""
        frame = self.inputs.color.read()
        if frame is None:
            return

        payload = frame.payload

        target_frame_cls = self._frame_cls
        target_model = self._model

        # Convert via payload API (type-driven)
        if isinstance(payload, ColorPayload):
            out_payload = (
                payload if isinstance(payload, target_frame_cls) else payload.to_model(target_frame_cls)
            )
        else:
            arr = np.asarray(payload, dtype=np.float32)
            try:
                out_payload = target_frame_cls(arr, encoding=target_model)
            except TypeError:
                out_payload = target_frame_cls(arr)

        out = frame.with_payload(out_payload)
        if np.may_share_memory(np.asarray(out_payload), np.asarray(payload)):
            # Still the input's data: detach it, as a node passing on data it did not
            # build must (rasl-pd0.12)
            out = out.detach()
        self.outputs.color.write(out)
