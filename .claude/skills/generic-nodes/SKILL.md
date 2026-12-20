---
name: generic-nodes
description: How to design and build a rasl node in the Rust crates so it can be reused - finding the lowest input type it needs (MATRIX before COLOR before one model), splitting a stateful decision from pure computation, writing the pure functions first in rasl-signal or rasl-color, placing the node in crates/rasl-nodes, putting positions and widths in fractions 0..1, and expressing a domain (such as hue) as a shipped graph type of generic nodes in crates/rasl-config/shipped. Use when adding a node, splitting or generalising one, choosing a node's input type or settings, or turning a domain-specific node into a graph type.
---

# Building a generic node

The rules live in [docs/writing-nodes.md](../../../docs/writing-nodes.md); this is the order to apply them in.
Read the linked section at each step: it holds the rule, its reason and when to break it. Mechanics (the
`Node` trait, the settings struct, `register_node!`, ports, `pull`) are in the earlier sections of the same
page, and its last section is a whole node (`Step`) to copy from.

1. **Find the lowest type the logic needs.** Write down what the computation reads: which columns, which rows,
   which invariant. If a plain matrix plus settings is enough, the port takes `MATRIX` with its width declared
   (`InputPortSpec::new(&MATRIX).components(n)`); take `COLOR`, a model (`RGB`, `OKLAB`) or a domain type
   (`HUE_TABLE`) only if the formula relies on its invariant. See
   [rule 3](../../../docs/writing-nodes.md#designing-a-node) and
   [A matrix into a color port](../../../docs/nodes.md#a-matrix-into-a-color-port).

2. **Split the decision from the computation.** If the node keeps state (hysteresis, identity, a schedule),
   make that one node writing a plain matrix with a documented layout, and the maths that reads it another node
   with no state (and `TimeModel::Pure` where it is a function of this tick's inputs). Check that a `literal`
   can stand in for the decision. See rules 1 and 8 in
   [Designing a node](../../../docs/writing-nodes.md#designing-a-node).

3. **Write the pure functions first**, as plain `pub fn`s with no I/O: in `rasl-signal` when they know no color
   (`crates/rasl-signal/src/bins.rs` is the model), in `rasl-color` when they do
   (`crates/rasl-color/src/hue_table.rs`). Test them directly before any node exists
   (`crates/rasl-signal/tests/bins.rs`;
   [Testing a node and a graph type](../../../docs/writing-nodes.md#testing-a-node-and-a-graph-type)). A
   function a real-time `pull` calls gets an `_into` form that writes into a buffer the caller keeps
   (`slot_sums_into`, `pick_into`), so the pull allocates nothing.

4. **Place the node** in `crates/rasl-nodes/src/effects/` (generic) or `crates/rasl-nodes/src/color/` (color
   formulas), as a thin adapter over those functions, declared in the folder's `mod.rs`. Name it by its
   operation and its ports by what it does with them (rule 10). Dependencies go one way:
   [Where a node lives](../../../docs/writing-nodes.md#where-a-node-lives). Choose each setting or input by who
   changes it and when (rule 7). A node with state worth keeping takes its settings in place: a reload check
   registered with `NodeType::with_update` that returns `UpdatePlan::InPlace`, and `Node::apply_update`
   ([Config reload](../../../docs/writing-nodes.md#config-reload)).

5. **Use fractions at the surface.** Every position, width or share on a port or setting is a fraction 0..1,
   hue in turns. Convert to bins only through `rasl_signal::bins::Binning`, and derive a bin count from the
   rows (`extras`, `Binning::from_rows`), never a setting that restates it. See rule 12 in
   [Designing a node](../../../docs/writing-nodes.md#designing-a-node) and
   [Units](../../../docs/nodes.md#units).

6. **Express the domain as a shipped graph type.** The domain's columns, rows and constants go in a graph type
   in `crates/rasl-config/shipped/<name>.conf` that keeps the domain's name; the nodes inside stay generic. A
   new file needs its line in `SHIPPED` (`crates/rasl-config/src/load.rs`), which compiles it in. Know what a
   graph type costs (float32 between nodes, no ranges on its settings) before choosing it. See
   [Generic nodes and domain graphs](../../../docs/writing-nodes.md#generic-nodes-and-domain-graphs) and
   [README: Node types written as graphs](../../../README.md#node-types-written-as-graphs).

7. **Follow the test layers and run the mutation probes**: pure functions over several bin counts, circular and
   linear; each node through its ports (`rasl_graph::testing::TestIo` and `testing::pull`, in the node's file);
   load errors through `rasl_config::parse_config` in `crates/rasl-config/tests/`; both sides of a layout's
   encoder and decoder; graph types through public ports only (`rasl_runtime::Ticker`,
   `crates/rasl-config/tests/hue_slots_graph.rs` is the model); one test guarding the numbers in the .conf
   (`crates/rasl-config/tests/build_path.rs`). Classify the node's time model in
   `crates/rasl-nodes/tests/time.rs` and prove a `Pure` one there with `assert_pure`; list any continuous
   setting in `crates/rasl-nodes/tests/fades.rs`; add an effect node to `TYPES` in
   `crates/rasl-nodes/src/effects/mod.rs`. Break each guarded line on purpose and see its test fail. See
   [Testing a node and a graph type](../../../docs/writing-nodes.md#testing-a-node-and-a-graph-type). Run
   `cargo test -p rasl-nodes` and `cargo test -p rasl-config`, then `cargo clippy --workspace --all-targets --
   -D warnings` and `cargo fmt --all --check`.

8. **Update the docs**: the node's section and settings table in [docs/nodes.md](../../../docs/nodes.md) (and
   the multi-input list under "Connecting to a node with more than one input" if it has several inputs), its row
   in the README's node table, and the node's doc comments (`missing_docs` is on). A new graph type gets its section
   under "Graph types shipped with rasl" and a row in the README's graph-types table. Each docs example must
   load: a test parses it.

A new payload type or column layout: use the `payload-types` skill.
