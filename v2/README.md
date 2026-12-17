# rasl in Rust (v2)

A port of the Python runtime in `src/rasl/` to Rust, one crate per Python domain. Python stays
the shipped runtime until the port reaches parity and the owner decides on a cutover. The plan,
the streams and their contracts: [rasl Rust port plan](https://claude.ai/artifact/LkH8D8aFH7mmXMmoPPGTyq).

## Crates and layers

The crate dependencies mirror the Python import layers
(`app` -> `config` -> `runtime` | `nodes` | `devices` -> `graph` | `color` -> `signal` -> `units`),
and crates joined by `|` never depend on each other. Cargo refuses a cycle;
`rasl-app/tests/layers.rs` refuses every other edge against the order, as Python's
import-linter does.

| Crate | Ports | May depend on |
|---|---|---|
| `rasl-units` | `units.py` | nothing |
| `rasl-signal` | `signal/` | units |
| `rasl-color` | `color/` | signal, units |
| `rasl-graph` | `graph/` | signal, units |
| `rasl-nodes` | `nodes/` | graph, color, signal, units |
| `rasl-devices` | `devices/` | graph, color, signal, units |
| `rasl-runtime` | `runtime/` | graph, color, signal, units |
| `rasl-config` | `config/` | graph and below; knobly (nodes and devices in its tests) |
| `rasl-app` (binary `rasl`) | `app/` | everything |
| `rasl-parity` | the parity harness | everything |

## The contracts

- **Payloads** (`rasl-signal`): a payload type is a `static PayloadType` in a single-parent tree,
  registered by name with `register_payload_type!`. A `MatrixPayload` holds an
  `Arc<Array2<f32>>` shared copy-on-write, plus `Tags` (a color's model and encoding).
  Coercion follows Python's rules: a port of a type takes a strict ancestor by retyping it.
- **Nodes** (`rasl-graph`): the `Node` trait mirrors `graph/node/protocol.py` and `base.py`:
  async `start` and `stop`, a synchronous `pull(tick, io)`, and hooks with Python's defaults
  (`pull_rate`, `output_counts`, `validate_connections`, `apply_update`).
  Every node embeds a `NodeBase` (id, metadata, error limit) built from its `BaseNodeConfig`.
  A node type registers with `register_node!` under its Python name; `parse_node_config`
  reads the base settings and the node's own serde struct (Python's field names,
  `deny_unknown_fields`) apart. Reloads are two-phase: `prepare_update` runs the node
  type's check (`NodeType::with_update`) on the old and new settings, and builds any
  restarting node, on the control side; `commit_update` only moves the result in on the
  show thread. A refused reload changes nothing. A reload may carry a transition
  (`PlanUpdate::transition`, seconds, default 0): `commit_update` hands it to
  `Node::apply_update_eased`, and a node that eases a setting moves to it over that time
  against `tick.t` (`rasl_nodes::support::Eased`); at 0 s every node steps
  exactly as before. Shared resources are held by a
  `Lease`. `rasl_graph::testing` runs a node without a runtime;
  `rasl-graph/tests/contract.rs` is a worked example.
- **Time** (`rasl-graph`, Rust only; node contract v2.3, owner 2026-12-17): `Node::time_model`
  says how a node's payloads depend on time: `Stateful` (the default), `Pure` (a function of
  `tick.t`, its settings and this tick's inputs, the same for a fresh node and in any order of
  `t`) or `External` (the outside world). The builder reads it once and works out each
  output's `Seekability` (`ExecutionPlan::seekability`): `Seekable`, `ForwardOnly` (something
  stateful upstream, or a back edge) or `Live` (something external upstream, or a pushed
  output); `describe` shows both under `time`, which `python_comparable` drops for the parity
  plan dumps. A node that declares `Pure` proves it with `rasl_graph::testing::assert_pure`;
  `rasl-nodes/tests/time.rs` classifies every node type and holds the proofs.
- **Real time** (owner, 2026-12-17): `pull` and end-of-tick hooks run on the show thread
  and, in the steady state, never block, lock, make a system call, or allocate or free.
  - Outputs are double-buffered as Python's `OutputPort` (`PortIo::acquire`, `commit`,
    `previous`; `OutputBuffers`): published after the pull, buffers kept for good and lent
    through `Arc::get_mut`, a third allocated only when a reader holds a frame past the next
    publish (counted: `OutputBuffers::fallbacks`).
  - All device I/O runs in other tasks, fed through `rasl_graph::mailbox` (latest-wins
    `Mailbox`, every-value `Queue`, both wait-free). Show-side writers do not wake their
    readers: the runtime rings a `Bell` once per tick and a relay thread wakes them, so the
    show thread's only system call besides its tick sleep is that one futex wake.
  - Pushed frames (`PushSink`) are latest-wins per slot, batches atomic and bounded; the
    show thread hands what it releases to control, and counts any it has to free itself
    (`frames_freed_on_show`, when that queue overflows).
  - `rasl_graph::testing::alloc` counts a pull's allocator calls; the contract tests show
    a pull at zero, and `rasl-runtime`'s `alloc_check` a builder-made plan (back edge,
    three rates, merged and sliced inputs, a failing node, late ticks, reports) at zero
    over 400 ticks. Frames the show would free go to control through a bounded queue;
    overflow is counted (`frames_freed_on_show`), as are buffer fallbacks.
  - Not yet covered (each tracked):
    - a plan update: deriving rates and routing (rasl-s7d), and freeing what a reload
      replaces (rasl-v22e), both the owner's call;
    - code inside a node: its error value (a `&'static str` message costs nothing), a panic
      message, nodes that build a new array or header every pull (rasl-r7t, rasl-c9r);
    - coercing and device-model input ports, and colour sources on a sliced, merged or
      repeated port (five ports in the shipped hyperhdr and family_room plans; rasl-r4a);
    - the first time a node, sink, late sink or tracing callsite is seen.
