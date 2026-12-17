"""Matrix payload types for numeric signal data.

This module defines MatrixPayload (the base for all numeric signals)
and BoolPayload for boolean data.
"""

from __future__ import annotations

import copy
from typing import Any, ClassVar

import numpy as np
from numpy.typing import NDArray

from rasl.signal.payload import FramePayload, PayloadCoercionError, PayloadDescriptor
from rasl.signal.registry import payload


@payload("matrix")
@payload("array")  # Alias for backwards compatibility
class MatrixPayload(FramePayload):
    """Base for all numeric signal types.
    
    MatrixPayload represents a 2D numeric matrix with shape (count, channels).
    This is the universal currency for signal data in RASL - all numeric
    frame types derive from this.
    
    Shape convention:
    - count: First dimension (number of elements, e.g., number of pixels)
    - channels: Second dimension (dimensions per element, e.g., 3 for RGB)
    - size = count * channels
    
    For 1D arrays, the data is normalized to shape (count, 1).
    
    Attributes:
        data: The underlying numpy array (float32, shape (count, channels))
    """

    __slots__ = ("_data",)
    domain: ClassVar[str] = "matrix"

    def __init__(self, data: NDArray[np.float32]) -> None:
        arr = np.asarray(data, dtype=np.float32)
        if arr.ndim == 1:
            arr = arr.reshape(-1, 1)
        if arr.ndim != 2:
            raise ValueError(
                f"MatrixPayload data must be 1D or 2D, got shape {arr.shape!r}"
            )
        self._data = arr

    @classmethod
    def coerce(cls, payload: FramePayload) -> FramePayload:
        """A matrix as this type: its data, retyped (no copy where the type allows).

        A type with a fixed ``components`` takes only data of that many columns.

        Raises:
            PayloadCoercionError: If ``payload`` is not a matrix, or its columns are not
                ``cls.components``, or this type cannot be built from data alone.
        """
        if isinstance(payload, cls):
            return payload
        if not isinstance(payload, MatrixPayload):
            raise PayloadCoercionError(f"{type(payload).__name__} cannot be made a {cls.__name__}")
        data = payload.data
        takes = getattr(cls, "components", None)
        if isinstance(takes, int) and data.shape[1] != takes:
            raise PayloadCoercionError(
                f"{type(payload).__name__} of {data.shape[1]} columns cannot be made a "
                f"{cls.__name__} ({takes} components)",
                supplied=int(data.shape[1]),
                takes=takes,
            )
        return cls._from_data(data)

    @classmethod
    def _from_data(cls, data: NDArray[np.float32]) -> "MatrixPayload":
        """This type built from bare data; a type needing more overrides it."""
        return cls(data)

    @property
    def data(self) -> NDArray[np.float32]:
        """The backing float32 array, shape (count, channels). The array itself, not a copy."""
        return self._data

    def detached(self) -> "MatrixPayload":
        """This payload, of the same class and attributes, over a copy of its array."""
        twin = copy.copy(self)
        twin._data = self._data.copy()
        return twin

    @property
    def channels(self) -> int:
        """Number of columns: components per element."""
        return self._data.shape[1]

    @property
    def dimensions(self) -> int:
        """Same as ``channels``."""
        return self.channels

    @property
    def count(self) -> int:
        """Number of rows: elements in the frame."""
        return self._data.shape[0]

    @property
    def size(self) -> int:
        """Total number of values: ``count * channels``."""
        return int(self._data.size)

    def __array__(self, dtype: Any | None = None) -> NDArray[np.float32]:
        if dtype is not None:
            return np.asarray(self._data, dtype=dtype)
        return self._data

    def __getitem__(self, item: Any) -> Any:
        return self._data[item]

    def flatten(self) -> NDArray[np.float32]:
        """Return the data as a 1D float32 array in row order.

        Unlike ``numpy.ndarray.flatten`` this is a view of the payload's data whenever
        the data is contiguous, not a copy.
        """
        return np.asarray(self._data, dtype=np.float32).ravel()

    def repeat(self, n: int) -> "MatrixPayload":
        """Return the whole frame tiled ``n`` times, end to end.

        Args:
            n: Number of copies. 1 or less returns ``self`` unchanged.

        Returns:
            A payload of the same class as ``self`` with ``count * n`` rows.
        """
        if n <= 1:
            return self
        repeated = np.tile(self._data, (n, 1))
        return type(self)(repeated)

    def __len__(self) -> int:  # pragma: no cover - trivial delegation
        return self.count

    def describe(self) -> PayloadDescriptor:
        """Describe the payload: domain, shape, channels, dimensions, count, size and dtype.

        ``type_name`` is always 'MatrixPayload', also for a subclass that does not override this.
        """
        return PayloadDescriptor(
            type_name=type(self).__name__,
            domain=self.domain,
            attrs={
                "shape": self._data.shape,
                "channels": self.channels,
                "dimensions": self.dimensions,
                "count": self.count,
                "size": self.size,
                "dtype": str(self._data.dtype),
            },
        )


    @classmethod
    def ensure_buffer(
        cls,
        buffer: object | None,
        *,
        count: int,
        components: int,
    ) -> "NDArray[np.float32]":
        """Return a float32 buffer of ``components`` columns and at least ``count`` rows.

        Delegates to ``FramePayload.ensure_buffer``: ``buffer`` is returned when it
        already fits, otherwise a new zeroed array.
        """
        return super().ensure_buffer(
            buffer,
            count=count,
            components=components,
        )

    def __repr__(self) -> str:
        """Return a compact summary: MatrixPayload<len=x data=[[...], ...]>, under the class's own name."""

        data = self._data

        def _fmt(v: float) -> str:
            iv = int(v)
            if float(iv) == float(v):
                return str(iv)
            return (f"{float(v):.3f}".rstrip("0").rstrip("."))

        rows = [row.tolist() for row in data]

        total = len(rows)
        max_rows = 20
        shown_rows = rows[:max_rows]

        row_strs: list[str] = []
        for row in shown_rows:
            row_str = ",".join(_fmt(float(v)) for v in row)
            row_strs.append(f"[{row_str}]")

        data_str = "[" + ",".join(row_strs)
        if total > max_rows:
            data_str += ",..."
        data_str += "]"

        return f"{type(self).__name__}<len={total} data={data_str}>"


