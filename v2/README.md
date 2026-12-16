# rasl in Rust (v2)

A port of the Python runtime in `src/rasl/` to Rust, one crate per Python domain. Python stays
the shipped runtime until the port reaches parity and the owner decides on a cutover. The plan,
the streams and their contracts: [rasl Rust port plan](https://claude.ai/artifact/LkH8D8aFH7mmXMmoPPGTyq).

## Crates and layers

The crate dependencies mirror the Python import layers
(`app` -> `config` -> `runtime` | `nodes` | `devices` -> `graph` | `color` -> `signal` -> `units`),
so an import against the order does not compile. Crates joined by `|` never depend on each other.

| Crate | Ports | May depend on |
|---|---|---|
| `rasl-units` | `units.py` | nothing |
| `rasl-signal` | `signal/` | units |
| `rasl-color` | `color/` | signal, units |
| `rasl-graph` | `graph/` | signal, units |
| `rasl-nodes` | `nodes/` | graph, color, signal, units |
| `rasl-devices` | `devices/` | graph, color, signal, units |
| `rasl-runtime` | `runtime/` | graph, color, signal, units |
| `rasl-config` | `config/` | runtime, nodes, devices and below; knobly |
| `rasl-app` (binary `rasl`) | `app/` | everything |
| `rasl-parity` | the parity harness | everything |

## The contracts

- **Payloads** (`rasl-signal`): a payload type is a `static PayloadType` in a single-parent tree,
  registered by name with `register_payload_type!`. A `MatrixPayload` holds an
  `Arc<Array2<f32>>` shared copy-on-write, plus `Tags` (a color's model and encoding).
  Coercion follows Python's rules: a port of a type takes a strict ancestor by retyping it.
- **Nodes** (`rasl-graph`): the `Node` trait mirrors `graph/node/protocol.py` and `base.py`:
  async `start` and `stop`, a synchronous `pull(tick, io)`, and hooks with Python's defaults
  (`pull_rate`, `output_counts`, `validate_connections`, `update_config`, `end_tick`). A node
  type registers with `register_node!` under its Python name; its config is a serde struct with
  the Python field names that flattens `BaseNodeConfig`. `rasl_graph::testing` runs a node
  without a runtime; `rasl-graph/tests/contract.rs` is a worked example.
- **Random numbers** (`rasl-signal::rng`): numpy's `SeedSequence`, `PCG64` and the `Generator`
  methods rasl calls, bit for bit against `parity/fixtures/rng.json`.
- **Parity**: Python's behavior, recorded as golden traces under `parity/`, is the reference.
  Float32 payload data matches within 4 ULP or 1e-6, float64 within 1e-12, everything else
  exactly. Each crate ports its domain's pytest functions as Rust tests of the same name.

## Build and test

```bash
cd v2
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