- **Node events** (`RuntimeHandle::events`, a tokio broadcast of `NodeEvent`; a snapshot
  with `RuntimeHandle::node_states`): each node object has a latest-value cell in the
  runtime's ledger (`rasl-runtime/src/ledger.rs`), written with atomic operations by
  whoever acts on it (the show thread for failed, recovered, disabled and in-place updates;
  the control side for started, start failed and stopped). An event is self-contained: the
  node's state (`NodeState`), its latest transition, its counts by kind, and a per-object
  sequence number. The control side sends each changed node's event every
  `Runtime::EVENT_INTERVAL` (0.1 s), with how many transitions it folded together, so a
  node failing every tick costs one message per interval.
- **Leak check**: `rasl_runtime::testing::assert_released(&runtime)`, after a run, fails if
  a node is still started or left unfreed, a background task started through its context
  is alive, a resource is still held, a push slot has no node, or a mailbox is left on the
  runtime's bells; `assert_released_since(&runtime, alive_tasks())` also counts tokio tasks
  against a baseline, for tasks a node or resource spawned itself. Every runtime and device
  integration test that runs a runtime calls one of them.
- **Time**: every frame is stamped on one clock, `rasl_signal::monotonic` (the runtime's, which
  `NodeContext::now` and `TickContext::wall_time` read).
- **Errors**: a message-only error whose text is Python's is a `thiserror` newtype over
  `String` (`UnitError`, `PayloadError`, `RngError`); an error a caller acts on carries
  fields (`NodeConfigError { field, message }`, `PayloadCoercionError`). Panics are for
  programming errors only (a duplicate port name, a bad spec shape), never for config or data.
- **Random numbers** (`rasl-signal::rng`): numpy's `SeedSequence`, `PCG64` and the `Generator`
  methods rasl calls, bit for bit against `parity/fixtures/rng.json`.
- **Config** (`rasl-config`): the one crate that names knobly (in `load.rs`). It copies
  knobly's rendered tree into its own model (`tree.rs`, positions in characters as Python
  counts them), then reads, expands and builds it as `rasl.config` does. Error text matches
  Python's (`tests/parity/`, regenerated by `tests/parity/generate.py`). The graph files
  shipped with rasl (`src/rasl/config/shipped/`) are compiled in and resolve to
  `rasl:<name>.conf`. Not ported yet: reload, watch, locks and the editor (edit, view).
- **Parity**: Python's behavior, recorded as golden traces under `parity/`, is the reference.
  Until cutover the reference is Python on x86_64 with glibc 2.39 and numpy on its baseline
  kernels only (`NPY_DISABLE_CPU_FEATURES`), and Rust calls the C library's maths; after
  cutover, deterministic pure-Rust maths compared by OKLab ΔE (owner, 2026-12-17; rasl-c3x).
  Float32 values compare within 4 ULP or 1e-6, float64 within 1e-12, everything else exactly.
  Each crate ports its domain's pytest functions as Rust tests of the same name.

- **App** (`rasl-app`): `engine::Engine` loads a config and builds the runtime that runs it;
  it is the one place the crates are put together, and it links `rasl-nodes` and
  `rasl-devices` so their node types are registered. The `rasl` binary ports `rasl.app.cli`
  and runs the show on its own thread (`ShowMode::Thread`). Not ported yet: the web server
  (`/health`, the GraphQL APIs, the static UI), reload on change and profiling; asking for
  the web server without `--headless` is refused, the others are accepted and say so.

## Run

```bash
cd v2
cargo run --release --bin rasl -- ../family_room.conf              # until SIGINT or SIGTERM
cargo run --release --bin rasl -- ../family_room.conf --validate   # load, report, exit
cargo run --release --bin rasl -- ../family_room.conf --describe   # the graph as JSON
```

Device output (DDP, sACN, Govee, LIFX) is checked against Python's bytes only; no real light
has been driven by the Rust port yet.

## Build and test

```bash
cd v2
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test --release -p rasl-parity --test rust_parity -- --ignored   # every golden trace, end to end
```
