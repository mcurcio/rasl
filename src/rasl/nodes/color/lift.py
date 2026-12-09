"""Lift transform node: colours scaled to a brightness level in their own model, hue and saturation kept."""

from __future__ import annotations

from typing import Final

import numpy as np
from numpy.typing import NDArray

from rasl.color import LIGHT_MODELS, ColorPayload, peak_light, scale_light, srgb_decode
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.nodes._payload_utils import clone_payload_like
from rasl.signal import Frame, MatrixPayload, get_payload_type


def _model_type(model: str) -> type[ColorPayload]:
    """The registered colour type of ``model`` (``color:<model>``)."""
    cls = get_payload_type(f"color:{model}")
    assert isinstance(cls, type) and issubclass(cls, ColorPayload)  # rasl.color registers every model
    return cls


LIFT_TYPES: Final[tuple[type[ColorPayload], ...]] = tuple(_model_type(model) for model in sorted(LIGHT_MODELS))
"""The registered type of each model in rasl.color.LIGHT_MODELS, sorted by model name (linear, oklab, oklch,
rec709_rgb_prime, srgb): the models whose light Lift scales in their own space. Derived, never listed by hand."""

_NO_LIGHT: Final = 1e-7
"""Largest linear channel at or under which a row has no light: float32 rounding of black, never a colour.

A Rec. 709 black row (code 16, 16/255 in float32) reads 9.6e-10, not 0; the darkest 8-bit sRGB colour reads
3e-4, and the darkest 16-bit one 1.2e-6. Scaling float32 noise up to the level would light a black row grey.
"""


def lift(color: ColorPayload, level: float) -> NDArray[np.float32]:
    """``color``'s rows (k x 3, its own model), each scaled in linear light so its largest sRGB channel is ``level``.

    ``level`` is clipped to 0..1 (NaN read as 0). Each row's factor is ``srgb_decode(level) / peak_light(color)``;
    a row with no light (peak at or under ``_NO_LIGHT``, float32 rounding of 0), or holding NaN, gets factor 0,
    with its NaN values read as 0 first, so it comes out as the model's black (Rec. 709: 16/255). The result is ``scale_light(color, factor)``: exact (OKLab is
    homogeneous of degree 1/3 in linear light, so the OKLCH hue and C/L are kept), with no clip: an
    out-of-gamut colour keeps its hue and its negative linear channels, scaled; the sink clips.

    Raises:
        TypeError: If ``color``'s model is not in ``LIGHT_MODELS``.
    """
    target = 0.0 if np.isnan(level) else float(np.clip(level, 0.0, 1.0))
    rows = np.asarray(color.data)
    dead = ~np.isfinite(rows).all(axis=1)
    if dead.any():
        clean = clone_payload_like(color, np.where(np.isfinite(rows), rows, 0.0).astype(np.float32))
        assert isinstance(clean, ColorPayload)  # a colour type takes any finite rows
        color = clean
    peak = peak_light(color)
    lit = ~dead & (peak > _NO_LIGHT)
    factor = np.zeros(peak.shape, dtype=np.float64)
    factor[lit] = float(srgb_decode(target)) / peak[lit]
    return scale_light(color, factor)


@node("LiftNode", "Lift")
class LiftNode(BaseNode):
    """Scales each colour so its largest sRGB channel is ``level``: the same colour, at a given brightness.

    The scaling is done in linear light, in the colour's own model, with no clip, so a colour lifted to its
    own brightness gives back that colour, and a colour inside the sRGB gamut keeps its OKLCH hue and its
    chroma over lightness exactly. An out-of-gamut colour keeps its hue and its negative channels (scaled);
    the sink clips. A black row (no light, or L = 0), and a row holding NaN, comes out as the model's black.

    The input is colours of sRGB, linear, Rec. 709, OKLab or OKLCH (``LIFT_TYPES``), the models whose light
    scales exactly in their own space, and the output is in the same model. Another model, or a plain
    matrix, is refused when the graph is built: convert it with a Color node first. ``level`` (1 x 1, 0..1)
    is the largest sRGB channel each colour is scaled to; with nothing feeding it, or no frame on it, it is 1
    (full brightness). A ``connect`` that names no port feeds ``input``. The output is written whenever the
    input has a frame, stamped with its timestamp.

    Example config:
        graph {
            node literal dim color:srgb [[0.2, 0.1, 0.05], [0, 0, 0]];
            node literal half matrix [[0.5]];
            node Lift lit { connect dim input; connect half level; }
            node ConsoleSink show { fps 1; connect lit; }
        }
    """

    class Config(TransformNodeConfig):
        """No settings of its own."""

    inputs = PortGroup.inputs(
        input=InputPortSpec(
            LIFT_TYPES,
            description=(
                "Colours of rgb, linear, rec709, oklab or oklch; another model or a plain matrix is refused at load "
                "(add a Color node)"
            ),
        ),
        level=InputPortSpec(
            MatrixPayload,
            count=1,
            components=1,
            description="1 x 1, 0..1: the largest sRGB channel each colour is scaled to; 1 while nothing feeds it",
        ),
    ).with_default("input")
    outputs = PortGroup.outputs(out=OutputPortSpec(ColorPayload, same_as="input"))

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._topic = f"lift.{self.id}"

    async def pull(self, tick: TickContext) -> None:
        """Write the input's colours at ``level``, in their own model; nothing when the input has no frame.

        Raises:
            ValueError: If the level frame is not one value.
            TypeError: If the input's model is not in ``LIGHT_MODELS``.
        """
        frame = self.inputs.input.read()
        if frame is None:
            return
        level = 1.0
        level_frame = self.inputs.level.read()
        if level_frame is not None:
            values = np.asarray(level_frame.payload)
            if values.size != 1:
                raise ValueError(f"Lift's level must be one value, got shape {values.shape!r}")
            level = float(values.reshape(-1)[0])
        color = ColorPayload.coerce(frame.payload)
        assert isinstance(color, ColorPayload)  # coerce returns this type or raises
        self.outputs.out.write(
            Frame(
                topic=self._topic,
                timestamp=frame.timestamp,
                payload=clone_payload_like(color, lift(color, level)),
                metadata=self._metadata,
            )
        )
