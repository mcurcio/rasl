"""Lift transform node: colours raised to full brightness, hue and saturation kept."""

from __future__ import annotations

import numpy as np
from numpy.typing import NDArray

from rasl.color import ColorPayload, OklabColorPayload, RgbColorPayload, convert
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame, FramePayload

_PROBE_LIGHTNESS = 0.1
"""OKLab lightness every colour is scaled to before it is converted to sRGB.

Scaling an OKLab colour by k scales its linear light by k cubed, so the scale is free.
At L 0.1 the largest linear channel of any colour inside the sRGB gamut is far under 1,
so the clip in ``convert`` removes only negative (out of gamut) channels, never one
above 1.
"""

_EPS = 1e-9


def full_brightness(lab: NDArray[np.float64]) -> NDArray[np.float32]:
    """sRGB rows of the OKLab colours ``lab`` (k x 3), each scaled so its largest channel is 1.

    The scaling is done in linear light, so a colour inside the sRGB gamut keeps its OKLCH
    hue and its ratio of chroma to lightness; negative (out of gamut) linear channels are
    clipped to 0 first. A row with L <= 0, or holding NaN, comes out black.
    """
    lab = np.asarray(lab, dtype=np.float64).reshape(-1, 3)
    out = np.zeros(lab.shape, dtype=np.float32)
    lit = np.isfinite(lab).all(axis=1) & (np.nan_to_num(lab[:, 0]) > 0.0)
    if not lit.any():
        return out
    rows = lab[lit]
    probe = rows / rows[:, :1] * _PROBE_LIGHTNESS
    linear = convert(convert(probe.astype(np.float32), "oklab", "srgb"), "srgb", "linear").astype(np.float64)
    peak = linear.max(axis=1, keepdims=True)
    out[lit] = convert((linear / np.maximum(peak, _EPS)).astype(np.float32), "linear", "srgb")
    out[np.flatnonzero(lit)[peak[:, 0] <= _EPS]] = 0.0  # no light left once out-of-gamut channels are cut
    return out


def _as_oklab(payload: FramePayload) -> NDArray[np.float64]:
    """The colours of ``payload`` as OKLab rows, NaN kept; a plain matrix is taken as sRGB.

    Raises:
        ValueError: If a plain matrix is not k x 3.
    """
    if isinstance(payload, OklabColorPayload):
        return np.asarray(payload, dtype=np.float64)
    if isinstance(payload, ColorPayload):
        data = np.asarray(payload, dtype=np.float32)
        lab = np.asarray(payload.to_model(OklabColorPayload), dtype=np.float64)
    else:
        data = np.asarray(payload, dtype=np.float32)
        if data.ndim != 2 or data.shape[1] != 3:
            raise ValueError(f"Lift takes k x 3 sRGB rows, got shape {data.shape!r}")
        lab = convert(np.nan_to_num(data, nan=0.0), "srgb", "oklab").astype(np.float64)
    lab[~np.isfinite(data).all(axis=1)] = np.nan
    return lab


@node("LiftNode", "Lift")
class LiftNode(BaseNode):
    """Scales each colour until its largest sRGB channel is 1: the same light, at full brightness.

    The scaling is done in linear light with no clip above 1, so a colour inside the sRGB
    gamut keeps its OKLCH hue and its chroma over lightness exactly. The one clip:
    negative (out of gamut) linear channels go to 0 first, which can move the hue a
    little. A black row (every channel 0, or L = 0), and a row holding NaN, comes out black.

    The input is a color payload of any model, or a plain k x 3 matrix taken as sRGB; the
    output is k x 3 sRGB, written whenever the input has a frame, stamped with its timestamp.

    Example config:
        graph {
            node literal dim color:srgb [[0.2, 0.1, 0.05], [0, 0, 0]];
            node Lift full { connect dim; }
            node ConsoleSink show { fps 1; connect full; }
        }
    """

    class Config(TransformNodeConfig):
        """No settings of its own."""

    inputs = PortGroup.inputs(
        input=InputPortSpec(
            ColorPayload, description="Colours, k x 3 of any model; a plain k x 3 matrix is taken as sRGB"
        )
    )
    outputs = PortGroup.outputs(out=OutputPortSpec(RgbColorPayload, count_of="input"))

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._topic = f"lift.{self.id}"

    async def pull(self, tick: TickContext) -> None:
        """Write the input's colours at full brightness; nothing when it has no frame.

        Raises:
            ValueError: If the input is a plain matrix that is not k x 3.
        """
        frame = self.inputs.input.read()
        if frame is None:
            return
        self.outputs.out.write(
            Frame(
                topic=self._topic,
                timestamp=frame.timestamp,
                payload=RgbColorPayload(full_brightness(_as_oklab(frame.payload))),
                metadata=self._metadata,
            )
        )
