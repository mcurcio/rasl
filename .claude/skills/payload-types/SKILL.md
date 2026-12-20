---
name: payload-types
description: Checklist for adding a rasl payload type or a column layout in the Rust crates - deciding whether a new type is needed at all, the static PayloadType and its parent in the type tree, register_payload_type!, the class_name, domain and components fields, the validate function as the one validity check, coercion (PayloadType::coerce, from_data, coerces_from, PayloadCoercionError), the mix function, degrading on clone (clone_payload_like), the #[repr(usize)] column enum and its *_LAYOUT string, the tests and the docs. Use when adding a payload type, defining the columns of a matrix that crosses ports, or changing how a port coerces one type into another.
---

# Adding a payload type or a layout

Each step links its section of [docs/writing-nodes.md](../../../docs/writing-nodes.md), which holds the rule and
its reason; [Designing a payload type](../../../docs/writing-nodes.md#designing-a-payload-type) has them all.
The type machinery is in `crates/rasl-signal/src/payload.rs`; `HUE_TABLE` in
`crates/rasl-color/src/hue_table.rs` is the worked example of a matrix type with an invariant.

1. **Does a reader rely on an invariant it cannot cheaply recheck?** (A column that sums to 1, a fixed shape
   with meaning.) No: do not add a type. Give the columns a `#[repr(usize)]` enum, a width `const` and a
   `*_LAYOUT` string, declare the width on each port (`InputPortSpec::components`), and skip to step 8. See
   rule 3 in [Designing a node](../../../docs/writing-nodes.md#designing-a-node).
2. **Pick the parent and the crate.** Declare a `static PayloadType` with `parent` set to `MATRIX` for numbers
   in rows (or the most specific matrix type whose data you hold), `FRAME_PAYLOAD` for anything else. Build it
   from `PayloadType::plain(class_name, domain, parent, components, kind)` with `..`, setting only the
   overrides you need. A color-free type goes in `rasl-signal`, a color-domain type in `rasl-color`. Register
   its names with `register_payload_type!(TYPE, "name")`; two types claiming one name panic on the first read
   of the registry.
3. **Set the descriptor fields**: `class_name` (what messages and `describe` print), `domain` (the type's
   introspection name), `components` when the width is fixed, and `kind` (`PayloadKind::Matrix` or
   `Counter`).
4. **Make `validate` the one check**: return `PayloadError` for every broken invariant. `MatrixPayload::of_type`
   and every retyping run it, so no invalid payload of the type exists anywhere. Give the type a constructor
   that goes through it (`hue_table::new_hue_table`), and put the rules in one `pub fn` the check calls
   (`hue_table::check`).
5. **Coercion.** `PayloadType::coerce` retypes a matrix from a strict ancestor: it checks `components`, then
   runs `from_data` if set, else retypes (which runs `validate`), and refuses with `PayloadCoercionError`, the
   check's message kept. Set `from_data` only to build the type another way (`COLOR` reads a plain matrix as
   sRGB). A type that must never be made from a more general payload sets `coerces_from` to return `false`
   (`COUNTER`). Touch `coerced_type` and `is_compatible_with` only for a family like the color models.
6. **Mixing.** Set `mix` (`mix_linear`, or the type's own `MixFn`) if two payloads of the type blend in a
   crossfade; leave it `None` (switch halfway) for a mask, a table or discrete values. It is not inherited.
7. **Check degrading on clone**: a node that keeps its input's type builds output with
   `rasl_nodes::support::clone_payload_like`, which falls back to the nearest ancestor when `validate` refuses
   the data. Make sure that fallback is what a reader should see, and that the fast path that skips the copy
   (`keeps_type`, `type_like` in `crates/rasl-nodes/src/support.rs`) agrees for your type.
8. **Layout in one module**: the column enum, the width `const` and the `*_LAYOUT` string sit beside the type
   (or the layout's pure functions), and every port description starts from the string (`hue_table::Col`,
   `COLUMNS`, `TABLE_LAYOUT`; `bins::SlotCol`, `SLOT_COLUMNS`, `SLOTS_LAYOUT`).
   `crates/rasl-nodes/src/color/tests/graph.rs` checks that every hue-table input describes its layout; add the
   same check for a new layout. One encoder and one decoder of the layout, tested from both sides.
9. **Tests**: the check refusing each broken invariant, and a plain matrix coercing through a port of the type
   only when valid (as `crates/rasl-color/tests/test_hue_table.rs` does); a cloning node degrading to the base
   (`crates/rasl-nodes/src/effects/same_as_hue_table.rs`); a port refusing a wrong width when the config loads
   (`crates/rasl-config/tests/`, through `parse_config`). See
   [Testing a node and a graph type](../../../docs/writing-nodes.md#testing-a-node-and-a-graph-type).
   Break each guarded line on purpose and see its test fail. Run the changed crates' tests, `cargo clippy
   --workspace --all-targets -- -D warnings` and `cargo fmt --all --check`.
10. **Docs**: a row in the payload table under
    [Payloads](../../../docs/writing-nodes.md#payloads), and the layout's tables in
    [docs/nodes.md](../../../docs/nodes.md) beside the nodes that read it (as
    [Bins, slots and hue tables](../../../docs/nodes.md#bins-slots-and-hue-tables) does). The web API's
    `payloadTypes` lists the type from the registry with nothing more to do.

Building the nodes that read the type: use the `generic-nodes` skill.
