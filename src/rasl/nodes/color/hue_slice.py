"""HueSlice transform node: a hue table counted over given slots, as colours and shares."""

from __future__ import annotations

import math
from collections.abc import Mapping
from typing import Literal

import numpy as np
from numpy.typing import NDArray
from pydantic import Field

from rasl.color import OklabColorPayload
from rasl.color.hue_table import (
    NEUTRAL_ROW,
    ROWS,
    SLOT_COLUMNS,
    SLOTS_LAYOUT,
    TABLE_LAYOUT,
    Col,
    HueTablePayload,
    SlotCol,
    SlotKind,
    dark,
    lit,
    slice_rows,
)
from rasl.graph import InputSize
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame, FramePayload, MatrixPayload

_EPS = 1e-9
"""A part or a count under this is none."""


def _hue_rows(slot: NDArray[np.float64]) -> NDArray[np.intp] | None:
    """The hue rows a slots row counts when it is a hue slot (``slice_rows``); None for any other row.

    A hue slot: kind rounds to 1, centre and width finite, width rounding to at least 1.
    """
    kind, centre, width = float(slot[SlotCol.KIND]), float(slot[SlotCol.CENTRE]), float(slot[SlotCol.WIDTH])
    if not (math.isfinite(kind) and round(kind) == SlotKind.HUE and math.isfinite(centre) and math.isfinite(width)):
        return None
    if round(width) < 1:
        return None
    return slice_rows(centre, width)


def _is_neutral(slot: NDArray[np.float64]) -> bool:
    """Whether a slots row is the neutral slot: its kind rounds to 2."""
    kind = float(slot[SlotCol.KIND])
    return math.isfinite(kind) and round(kind) == SlotKind.NEUTRAL


