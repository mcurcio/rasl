"""Literal source node - produces time-invariant payloads.

This module provides LiteralNode, a source that outputs a constant
payload parsed from config. The literal value is passed directly to
the appropriate payload constructor based on the type specifier.

Syntax:
    node literal <name> <kind>:<subtype> <literal_expr>;

Examples:
    node literal static_hsl color:hsl [[1, 0, 0], [0.5, 0, 0], [0.3, 0, 0]];
    node literal warm_okhsl color:okhsl [[0.1, 0.8, 0.65]];
    node literal gains matrix [[1.0, 0.9, 0.8, 0.7]];
    node literal label string "Intro";
"""

from __future__ import annotations

import ast
import time
from collections.abc import Sequence
from typing import TYPE_CHECKING, Any
from typing import Literal as TypingLiteral

import numpy as np
from pydantic import Field

from rasl.color import ColorPayload, normalize_model
from rasl.graph.node import BaseNode, SourceNodeConfig, node
from rasl.graph.ports import OutputPortSpec, PortGroup
from rasl.signal import Frame, FramePayload, MatrixPayload, get_payload_type

if TYPE_CHECKING:
    from rasl.graph.node import TickContext


def parse_literal(literal_str: str) -> Any:
    """Parse a literal string into a Python value.
    
    Supports:
    - Numbers: 1, 1.5, -0.3
    - Strings: "hello", 'world'
    - Lists/nested lists: [1, 2, 3], [[1, 0, 0], [0.5, 0, 0]]
    - Booleans: true, false, True, False
    - None/null: none, null, None
    
    Args:
        literal_str: String representation of the literal.
        
    Returns:
        Parsed Python value.
        
    Raises:
        ValueError: If the literal cannot be parsed.
    """
    # Normalize common variants
    normalized = literal_str.strip()
    
    # Handle boolean/null variants
    lower = normalized.lower()
    if lower in ("true", "on", "yes"):
        return True
    if lower in ("false", "off", "no"):
        return False
    if lower in ("none", "null"):
        return None
    
    # Try ast.literal_eval for safe parsing of Python literals
    try:
        return ast.literal_eval(normalized)
    except (ValueError, SyntaxError) as e:
        raise ValueError(f"Cannot parse literal: {literal_str!r}") from e


def build_payload(kind: str, subtype: str | None, value: Any) -> FramePayload:
    """Build a payload from parsed literal value.
    
    Delegates to existing payload constructors based on kind.
    
    Args:
        kind: Payload family (color, matrix, etc.)
        subtype: Optional subtype (hsl, oklch, etc.)
        value: Parsed literal value
        
    Returns:
        Constructed FramePayload instance.
        
    Raises:
        ValueError: If kind is unknown or value is incompatible.
    """
    if kind == "color":
        # Do not reshape here. We pass the literal through as-is.
        #
        # For nested lists like [[h,s,l], ...], np.asarray yields shape (N, 3).
        # The color converter expects (N, 3) (or flat N*3), so
        # this layout is important.
        arr = np.asarray(value, dtype=np.float32)
        if arr.ndim == 1:
            arr = arr.reshape(1, -1)
        # The model's own type (RgbColorPayload for srgb), so the output port declares it and a
        # port that takes only some models (rgb|oklab) judges the literal when the graph is built
        model = normalize_model(subtype or "srgb")
        color_type = get_payload_type(f"color:{model}")
        assert color_type is not None and issubclass(color_type, ColorPayload)  # rasl.color registers each model
        return color_type(arr)
    
    elif kind == "matrix":
        # Matrix payload - pass through as-is
        arr = np.asarray(value, dtype=np.float32)
        if arr.ndim == 0:
            arr = arr.reshape(1, 1)  # a single number is one element of one component
        return MatrixPayload(arr)
    
    else:
        raise ValueError(f"Unknown literal payload kind: {kind!r}")


@node("LiteralNode", "Literal", "literal")
class LiteralNode(BaseNode):
    """Source node that outputs a constant literal payload.
    
    LiteralNode parses a literal value from config and wraps it in
    the appropriate payload type. The payload is computed once at
    construction and returned unchanged on every pull.
    
    Example config:
        graph {
            node literal static_hsl color:hsl [[1, 0, 0], [0.5, 0, 0]];
            node literal gains matrix [[1.0, 0.9, 0.8]];
        }
    """
    
    class Config(SourceNodeConfig):
        """Configuration for LiteralNode."""
        
        kind: TypingLiteral["source"] = "source"
        payload_kind: str = Field(..., description="Payload type (color, matrix, etc.)")
        payload_subtype: str | None = Field(None, description="Payload subtype (hsl, oklch, etc.)")
        literal_value: str = Field(..., description="Literal value as string")
    

        @classmethod
        def from_positional(cls, words: Sequence[str], written: Sequence[str]) -> dict[str, Any]:
            """``node literal <name> <kind>[:<subtype>] <value>``: the payload type,
            then the value as written (a list as "[[1, 0, 0], [0.5, 0, 0]]")."""
            if len(words) < 2:
                raise ValueError("literal node requires: node literal <name> <kind:subtype> <value>;")
            kind, _, subtype = words[0].partition(":")
            return {
                "payload_kind": kind,
                "payload_subtype": subtype or None,
                "literal_value": " ".join(written[1:]),
            }

    outputs = PortGroup.outputs(out=OutputPortSpec(MatrixPayload))
    
    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._config = config
        
        # Parse the literal string into a Python value
        try:
            parsed_value = parse_literal(config.literal_value)
        except ValueError as e:
            raise ValueError(f"Invalid literal in node '{config.id}': {e}") from e
        
        # Build the payload using the appropriate constructor
        try:
            self._payload = build_payload(
                config.payload_kind,
                config.payload_subtype,
                parsed_value,
            )
        except (ValueError, TypeError) as e:
            raise ValueError(
                f"Cannot create {config.payload_kind} payload in node '{config.id}': {e}"
            ) from e
        
        # The output carries the literal's own type and element count, so connections are
        # checked against them (rasl-00l)
        data = getattr(self._payload, "data", None)
        self.outputs = PortGroup.outputs(
            out=OutputPortSpec(
                type(self._payload),
                components=int(data.shape[1]) if data is not None else None,
                count=int(data.shape[0]) if data is not None else None,
            )
        )

        self._topic = f"literal.{self.id}"
    
    async def pull(self, tick: "TickContext") -> None:
        """Output the constant payload."""
        frame = Frame(
            topic=self._topic,
            timestamp=time.monotonic(),
            payload=self._payload,
            metadata=self._metadata,
        )
        self.outputs.out.write(frame)
