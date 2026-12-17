"""Shares transform node: parts of a whole as shares, with an off row for the rest."""

from __future__ import annotations

from collections.abc import Mapping
from typing import Literal

import numpy as np
from numpy.typing import NDArray
from pydantic import Field

from rasl.graph import InputSize
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame, MatrixPayload

_NONE = 1e-9
"""A sum of parts at or under this is none."""


def shares_of(parts: NDArray[np.float64], off: float, *, spread: bool) -> tuple[NDArray[np.float64], float]:
    """k parts of a whole and its off part as k + 1 shares (the off row last), and the part counted nowhere.

    ``uncounted = clip(1 - off - sum(parts), 0, 1)``. With ``spread`` the parts are scaled to fill
    ``1 - off`` and the off row is ``off``; without it, or when the parts sum to 1e-9 or less, the parts
    stay and the off row is ``off + uncounted``. Then shares are clipped at 0 and divided by their sum
    (1e-9 at least), so they sum to 1 even when the parts overlap the off part.

    Args:
        parts: k parts, each >= 0 (k >= 0).
        off: The off part, 0..1.
        spread: Whether the parts share what no part counts.

    Returns:
        (k + 1 shares, each >= 0, summing to 1; uncounted, 0..1).
    """
    values = np.asarray(parts, dtype=np.float64).reshape(-1)
    counted = float(values.sum())
    lit = 1.0 - off
    uncounted = min(max(lit - counted, 0.0), 1.0)
    shares = np.empty(values.size + 1, dtype=np.float64)
    shares[:-1] = values
    shares[-1] = off
    if spread and counted > _NONE:
        shares[:-1] *= lit / counted
    else:
        shares[-1] += uncounted
    shares = np.clip(shares, 0.0, None)
    shares /= max(float(shares.sum()), _NONE)
    return shares, uncounted


@node("SharesNode", "Shares")
class SharesNode(BaseNode):
    """Turns k parts of a whole and its off part into k + 1 shares summing to 1, the off row last. No state.

    Proportional shares with a residual class (``shares_of``): ``rest`` says where the part
    no part counts goes, to the parts (``spread``) or to the off row (``off``). ``uncounted``
    reports that part.

    Computed on every pull once both inputs have a frame, stamped with the newer of their
    timestamps; nothing before. Any setting change rebuilds the node (it holds no state).

    Example config:
        graph {
            node literal parts matrix [[0.3], [0.2]];
            node literal off matrix [[0.4]];
            node Shares shares { rest "off"; connect parts parts; connect off off; }
            node ConsoleSink show { fps 1; connect shares.shares; }
        }
    """

    class Config(TransformNodeConfig):
        """Settings of a Shares node."""

        rest: Literal["spread", "off"] = Field(
            "spread",
            description="The part no part counts: 'spread' shares it among the parts, 'off' gives it to the off row",
        )

    inputs = PortGroup.inputs(
        parts=InputPortSpec(
            MatrixPayload, components=1, description="k x 1, each >= 0: the parts of the whole"
        ),
        off=InputPortSpec(MatrixPayload, count=1, components=1, description="1 x 1, 0..1: the off part"),
    )
    outputs = PortGroup.outputs(
        shares=OutputPortSpec(
            MatrixPayload,
            components=1,
            description="(k + 1) x 1, >= 0, summing to 1: each part's share, then off",
        ),
        uncounted=OutputPortSpec(
            MatrixPayload,
            count=1,
            components=1,
            description="1 x 1, 0..1: the part counted by no part and not off",
        ),
    )

    def __init__(self, config: Config) -> None:
        """Take the settings."""
        super().__init__(config)
        self._spread = config.rest == "spread"
        self._topic = f"shares.{self.id}"

    def output_counts(self, inputs: Mapping[str, InputSize]) -> dict[str, InputSize]:
        """``shares`` has the parts' rows plus one, when the plan is built (None while unknown)."""
        parts = inputs.get("parts")
        count = None if parts is None or parts.count is None else parts.count + 1
        return {"shares": InputSize(count, 1)}

    async def pull(self, tick: TickContext) -> None:
        """Write ``shares`` and ``uncounted`` (``shares_of``); nothing before both inputs have a frame.

        Raises:
            ValueError: If ``parts`` is not k x 1 or ``off`` not 1 x 1 (shapes the graph could
                not check when it was built).
        """
        parts, off = self.inputs.parts.read(), self.inputs.off.read()
        if parts is None or off is None:
            return
        values, rest = parts.payload.data, off.payload.data
        if values.ndim != 2 or values.shape[1] != 1:
            raise ValueError(f"Shares {self.id}: parts are k x 1, got {values.shape}")
        if rest.shape != (1, 1):
            raise ValueError(f"Shares {self.id}: off is 1 x 1, got {rest.shape}")
        shares, uncounted = shares_of(values.astype(np.float64)[:, 0], float(rest[0, 0]), spread=self._spread)
        stamp = max(parts.timestamp, off.timestamp)
        for port, data in (("shares", shares.reshape(-1, 1)), ("uncounted", np.array([[uncounted]]))):
            getattr(self.outputs, port).write(
                Frame(
                    topic=self._topic,
                    timestamp=stamp,
                    payload=MatrixPayload(data.astype(np.float32)),
                    metadata=self._metadata,
                )
            )