@payload("levels")
class LevelsPayload(MatrixPayload):
    """Device levels: values already encoded for a device's output stage (a gamma applied).

    A matrix with no colour model, like a plain one, and sent as it is by a sink that takes
    a matrix. It is not a colour and must not be read as one: it is no more general type of
    any colour, so a colour port refuses it, and a port that would label a plain matrix with
    a model (``Color``) refuses it by name (``InputPortSpec.refuses``). ``ColorCorrection``
    writes it.
    """

    __slots__ = ()
    domain: ClassVar[str] = "levels"


@payload("bool")
@payload("boolean")
class BoolPayload(MatrixPayload):
    """A mask: matrix data where every value is 0.0 or 1.0.

    Input of any dtype is accepted, 1D or 2D; each value becomes 1.0 if it is
    non-zero and 0.0 otherwise. Shape follows ``MatrixPayload``: (count, channels),
    with 1D input as one column.
    """

    __slots__ = ()
    domain: ClassVar[str] = "bool"

    def __init__(self, data: NDArray[np.float32]) -> None:
        arr = np.asarray(data)
        if arr.ndim == 1:
            arr = arr.reshape(-1, 1)
        if arr.ndim != 2:
            raise ValueError(
                f"BoolPayload data must be 1D or 2D, got shape {arr.shape!r}"
            )
        normalized = (arr != 0).astype(np.float32)
        super().__init__(normalized)
