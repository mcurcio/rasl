---
name: payload-types
description: Checklist for adding a rasl payload type or a column layout - deciding whether a new type is needed at all, the subclass chain and @payload registration, the domain and components class variables, the constructor as the one validity check, coercion (coerce, _from_data, coerces_from, PayloadCoercionError), degrading on clone, the layout enum and its description string, the tests and the docs. Use when adding a payload type, defining the columns of a matrix that crosses ports, or changing how a port coerces one type into another.
---

# Adding a payload type or a layout

Each step links its section of [docs/writing-nodes.md](../../../docs/writing-nodes.md), which holds the rule and
its reason; [Designing a payload type](../../../docs/writing-nodes.md#designing-a-payload-type) has them all.

1. **Does a reader rely on an invariant it cannot cheaply recheck?** (A column that sums to 1, a fixed shape
   with meaning.) No: do not add a type. Give the columns an `IntEnum` and a `*_LAYOUT` string, declare the
   width on each port (`components=`), and skip to step 7. See rule 3 in
   [Designing a node](../../../docs/writing-nodes.md#designing-a-node).
2. **Pick the parent**: `MatrixPayload` for numbers in rows (or the most specific matrix type whose data you
   hold), `FramePayload` for anything else. Register a name with `@payload("name")` from `rasl.signal`.
3. **Set the class variables**: `domain` (the type's introspection name), and `components` when the width is
   fixed.
4. **Make the constructor the one check**: raise `ValueError` for every broken invariant, so no invalid
   instance exists anywhere.
5. **Coercion.** A matrix type with an invariant overrides `_from_data` to build through the constructor and
   raise `PayloadCoercionError` with its message (`HueTablePayload._from_data` is the model). A type outside the
   matrix chain overrides `coerce`. A type that must never be made from a more general payload overrides
   `coerces_from` to return False (`RollingCounter`).
6. **Check degrading on clone**: a node that keeps its input's type builds output with
   `rasl.nodes._payload_utils.clone_payload_like`, which falls back to the nearest base when your constructor
   refuses the data. Make sure that fallback is what a reader should see.
7. **Layout in one module**: the `IntEnum` of columns and the `*_LAYOUT` string sit beside the type (or the
   layout's pure functions), and every port description starts from the string (`hue_table.Col` and
   `TABLE_LAYOUT`, `bins.SlotCol` and `SLOTS_LAYOUT`). One encoder and one decoder of the layout, tested from
   both sides.
8. **Tests**: the constructor refusing each broken invariant; a plain matrix coercing through a port of the type
   only when valid; a cloning node degrading to the base; a port refusing a wrong width when the config loads.
   See [Testing a node and a graph type](../../../docs/writing-nodes.md#testing-a-node-and-a-graph-type).
   Break each guarded line on purpose and see its test fail.
9. **Docs**: a row in the payload table under
   [Payloads](../../../docs/writing-nodes.md#payloads), and the layout's tables in
   [docs/nodes.md](../../../docs/nodes.md) beside the nodes that read it (as
   [Bins, slots and hue tables](../../../docs/nodes.md#bins-slots-and-hue-tables) does).

Building the nodes that read the type: use the `generic-nodes` skill.
