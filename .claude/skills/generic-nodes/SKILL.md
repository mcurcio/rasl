---
name: generic-nodes
description: How to design and build a rasl node so it can be reused - finding the lowest input type it needs, splitting a stateful decision from pure computation, writing the pure functions first, placing the node, putting positions and widths in fractions 0..1, and expressing a domain (such as hue) as a shipped graph type of generic nodes. Use when adding a node, splitting or generalising one, choosing a node's input type or settings, or turning a domain-specific node into a graph type.
---

# Building a generic node

The rules live in [docs/writing-nodes.md](../../../docs/writing-nodes.md); this is the order to apply them in.
Read the linked section at each step: it holds the rule, its reason and when to break it. Mechanics (the class,
`Config`, ports, `pull`) are in the earlier sections of the same page.

1. **Find the lowest type the logic needs.** Write down what the computation reads: which columns, which rows,
   which invariant. If a plain matrix plus settings is enough, the port takes `MatrixPayload` with its width
   declared (`components=`); take a color or a domain type only if the formula relies on its invariant.
   See [rule 3](../../../docs/writing-nodes.md#designing-a-node) and
   [A matrix into a color port](../../../docs/nodes.md#a-matrix-into-a-color-port).

2. **Split the decision from the computation.** If the node keeps state (hysteresis, identity, a schedule),
   make that one node writing a plain matrix with a documented layout, and the maths that reads it another node
   with no state. Check that a `literal` can stand in for the decision. See rules 1 and 8 in
   [Designing a node](../../../docs/writing-nodes.md#designing-a-node).

3. **Write the pure functions first**, as module functions with no I/O: `rasl.signal` when they know no color
   (`rasl/signal/bins.py` is the model), `rasl.color` when they do. Test them directly before any node exists
   ([Testing a node and a graph type](../../../docs/writing-nodes.md#testing-a-node-and-a-graph-type)).

4. **Place the node** in `src/rasl/nodes/effects/` (generic) or `src/rasl/nodes/color/` (color formulas), as a
   thin adapter over those functions. Name it by its operation and its ports by what it does with them
   (rule 9). Imports go one way: [In this repository](../../../docs/writing-nodes.md#in-this-repository).
   Choose each setting or input by who changes it and when (rule 6). A node with state worth keeping takes
   its settings in place with `update_config`
   ([Config reload](../../../docs/writing-nodes.md#config-reload)).

5. **Use fractions at the surface.** Every position, width or share on a port or setting is a fraction 0..1,
   hue in turns. Convert to bins only through `rasl.signal.bins.Binning`, and derive a bin count from the rows
   (`extras`, `Binning.from_rows`), never a setting that restates it. See rule 11 in
   [Designing a node](../../../docs/writing-nodes.md#designing-a-node) and
   [Units](../../../docs/nodes.md#units).

6. **Express the domain as a shipped graph type.** The domain's columns, rows and constants go in a graph type
   in `src/rasl/config/shipped/<name>.conf` that keeps the domain's name; the nodes inside stay generic. Know
   what a graph type costs (no width check through its inputs, float32 between nodes, no ranges on its
   settings) before choosing it. See
   [Generic nodes and domain graphs](../../../docs/writing-nodes.md#generic-nodes-and-domain-graphs) and
   [README: Node types written as graphs](../../../README.md#node-types-written-as-graphs).

7. **Follow the test layers and run the mutation probes**: pure functions over several bin counts, circular and
   linear; each node through its ports; both sides of a layout's encoder and decoder; graph types through public
   ports only; one test guarding the numbers in the .conf. Break each guarded line on purpose and see its test
   fail. See [Testing a node and a graph type](../../../docs/writing-nodes.md#testing-a-node-and-a-graph-type).

8. **Update the docs**: the node's section and settings table in [docs/nodes.md](../../../docs/nodes.md) (and
   the multi-input list under "Connecting to a node with more than one input" if it has several inputs), its row
   in the README's node table, and the file tree in the `src/rasl/nodes/__init__.py` docstring. A new graph type
   gets its section under "Graph types shipped with rasl" and a row in the README's graph-types table. Each
   docs example must load: a test parses it.

A new payload type or column layout: use the `payload-types` skill.
