"""What flows through a graph: frames and their payloads.

- ``Frame``: an immutable container, a payload with a topic, a timestamp and metadata
- ``FramePayload``: the base of every payload type
- ``MatrixPayload``: numeric data, one row per element; ``BoolPayload``: a mask;
  ``LevelsPayload``: device levels, never read as a colour
- ``RollingCounter``: a count that wraps (not a matrix)
- the payload registry: payload types by name (``@payload``, ``get_payload_type``)
- ``share``: how far an exponential filter moves in a step (``rasl.signal.smoothing``)

Color payloads build on these and live in ``rasl.color``.
"""

from rasl.signal.counter import RollingCounter
from rasl.signal.frame import EMPTY_METADATA, Frame, Metadata
from rasl.signal.matrix import BoolPayload, LevelsPayload, MatrixPayload
from rasl.signal.payload import FramePayload, PayloadCoercionError, PayloadDescriptor
from rasl.signal.registry import get_payload_registry, get_payload_type, list_payload_types, payload
from rasl.signal.smoothing import share

__all__ = [
    "EMPTY_METADATA",
    "BoolPayload",
    "Frame",
    "FramePayload",
    "LevelsPayload",
    "MatrixPayload",
    "Metadata",
    "PayloadCoercionError",
    "PayloadDescriptor",
    "RollingCounter",
    "get_payload_registry",
    "get_payload_type",
    "list_payload_types",
    "payload",
    "share",
]
