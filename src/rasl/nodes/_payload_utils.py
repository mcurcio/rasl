"""Utility helpers for working with payload instances in nodes."""

from __future__ import annotations

from numpy.typing import NDArray

from rasl.color import ColorPayload
from rasl.signal import FramePayload, MatrixPayload


def clone_payload_like(payload: FramePayload, data: NDArray) -> FramePayload:
    """A payload of ``payload``'s type over ``data``, keeping a colour's model and encoding;
    when that type refuses the data (its constructor raises ValueError: a hue table whose
    n column no longer sums to 1), the nearest base class along type(payload).__mro__ that
    accepts it (MatrixPayload for a hue table). Never raises for a MatrixPayload.

    The reader that relies on the type's invariant refuses the base at its port (the
    port retypes it, ``CoercionError``).

    Args:
        payload: The payload whose type, model and encoding are kept.
        data: The new (count, channels) array.

    Raises:
        ValueError: For a payload that is not a ``MatrixPayload``, if its type refuses
            the data.
    """
    if not isinstance(payload, MatrixPayload):
        return type(payload)(data)  # type: ignore[call-arg]
    for cls in type(payload).__mro__:
        if not issubclass(cls, MatrixPayload):
            continue
        try:
            return _build(cls, payload, data)
        except ValueError:
            if cls is MatrixPayload:
                raise
    raise AssertionError("unreachable: MatrixPayload is on every matrix type's MRO")


def _build(cls: type[MatrixPayload], payload: MatrixPayload, data: NDArray) -> MatrixPayload:
    """``cls`` over ``data``, with ``payload``'s color model and encoding where ``cls`` takes them.

    Raises:
        ValueError: If ``cls`` refuses the data.
    """
    if isinstance(payload, ColorPayload) and issubclass(cls, ColorPayload):
        if cls is ColorPayload:
            return ColorPayload(data, model=payload.model, encoding=payload.encoding)
        try:
            return cls(data, encoding=payload.encoding)  # type: ignore[call-arg]
        except TypeError:
            return cls(data)
    return cls(data)