@node("HueSliceNode", "HueSlice")
class HueSliceNode(BaseNode):
    """Counts a hue table over k slots: each slot's colour and share, then an off row. No state.

    ``slots`` is k x 3 (``rasl.color.hue_table.SlotCol``), as ``HueSlots`` writes it or a
    ``literal`` gives it. A row is a hue slot when its kind is 1 and its centre and width
    are finite with ``round(width) >= 1``: it counts the table rows
    ``hue_table.slice_rows(centre, width)``. A row of kind 2 counts the neutral row. Any
    other row is empty. Slots may overlap: a cell in two slices counts in both (and twice
    in what ``uncounted`` takes from the lit part).

    Outputs have k + 1 rows: the k slot rows in order, then the off row.

    - ``colors`` (OKLab): a hue slot's colour at its own lightness: the hue of the slice's
      summed a and b, chroma over lightness = summed ``satw`` / summed chroma, lightness =
      summed L / cells; the neutral slot's mean L, a, b; an empty row, a slot that counts
      no cell, and the off row black (L = 0).
    - ``shares`` ((k + 1) x 1, >= 0, summing to 1): a slot's cells; the off row the dark
      part (plus the uncounted part with ``uncounted off``). With ``spread`` the slots share
      the whole lit part in proportion to what they count.
    - ``uncounted`` (1 x 1, 0..1): the lit part counted to no slot.

    Every output is written on every pull once both inputs have a frame, stamped with the
    newer of their timestamps; nothing before. A pull with neither input new computes
    nothing. A config reload takes a new ``uncounted`` at once.

    Example config:
        graph {
            node SacnUniverse capture { universe 1; channels 432; }
            node Reshape cells { components 3; connect capture; }
            node HueHistogram table { connect cells; }
            node literal meter matrix [[1, 29, 40], [1, 142, 40], [1, 264, 40]];
            node HueSlice rgb { connect table table; connect meter slots; }
            node ConsoleSink show { fps 1; connect rgb.shares; }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of a HueSlice node."""

        uncounted: Literal["spread", "off"] = Field(
            "spread",
            description="Lit cells in no slot: 'spread' leaves them out (the slots share their part), 'off' counts them as off",
        )

    inputs = PortGroup.inputs(
        table=InputPortSpec(
            HueTablePayload,
            count=ROWS,
            description=(
                f"Hue table ({TABLE_LAYOUT}). Reads n, L, a, b, chroma and satw of the slots' rows and of row 360, "
                "n of row 361"
            ),
        ),
        slots=InputPortSpec(
            MatrixPayload, values_multiple_of=SLOT_COLUMNS, description=f"The slots to count ({SLOTS_LAYOUT})"
        ),
    )
    outputs = PortGroup.outputs(
        colors=OutputPortSpec(OklabColorPayload, description="(k + 1) x 3 OKLab: each slot's colour, then the off row (black)"),
        shares=OutputPortSpec(
            MatrixPayload, components=1, description="(k + 1) x 1, >= 0, summing to 1: each slot's part, then the off row's"
        ),
        uncounted=OutputPortSpec(
            MatrixPayload, components=1, count=1, description="1 x 1, 0..1: the lit part counted to no slot"
        ),
    )

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._spread = config.uncounted == "spread"
        self._topic = f"hue_slice.{self.id}"
        self._seen: tuple[float, float] | None = None  # the timestamps (table, slots) the held outputs come from
        self._held: dict[str, FramePayload] | None = None  # each output's payload, by port

    def update_config(self, config: Config) -> None:
        """Take a new ``uncounted`` while running, from the next table or slots on."""
        self._apply_base_config(config)
        self._spread = config.uncounted == "spread"

    def output_counts(self, inputs: Mapping[str, InputSize]) -> dict[str, int | None]:
        """``colors`` and ``shares`` have k + 1 rows, k the slots' rows (their values / 3), when the plan is built.

        None for both while the slots' size is not known.
        """
        size = inputs.get("slots")
        if size is None or size.count is None or size.components is None:
            return {"colors": None, "shares": None}
        rows = size.count * size.components // SLOT_COLUMNS + 1
        return {"colors": rows, "shares": rows}

    def _count(self, payload: HueTablePayload, slots: NDArray[np.float64]) -> dict[str, FramePayload]:
        """The table counted over the slots (k x 3): every output's payload."""
        table = np.asarray(payload.data, dtype=np.float64)
        rows = slots.shape[0] + 1
        colors = np.zeros((rows, 3), dtype=np.float64)
        shares = np.zeros(rows, dtype=np.float64)
        for row, slot in enumerate(slots):
            if _is_neutral(slot):
                inside = table[NEUTRAL_ROW]
                if inside[Col.N] > _EPS:
                    colors[row] = inside[Col.L : Col.B + 1] / inside[Col.N]
                shares[row] = inside[Col.N]
                continue
            hue_rows = _hue_rows(slot)
            if hue_rows is None:
                continue
            inside = table[hue_rows].sum(axis=0)
            shares[row] = inside[Col.N]
            if inside[Col.N] <= _EPS:
                continue
            lightness = inside[Col.L] / inside[Col.N]
            saturation = inside[Col.SATW] / max(inside[Col.CHROMA], _EPS)
            hue = math.atan2(inside[Col.B], inside[Col.A])
            colors[row] = (lightness, lightness * saturation * math.cos(hue), lightness * saturation * math.sin(hue))

        lit_part = lit(payload)
        counted = float(shares[:-1].sum())
        uncounted = max(lit_part - counted, 0.0)
        shares[-1] = dark(payload)
        if self._spread and counted > _EPS:
            shares[:-1] *= lit_part / counted
        else:
            shares[-1] += uncounted
        shares = np.clip(shares, 0.0, None)
        shares /= max(float(shares.sum()), _EPS)
        return {
            "colors": OklabColorPayload(colors.astype(np.float32)),
            "shares": MatrixPayload(shares.astype(np.float32).reshape(-1, 1)),
            "uncounted": MatrixPayload(np.array([[min(uncounted, 1.0)]], dtype=np.float32)),
        }

    async def pull(self, tick: TickContext) -> None:
        """Count the table over the slots and write every output; nothing before both inputs have a frame.

        Counted again only when the table's or the slots' timestamp changed.

        Raises:
            ValueError: If the slots' values are not a multiple of 3.
        """
        table, slots = self.inputs.table.read(), self.inputs.slots.read()
        if table is None or slots is None:
            return
        seen = (table.timestamp, slots.timestamp)
        if seen != self._seen:
            payload = table.payload
            assert isinstance(payload, HueTablePayload)  # the port takes only hue tables
            values = np.asarray(slots.payload, dtype=np.float64)
            if values.size % SLOT_COLUMNS:
                raise ValueError(f"HueSlice {self.id}: slots hold k x {SLOT_COLUMNS} values, got {values.size}")
            self._held = self._count(payload, values.reshape(-1, SLOT_COLUMNS))
            self._seen = seen
        assert self._held is not None
        stamp = max(seen)
        for name, out in self._held.items():
            getattr(self.outputs, name).write(
                Frame(topic=self._topic, timestamp=stamp, payload=out.detached(), metadata=self._metadata)
            )
