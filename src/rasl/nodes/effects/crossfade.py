"""Crossfade transform node: fade between two color inputs under a boolean selector."""

from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING

import numpy as np
from pydantic import Field

from rasl.color import ColorPayload, as_model, difference, wrap_hues
from rasl.graph import InputCountError, InputSize
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.nodes._payload_utils import clone_payload_like
from rasl.signal import BoolPayload, get_payload_type

if TYPE_CHECKING:
    from rasl.graph import Edge


@node("CrossfadeNode", "Crossfade", "crossfade")
class CrossfadeNode(BaseNode):
    """Transform node that fades between two color inputs when a selector changes.

    A false ``selector`` shows ``input0`` and a true one ``input1``. When it changes, the mix
    moves linearly to the other input over ``seconds``.

    The blend is done in ``input0``'s colour model, and the output is in that model too:
    ``input1`` is converted to it on arrival, and nothing is converted on the way out. A
    hue column (HSL, OkHSL, OkHSV and HSBK column 0, OKLCH column 2) goes the short way
    round the wheel, so hues 0.95 and 0.05 meet at 0. Two sRGB inputs blend in sRGB.

    ``input0`` and ``input1`` take colours of any model; a plain k x 3 matrix is taken as
    sRGB (the port coerces it).
    """

    class Config(TransformNodeConfig):
        """Fade time for CrossfadeNode."""

        seconds: float = Field(1.0, ge=0.0)

    inputs = PortGroup.inputs(
        input0=InputPortSpec(ColorPayload),
        input1=InputPortSpec(ColorPayload),
        selector=InputPortSpec(BoolPayload, count=1),
    )
    outputs = PortGroup.outputs(out=OutputPortSpec(ColorPayload, same_as="input0"))

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._seconds = float(config.seconds)
        self._mix: float | None = None

    def validate_connections(self, incoming_edges: "list[Edge]") -> None:
        """Require ``input0``, ``input1`` and ``selector`` to be connected.

        Raises:
            ValueError: One of the three ports has no incoming edge.
        """
        connected_ports = {e.target_port for e in incoming_edges}
        for required in ("input0", "input1", "selector"):
            if required not in connected_ports:
                raise ValueError(f"Crossfade requires input '{required}' to be connected")

    def output_counts(self, inputs: Mapping[str, InputSize]) -> dict[str, int | None]:
        """Check ``input0`` and ``input1`` have one element count (the output's, via
        ``count_of``), when the plan is built.

        Raises:
            InputCountError: On ``input1``, when the two counts differ.
        """
        c0, c1 = inputs["input0"].count, inputs["input1"].count
        if c0 is not None and c1 is not None and c0 != c1:
            raise InputCountError(
                "input1", f"Crossfade inputs must have one element count, got input0={c0}, input1={c1}"
            )
        return {}

    async def pull(self, tick: TickContext) -> None:
        """Blend ``input1`` into ``input0`` in ``input0``'s model and write the result to ``out``.

        The mix moves towards the selector's input by ``tick.dt / seconds`` per pull; it jumps
        there on the first pull and when ``seconds`` is 0. The output frame is ``input0``'s
        frame with the blended payload, of ``input0``'s payload type, model and encoding;
        hue columns go the short way round and end in 0..1. Writes nothing until all three
        inputs have a frame.

        Raises:
            ValueError: The two inputs have different element counts.
        """
        frame0 = self.inputs.input0.read()
        frame1 = self.inputs.input1.read()
        selector_frame = self.inputs.selector.read()

        if frame0 is None or frame1 is None or selector_frame is None:
            return

        selector_arr = np.asarray(selector_frame.payload)
        if selector_arr.size <= 0:
            return
        target = bool(selector_arr.reshape(-1)[0] != 0)

        target_mix = 1.0 if target else 0.0

        if self._mix is None:
            self._mix = target_mix
        else:
            if self._seconds <= 0.0:
                self._mix = target_mix
            else:
                step = float(tick.dt) / self._seconds
                if target_mix > self._mix:
                    self._mix = min(target_mix, self._mix + step)
                elif target_mix < self._mix:
                    self._mix = max(target_mix, self._mix - step)

        c0 = ColorPayload.coerce(frame0.payload)
        assert isinstance(c0, ColorPayload)  # coerce returns this type or raises
        model = c0.model
        # Input side: input1 in input0's model; the blend and the output stay in that model
        c1 = as_model(frame1.payload, get_payload_type("color:" + model))
        if c0.count != c1.count:
            raise ValueError(
                f"Crossfade inputs must have matching count, got input0={c0.count}, input1={c1.count}"
            )
        d0 = np.asarray(c0.data, dtype=np.float32)
        d1 = np.asarray(c1.data, dtype=np.float32)
        out = wrap_hues(d0 + float(self._mix) * difference(d1, d0, model), model)
        self.outputs.out.write(frame0.with_payload(clone_payload_like(c0, out)))
