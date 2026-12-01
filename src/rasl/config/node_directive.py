"""A ``node`` directive: its type, its id, and the Config it validates to.

A node declares its settings as a nested pydantic ``Config`` class; each
directive in the node's block is one field of it, by name.
"""

from __future__ import annotations

import types
import typing
from collections.abc import Collection, Sequence
from typing import Any

from pydantic import BaseModel, ValidationError

from rasl.config.document import (
    Directive,
    Rendered,
    arg_texts,
    children,
    config_error,
    scalar,
)
from rasl.config.structure import ROUTING_KEYWORDS, ParamValue
from rasl.graph.node import BaseNode, get_node_class


class SuppliedSettingsMissing(Exception):
    """A node's Config fails only for missing settings it was told are ``supplied``: in the
    editor's view of a graph type, those a ``param`` line feeds (``ExpandedNode.supplied``).
    Not an error of the node; there is no node object to show either."""


def _accumulated(existing: Any, value: Any) -> Any:
    """A repeated setting's values once ``value`` is added to what earlier lines gave."""
    if isinstance(existing, list) and existing and isinstance(existing[0], list):
        existing.append(value)
        return existing
    return [existing, value]


def _put_setting(result: dict[str, Any], child: Directive, key: str | None = None) -> None:
    """Add one setting line's value to ``result``, under ``key`` (default: its keyword).

    A nested block becomes a map (its own values, if any, as ``id``: one, or ``_args``:
    several) and repeated blocks a list of maps; a line with no value is a flag
    (``True``); one value is a scalar and several a list. A repeated key accumulates.
    """
    keyword = child.name if key is None else key
    values = [scalar(value) for value in child.values]
    if child.block:
        child_dict = _extract_config_dict(child)
        if len(values) == 1:
            child_dict.setdefault("id", values[0])
        elif values:
            child_dict.setdefault("_args", values)
        if keyword not in result:
            result[keyword] = child_dict
        elif isinstance(result[keyword], list):
            result[keyword].append(child_dict)
        else:
            result[keyword] = [result[keyword], child_dict]
    elif not values:
        result[keyword] = True
    else:
        value = values[0] if len(values) == 1 else values
        result[keyword] = _accumulated(result[keyword], value) if keyword in result else value


def _extract_config_dict(
    directive: Directive,
    exclude: Collection[str] = (),
    placed: dict[str, Directive] | None = None,
) -> dict[str, Any]:
    """Extract config dict from directive block.

    Converts directive tree to flat dict suitable for Pydantic validation.
    Handles nested blocks, repeated directives, and type coercion.

    Args:
        directive: Directive to extract config from.
        exclude: Keywords to skip (e.g., "connect").
        placed: Optional dict to populate with key -> the directive that set it
            (the last one, for a repeated key), for error reporting.

    Returns:
        Dict suitable for Pydantic model_validate().
    """
    result: dict[str, Any] = {}
    for child in children(directive):
        if child.name in exclude:
            continue
        _put_setting(result, child)
        if placed is not None:
            placed[child.name] = child
    return result


def _metadata(directive: Directive, tree: Rendered) -> dict[str, str] | None:
    """A node's ``metadata``, from its string and block forms, or None if it has none.

    ``metadata "room=den" "zone=2";`` gives each ``key=value`` value (a value with no
    ``=`` is ignored). ``metadata { room den; zone 2; }`` gives each line's one value.
    Several ``metadata`` directives, of either form, merge.

    Raises:
        ConfigError: On the line at fault, for a block line with no value or several,
            a nested block, a value on a block's own line, or a key given twice.
    """
    found = children(directive, "metadata")
    if not found:
        return None
    metadata: dict[str, str] = {}

    def put(key: str, value: str, at: Directive) -> None:
        if key in metadata:
            raise config_error(
                at, f"metadata key '{key}' is given twice", code="rasl/metadata", tree=tree
            )
        metadata[key] = value

    for item in found:
        if item.block is None:
            for text in arg_texts(item):
                if "=" in text:
                    key, value = text.split("=", 1)
                    put(key, value, item)
            continue
        if item.values:
            raise config_error(
                item,
                "a metadata block takes no values on its own line; put each entry inside it",
                code="rasl/metadata",
                tree=tree,
            )
        for entry in children(item):
            values = arg_texts(entry)
            if entry.block is not None or len(values) != 1:
                raise config_error(
                    entry,
                    f"metadata entry '{entry.name}' takes exactly one value, like `{entry.name} value;`",
                    code="rasl/metadata",
                    tree=tree,
                )
            put(entry.name, values[0], entry)
    return metadata


