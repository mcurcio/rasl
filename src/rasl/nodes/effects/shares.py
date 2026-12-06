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
from rasl.signal import MatrixPayload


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
    raise NotImplementedError


@node("SharesNode", "Shares")
class SharesNode(BaseNode):
    """Turns k parts of a whole and its off part into k + 1 shares summing to 1, the off row last. No state.

    Proportional shares with a residual class (``shares_of``): ``rest`` says where the part
    no part counts goes, to the parts (``spread``) or to the off row (``off``). ``uncounted``
    reports that part.

    Computed on every pull once both inputs have a frame, stamped with the newer of their
    timestamps; nothing before. Any setting change rebuilds the node (it holds no state).
    """

    class Config(TransformNodeConfig):
        """Settings of a Shares node."""

        rest: Literal["spread", "off"] = Field(
            "spread",
            description="The part no part counts: 'spread' shares it among the parts, 'off' gives it to the off row",
        )

    inputs = PortGroup.inputs(
        parts=InputPortSpec(MatrixPayload, components=1, description="k x 1, each >= 0: the parts of the whole"),
        off=InputPortSpec(MatrixPayload, count=1, components=1, description="1 x 1, 0..1: the off part"),
    )
    outputs = PortGroup.outputs(
        shares=OutputPortSpec(
            MatrixPayload, components=1, description="(k + 1) x 1, >= 0, summing to 1: each part's share, then off"
        ),
        uncounted=OutputPortSpec(
            MatrixPayload, count=1, components=1, description="1 x 1, 0..1: the part counted by no part and not off"
        ),
    )

    def __init__(self, config: Config) -> None:
        """Take the settings."""
        raise NotImplementedError

    def output_counts(self, inputs: Mapping[str, InputSize]) -> dict[str, InputSize]:
        """``shares`` has the parts' rows plus one, when the plan is built (None while unknown)."""
        raise NotImplementedError

    async def pull(self, tick: TickContext) -> None:
        """Write ``shares`` and ``uncounted`` (``shares_of``); nothing before both inputs have a frame.

        Raises:
            ValueError: If ``parts`` is not k x 1 or ``off`` not 1 x 1 (shapes the graph could
                not check when it was built).
        """
        raise NotImplementedError
