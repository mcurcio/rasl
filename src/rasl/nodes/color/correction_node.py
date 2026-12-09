"""Color correction transform node.

This module provides ColorCorrectionNode, which applies per-LED-type
color corrections including gamma, saturation, brightness, and RGB
channel scaling. Corrections are applied in linear RGB space for
physically correct results, and the output is device levels for an LED
driver (a k x 3 ``LevelsPayload``, no colour model).

Pull-based: Reads input, applies correction, writes output.

Example config:
    node ColorCorrection warm_white {
        gamma 2.2;
        saturation 1.2;
        brightness 0.9;
        r_scale 1.0;
        g_scale 0.95;
        b_scale 0.85;  # Reduce blue for warmer output
        
        connect color_source;
    }
"""

from __future__ import annotations

import numpy as np
from pydantic import Field

from rasl.color import ColorPayload, LinearRgbColorPayload, as_model
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import LevelsPayload


@node("ColorCorrectionNode", "ColorCorrection")
class ColorCorrectionNode(BaseNode):
    """Transform node for per-LED-type color correction.

    Applies color corrections in linear RGB space for physically correct
    results. The correction pipeline is:
    
    1. Convert input to linear RGB (remove gamma), on the input side
    2. Apply RGB channel scaling (white balance / color temperature)
    3. Apply saturation adjustment
    4. Apply brightness scaling
    5. Clamp to 0..1 and apply the output gamma (``result ** (1 / gamma)``)

    All operations are performed in linear space except the final gamma
    encoding, which produces the output suitable for LED drivers.

    Output encoding for an LED driver is this node's purpose (``gamma`` is the
    "Output gamma curve"), so its output is converted by design. A power-curve
    result is no colour model, so ``out`` is device levels (a k x 3
    ``LevelsPayload``) at every gamma: gamma 1 gives the linear-light result.
    It is meant for SacnUniverse and DdpSink, which send device levels as they
    are, and for nodes that take any matrix. Every colour port (LifxSink,
    GoveeLight, Lift) and the Color node refuse it when the config loads: none
    of them could read it right. The input takes colours of any
    model; a plain k x 3 matrix is taken as sRGB, and a matrix of another width
    is refused when the graph is built.

    Example config:
        graph {
            node literal color_source color:srgb [[1, 0.8, 0.6]];

            # Warm white LED profile
            node ColorCorrection warm_leds {
                gamma 2.2;
                saturation 1.1;
                brightness 0.85;
                r_scale 1.0;
                g_scale 0.92;
                b_scale 0.78;
                
                connect color_source;
            }
            
            # Cool white LED profile  
            node ColorCorrection cool_leds {
                gamma 2.4;
                saturation 1.0;
                brightness 1.0;
                r_scale 0.95;
                g_scale 1.0;
                b_scale 1.05;
                
                connect color_source;
            }
        }
    """

    class Config(TransformNodeConfig):
        """Configuration for ColorCorrectionNode.
        
        Attributes:
            gamma: Output gamma (typical: 2.2 for sRGB, 2.4-2.8 for LEDs)
            saturation: Saturation multiplier (1.0 = unchanged, >1 = more vivid)
            brightness: Overall brightness multiplier (1.0 = unchanged)
            r_scale: Red channel multiplier for white balance
            g_scale: Green channel multiplier for white balance
            b_scale: Blue channel multiplier for white balance
            r_offset: Red channel offset (added after scaling)
            g_offset: Green channel offset (added after scaling)
            b_offset: Blue channel offset (added after scaling)
        """

        gamma: float = Field(2.2, ge=1.0, le=4.0, description="Output gamma curve")
        saturation: float = Field(1.0, ge=0.0, le=3.0, description="Saturation multiplier")
        brightness: float = Field(1.0, ge=0.0, le=2.0, description="Brightness multiplier")
        
        # RGB channel scaling (white balance)
        r_scale: float = Field(1.0, ge=0.0, le=2.0, description="Red channel scale")
        g_scale: float = Field(1.0, ge=0.0, le=2.0, description="Green channel scale")
        b_scale: float = Field(1.0, ge=0.0, le=2.0, description="Blue channel scale")
        
        # RGB channel offsets (black level adjustment)
        r_offset: float = Field(0.0, ge=-0.5, le=0.5, description="Red channel offset")
        g_offset: float = Field(0.0, ge=-0.5, le=0.5, description="Green channel offset")
        b_offset: float = Field(0.0, ge=-0.5, le=0.5, description="Blue channel offset")

    # Class-level ports
    inputs = PortGroup.inputs(
        input=InputPortSpec(ColorPayload, description="Colours of any model; a plain k x 3 matrix is taken as sRGB")
    )
    outputs = PortGroup.outputs(
        out=OutputPortSpec(
            LevelsPayload,
            count_of="input",
            components=3,
            description=(
                "k x 3 device levels for an LED driver (gamma-encoded, no colour model); "
                "DdpSink and SacnUniverse send them as they are, colour ports and Color refuse them"
            ),
        )
    )

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._gamma = config.gamma
        self._saturation = config.saturation
        self._brightness = config.brightness
        self._r_scale = config.r_scale
        self._g_scale = config.g_scale
        self._b_scale = config.b_scale
        self._r_offset = config.r_offset
        self._g_offset = config.g_offset
        self._b_offset = config.b_offset
        
        # Pre-compute scale array for vectorized operations
        self._rgb_scale = np.array(
            [self._r_scale, self._g_scale, self._b_scale],
            dtype=np.float32
        )
        self._rgb_offset = np.array(
            [self._r_offset, self._g_offset, self._b_offset],
            dtype=np.float32
        )

    async def pull(self, tick: TickContext) -> None:
        """Correct the input in linear light and write k x 3 device levels to ``out``.

        Writes nothing when ``input`` has no frame.

        Raises:
            PayloadCoercionError: (a ValueError) A plain matrix that is not k x 3.
        """
        frame = self.inputs.input.read()
        if frame is None:
            return

        # Step 1: Convert to linear RGB on the input side, one row per pixel
        rgb = np.array(as_model(frame.payload, LinearRgbColorPayload).data, dtype=np.float32)

        # Step 2: Apply RGB channel scaling (white balance)
        rgb = rgb * self._rgb_scale + self._rgb_offset
        
        # Step 3: Apply saturation adjustment (in linear space)
        if self._saturation != 1.0:
            # Compute luminance (Rec. 709 coefficients for linear RGB)
            luma = 0.2126 * rgb[:, 0] + 0.7152 * rgb[:, 1] + 0.0722 * rgb[:, 2]
            luma = luma[:, np.newaxis]  # Shape: (num_pixels, 1)
            
            # Lerp between grayscale and color
            rgb = luma + self._saturation * (rgb - luma)
        
        # Step 4: Apply brightness
        if self._brightness != 1.0:
            rgb = rgb * self._brightness
        
        # Step 5: Clamp to valid range before gamma
        rgb = np.clip(rgb, 0.0, 1.0)
        
        # Step 6: Apply output gamma
        if self._gamma != 1.0:
            rgb = np.power(rgb, 1.0 / self._gamma)
        
        # Device levels: gamma-encoded for the driver, no colour model
        self.outputs.out.write(frame.with_payload(LevelsPayload(rgb.astype(np.float32))))