def _is_list_of_blocks(annotation: Any) -> bool:
    """Whether a field's type is a list of blocks (models or maps), also inside ``X | None``.

    Lists of plain values (``list[str]``) are left to the field's own validators: a
    block such as Compose's ``ports { h; s; l; }`` is their whole value, not one item.
    """
    origin = typing.get_origin(annotation)
    if origin in (typing.Union, types.UnionType):
        return any(_is_list_of_blocks(arg) for arg in typing.get_args(annotation))
    if origin is not list:
        return False
    item = (typing.get_args(annotation) or (Any,))[0]
    item_origin = typing.get_origin(item) or item
    return item_origin is dict or (isinstance(item, type) and issubclass(item, BaseModel))


def _wrap_single_blocks(config_class: Any, raw_config: dict[str, Any]) -> None:
    """Make a lone nested block a one-item list where the field takes a list.

    Repeated blocks (``universe { ... } universe { ... }``) already arrive as a
    list; a single one arrives as a map. A list-of-blocks field gets a list either way.
    """
    for name, field in getattr(config_class, "model_fields", {}).items():
        if not _is_list_of_blocks(field.annotation):
            continue
        for key in (field.alias, name):
            if key and isinstance(raw_config.get(key), dict):
                raw_config[key] = [raw_config[key]]


def _apply_params(raw: dict[str, Any], placed: dict[str, Directive], params: Sequence[ParamValue]) -> None:
    """Replace ``raw``'s settings with what a node of a graph type gives them.

    Each key a param names loses the inner line's own value; the params' setting lines
    then give it their values as if written on the inner node under that key (a block
    included), accumulating like a repeated key, and ``placed`` points each key at the
    setting line that gave it.
    """
    for key in {param.key for param in params}:
        raw.pop(key, None)
    for param in params:
        _put_setting(raw, param.directive, param.key)
        placed[param.key] = param.directive


def node_config(
    node_type: str,
    node_id: str,
    directive: Directive,
    tree: Rendered,
    params: Sequence[ParamValue] = (),
    supplied: Collection[str] = (),
) -> tuple[type[BaseNode], BaseModel]:
    """A node's class and its validated config, from its directive.

    Args:
        node_type: Node type name.
        node_id: Unique node identifier (a plan id: ``left/smooth`` for an inner node).
        directive: Directive containing node config.
        tree: The rendered config the directive belongs to.
        params: Values a node of a graph type gives this inner node: each replaces the
            directive's own setting of its key before validation (several for one key
            accumulate like a repeated setting), and an invalid one is placed on the
            setting line that gives it.
        supplied: Settings a ``param`` line feeds though nothing gives them a value here
            (``ExpandedNode.supplied``): their being missing is no error.

    Returns:
        (node class, validated Config instance).

    Raises:
        ConfigError: If node type unknown or config invalid.
        SuppliedSettingsMissing: If the config is invalid only for missing ``supplied``
            settings.
    """
    node_class = get_node_class(node_type)
    if node_class is None:
        raise config_error(
            directive, f"Unknown node type '{node_type}'", code="rasl/unknown-node", tree=tree
        )

    config_class = getattr(node_class, "Config", None)
    if config_class is None:
        raise config_error(
            directive,
            f"Node type '{node_type}' does not define a Config class",
            code="rasl/unknown-node",
            tree=tree,
        )

    # Extract config, excluding connect directives
    # Track the directive that set each key for better error reporting
    placed: dict[str, Directive] = {}
    raw_config = _extract_config_dict(directive, exclude=ROUTING_KEYWORDS, placed=placed)
    _apply_params(raw_config, placed, params)
    raw_config["id"] = node_id

    # Values on the node's own line, after its type and name, are the node type's to read
    # (BaseNodeConfig.from_positional refuses any, for a type that takes none)
    words = arg_texts(directive)[2:]
    try:
        raw_config.update(
            config_class.from_positional(words, [value.text for value in directive.values[2:]])
        )
    except ValueError as e:
        raise config_error(directive, str(e), code="rasl/node-syntax", tree=tree) from None

    # Metadata is read from the directives themselves, which keep each line's place
    metadata = _metadata(directive, tree)
    if metadata is not None:
        raw_config["metadata"] = metadata

    # Remove type directive if present
    raw_config.pop("type", None)

    _wrap_single_blocks(config_class, raw_config)

    # Validate with Pydantic
    try:
        validated_config = config_class.model_validate(raw_config)
    except ValidationError as e:
        failures = [
            err
            for err in e.errors()
            if not (err["type"] == "missing" and err["loc"] and str(err["loc"][0]) in supplied)
        ]
        if not failures:
            raise SuppliedSettingsMissing(node_id) from None
        # Place the error on the directive that set the first failing key
        at = directive
        for err in failures:
            if err['loc']:
                key = str(err['loc'][0])
                if key in placed:
                    at = placed[key]
                    break

        errors = "; ".join(
            f"{'.'.join(str(x) for x in err['loc'])}: {err['msg']}"
            for err in failures
        )
        raise config_error(
            at,
            f"Invalid config for node '{node_id}': {errors}",
            code="rasl/invalid-node",
            tree=tree,
        ) from None

    return node_class, validated_config
