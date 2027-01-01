# Architecture

How rasl's code is built: the crates under `crates/`, the contracts between them, how to run the
binary, and how to build and test it. rasl began as a Python runtime; the Rust code replaced it
in December 2026, and the golden traces recorded from Python (`parity/`) still hold the engine
to that behaviour.

## Crates and layers

The crates depend on each other in one direction
(`app` -> `preview` -> `config` -> `runtime` | `nodes` | `devices` -> `graph` | `color` -> `signal` -> `units`),
and crates joined by `|` never depend on each other. Cargo refuses a cycle;
`crates/rasl-app/tests/layers.rs` refuses every other edge against the order.

| Crate | Owns | May depend on |
|---|---|---|
| `rasl-units` | typed quantities for settings (durations, frequencies) | nothing |
| `rasl-signal` | payloads, frames, counters, random numbers | units |
| `rasl-color` | colour models and conversions | signal, units |
| `rasl-graph` | the node contract, ports, the plan builder | signal, units |
| `rasl-nodes` | the built-in effect and colour nodes | graph, color, signal, units |
| `rasl-devices` | sACN, DDP, LIFX, Govee and MQTT nodes | graph, color, signal, units |
| `rasl-runtime` | the show thread, clocks, reloads, events | graph, color, signal, units |
| `rasl-config` | reading, building, watching and editing config files | graph and below; knobly (nodes and devices in its tests) |
| `rasl-preview` | the editor's preview | config and below |
| `rasl-app` (binaries `rasl`, `rasl-healthcheck`) | the command line and the web server | everything |
| `rasl-parity` | the golden-trace tracer and comparer | everything |

`xtask/` holds the repository's own tasks (`cargo xtask --help`) and uses no crate.

## The contracts

- **Payloads** (`rasl-signal`): a payload type is a `static PayloadType` in a single-parent tree,
  registered by name with `register_payload_type!`. A `MatrixPayload` holds an
  `Arc<Array2<f32>>` shared copy-on-write, plus `Tags` (a color's model and encoding).
  Coercion: a port of a type takes a strict ancestor by retyping it.
  A `RollingCounter` (a moment travels as a count) carries its `CountSource`, one life of the
  count, issued by `RollingCounter::start` whenever its owner starts it at 0; a node reads a
  count with a `CountReader` (steps since its last reading from the same source, never on a
  first reading or a new source), and a bool's rising edge is `rasl_signal::rose`.
- **Nodes** (`rasl-graph`): the `Node` trait: async `start` and `stop`, a synchronous
  `pull(tick, io)`, and hooks with defaults (`pull_rate`, `output_counts`,
  `validate_connections`, `apply_update`, `listens`); [writing-nodes.md](writing-nodes.md) is the guide.
  A node that `listens` is pulled at the end of every tick and pulls none of its sources, so it
  observes the show without driving it.
  Every node embeds a `NodeBase` (id, metadata, error limit) built from its `BaseNodeConfig`.
  A node type registers with `register_node!` under its config name; `parse_node_config`
  reads the base settings and the node's own serde struct (`deny_unknown_fields`) apart. Reloads are two-phase: `prepare_update` runs the node
  type's check (`NodeType::with_update`) on the old and new settings, and builds any
  restarting node, on the control side; `commit_update` only moves the result in on the
  show thread. A refused reload changes nothing. A reload may carry a transition
  (`PlanUpdate::transition`, seconds, default 0): `commit_update` hands it to
  `Node::apply_update_eased`, and a node that eases a setting moves to it over that time
  against `tick.t` (`rasl_nodes::support::Eased`); at 0 s every node steps
  exactly as before. Shared resources are held by a
  `Lease`. `rasl_graph::testing` runs a node without a runtime;
  `crates/rasl-graph/tests/contract.rs` is a worked example.
- **Time** (`rasl-graph`; node contract v2.3, owner 2026-12-17): `Node::time_model`
  says how a node's payloads depend on time: `Stateful` (the default), `Pure` (a function of
  its show time `tick.show.t`, its settings and this tick's inputs, the same for a fresh node
  and in any order of `t`) or `External` (the outside world). The builder reads it once and works out each
  output's `Seekability` (`ExecutionPlan::seekability`): `Seekable`, `ForwardOnly` (something
  stateful upstream, or a back edge) or `Live` (something external upstream, or a pushed
  output); `describe` shows both under `time`, which `python_comparable` drops for the
  recorded plan dumps (`parity/plans/`). A node that declares `Pure` proves it with `rasl_graph::testing::assert_pure`;
  `crates/rasl-nodes/tests/time.rs` classifies every node type and holds the proofs.
- **Show clocks** (`rasl-config`, `rasl-runtime`): every graph owns one show clock,
  and a node runs on the clock of the graph it is written in, so slowing, pausing or easing a
  graph moves everything inside it in step. The show's clock (the running graph's, path `""`)
  sits in the hidden root clock, which is the wall clock; a nested graph's (a node of a graph
  type, path `left` or `left/inner`) sits in its outer graph's. A graph input's plan node runs
  on the outer graph's clock.
  - **Config**: an optional settings block, `clock { rate <r>; connect <node>[.<port>]; }`,
    that never holds nodes. On a running graph block it sets the show's rate (one block across
    all running graph blocks, included files too); in a graph type's body, the default rate of
    every node of the type; on a nested graph's node, that graph's rate and, only there, a
    live rate input (one `connect`, no slice, naming a node of the graph the node line is
    written in). `rate` is show seconds per second of the outer graph's clock, a finite number
    0 or more (0 starts it paused). A nested graph's rate is its node's `rate`, else its
    type's, else 1; the show's is its block's, else 1. With no `clock` block anywhere, every
    graph runs at wall time. A type may not name a `param` `clock`.
  - **Show time and wall time**: a node reads its clock as `tick.show` (`t`, `dt`, `rate`);
    `tick.t` stays the wall clock. Waveform, Twinkle, Bands and Cycle run on show time;
    transitions, eases, smoothing and cue fades run on the wall clock, so a paused graph's
    generators freeze while a crossfade still finishes.
  - **Live rate input**: the output's first value, read each tick, is the rate relative to
    the parent from the next tick; a negative value counts as 0, a non-finite one holds the
    rate, and with no value (node disabled, failed, not yet published) the clock runs at its
    own configured or commanded rate. When a value it was following goes away (or a reload
    removes the `connect`), the rate eases from the input's last value to that rate over the
    config's `runtime { transition }` along the quintic (0 s, the default, steps it), and a
    value that comes back takes over at once. A clock with a live input, one that has had one, and
    every clock inside either are integrated on the show thread and forward-only (not
    seekable) until that graph is removed or the show restarts; the integrated part of the
    rate follows the trapezoid rule per tick, as the C++ TWarp did. The running show answers
    which clocks are seekable (`ClockSet::is_seekable`); `describe` answers for a show that
    starts with the config.
  - **Commands**: `RuntimeHandle::clock(path, ClockCommand)`, with `SetRate { rate, seconds }`,
    `Start { seconds }` and `Stop { seconds }`, each eased over wall seconds, on any graph's
    clock, the show's (`""`) included; every graph inside follows. An unknown path is
    `ClockError::NoSuchClock`, and a rate or seconds that is not a finite number
    `ClockError::Command`, both returned at once (a live clock's command is accepted and
    waits until its input goes absent). An accepted command is still dropped when an update
    in flight removes its clock or is rolled back. A clock is `commanded` while a `SetRate`
    or `Stop` left it at a rate its plan does not say; `Start` back to the plan's rate, a
    reload that edits its config rate, or its removal ends that.
  - **Reads**: `RuntimeHandle::clocks()` gives every clock of the running plan
    (`ClockReads`: the tick's wall time `at`, and per clock its path, parent, own rate, wall
    rate, show time, plan rate, `commanded` and `live`; under a paused parent a clock reports
    its own rate). The show thread writes its clock table into a triple buffer at the
    statistics interval (0.1 s), sized by the control side and handed over with the plan,
    without a lock or an allocation. `RuntimeHandle::clock_changes()` (a tokio watch) bumps
    on a command, a reload's clocks, the end of an ease, and at the statistics interval while
    any clock eases or follows a live input: on the show thread each table published wakes
    the control side through the relayed bell, which bumps it. It closes when the runtime
    is dropped.
  - **Reloads**: clocks match by path. A kept clock keeps its time, a new one starts at its
    outer graph's time, a removed graph's clock goes with its nodes, and a config rate edit
    eases over the update's transition from the moment the show takes the update (commands
    sent meanwhile wait for it too), so a late swap never moves a kept clock. Moving nodes into or out of a nested graph changes
    their ids, so they restart. The runtime refuses an update in which a kept node changes
    clock (`UpdateRefused::ClockMoved`) or a kept clock changes parent
    (`UpdateRefused::ClockReparented`); config never makes one.
  - **Cost**: no limit on nesting depth or on the number of graphs (`ClockId` is a `u32`;
    the show's table is sized at install). A clock nobody has slowed (rate 1, never
    commanded, no live input) copies its outer graph's time each tick; a held rate is one
    multiply-add; only an easing rate is integrated. Three timed tests hold this (see "Build
    and test"): 1000 unchanged nested graphs add at most 1% to a tick over the same nodes
    written flat, and twice the graphs cost at most 2.5 times as much to reload, and to load.
    CI holds it by counting instructions (`cargo xtask cost`): nesting adds at most 2% to
    a tick (1.6 to 1.8% today, longer node ids and the clock table), and a chain of graph
    types twice as deep loads in at most 2.7 times as many (about 2.3: every plan id spells its
    path, so a deep chain's work grows with the length of its ids).
  - **Golden traces**: on a clock whose chain inherits to the root, `tick.show.t` and `tick.show.dt`
    are `tick.t` and `tick.dt` bit for bit. `describe` lists the clocks under `clocks` (path,
    parent, rate, live, seekable); `python_comparable` drops them.

  | Code | When |
  |---|---|
  | `rasl/clock-syntax` | a `clock` line with values or no block, or `rate` given twice |
  | `rasl/clock-rate` | a `rate` that is not one finite number, 0 or more |
  | `rasl/clock-input` | a `connect` outside a nested graph's node, a second one, a slice, or a node or output that does not exist |
  | `rasl/duplicate-clock` | two `clock` blocks for one graph, naming both places |
  | `rasl/clock-place` | a `clock` block on a node of a registered node type |
  | `rasl/unknown-directive` | a line other than `rate` or `connect` in a `clock` block |
  | `rasl/graph-type-line` | a type's `param` named `clock` |
  | `rasl/graph-type-scope` | a type's clock `connect` naming a node outside the type |
- **Real time** (owner, 2026-12-17): `pull` and end-of-tick hooks run on the show thread
  and, in the steady state, never block, lock, make a system call, or allocate or free.
  - Outputs are double-buffered (`PortIo::acquire`, `commit`,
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
- **Errors**: a message-only error is a `thiserror` newtype over
  `String` (`UnitError`, `PayloadError`, `RngError`); an error a caller acts on carries
  fields (`NodeConfigError { field, message }`, `PayloadCoercionError`). Panics are for
  programming errors only (a duplicate port name, a bad spec shape), never for config or data.
- **Random numbers** (`rasl-signal::rng`): numpy's `SeedSequence`, `PCG64` and the `Generator`
  methods rasl calls, bit for bit against `parity/fixtures/rng.json` (recorded from numpy).
- **Config** (`rasl-config`): the one crate that names knobly (in `load.rs`). It copies
  knobly's rendered tree into its own model (`tree.rs`, positions in characters), then reads,
  expands and builds it. Error text is held by `tests/parity/` (each case's expected outcome
  in `expected.json`). The graph files shipped with rasl (`crates/rasl-config/shipped/`) are
  compiled in and resolve to `rasl:<name>.conf`. Applying (`reload`): knobly's
  watch on the config's files (`watch_files`, the watch adapter) gives the load the show
  starts from, then each load after a change (a `Load` with its `FilesVersion`, knobly's
  `graph.version`, as `load_files` gives it). knobly owns when to look (every 0.5 s; a
  change loads once two looks agree, so a half-done save is not taken) and rasl keeps no
  timer; `Watching::look_now` looks at once. The watch's thread (`ConfigWatch::feed`) hands
  each load to the watch step (`WatchThread`: SAVED) and into a latest-wins handoff slot
  (`rasl_graph::handoff`); the reload task builds it (`build`), diffs it against the running
  plan (`plan_update`, pure) and sends the update to the runtime, then publishes RELOADED or
  RELOAD_FAILED, then NEEDS_RESTART when the restart set changed (the `ui` and `runtime`
  settings that apply only at a start, against those rasl started with: a revert empties it
  again). The publisher keeps STATUS (files and running version, last reload, the running
  graph and its rates, the restart set) and the event stream (`Changes::subscribe`: STATUS
  first).
  The editor (`edit`, `view`, `written`):
  `view::describe_config` is the config as written (nodes, edges, graph types, frames, each
  line's lock), and `edit::ConfigEditor` applies a batch of edits to the files through knobly
  (comments and layout kept), builds the result as a dry run, and saves it only when it
  builds; a batch made against a files version (`graph.version`) that is no longer on disk is
  a conflict. `edit::Authoring` (from `Watching::authoring`) is the one writer of a watched
  config: after a save it has the watch look at once, so the reload starts without waiting.
- **MQTT** (`rasl-devices`; bead rasl-5fe): Home
  Assistant entities (`HassLight`, `HassButton`, `HassScene`, `HassSwitch`, `HassSelect`,
  `HassNumber`, `HassBinarySensor`, `HassSensor`, `HassEvent`;
  [docs](nodes.md#home-assistant-over-mqtt)) and float vectors on the same topics
  without discovery (`MqttIn`, `MqttOut`)
  talk to the broker through the `MqttSession` trait (`mqtt::session`: connected, publish,
  subscribe, watch). The one adapter, `RumqttcSession`, is the only code that names the MQTT
  library (`rumqttc`, pinned exactly; rustls with the public web roots, on its own tokio
  task). rasl has one broker connection, set by its environment (`MQTT_HOST`, `MQTT_PORT`,
  `MQTT_TLS`, `MQTT_TLS_CA`, `MQTT_USERNAME`, `MQTT_PASSWORD`, `MQTT_CLIENT_ID`;
  `mqtt::settings`), never by a node's settings; every MQTT node shares its session through
  the resource registry, keyed by that config, so a live reload keeps it. The session
  remembers each topic's last retained message (`MqttSession::last_retained`), which a
  controlled entity restarted by a reload restores from. Three generic nodes hold the
  lifecycles: `ControlledNode` (Home Assistant sets the state, which rasl restores and echoes:
  light, switch, select, number, `MqttIn`, each a `Controlled` model), `ReportedNode` (rasl
  publishes a value on change: binary sensor, sensor, `MqttOut`, each a `Reported` model) and `PressNode` (button,
  scene: its output is the entity's press count, so a restart keeps it); `HassEvent` publishes
  rising edges. `HassState` goes the other way: it follows an on/off entity Home Assistant owns
  (published by its MQTT Statestream) and publishes nothing. A press count and a followed state
  are each a `TopicValue`: a shared resource that folds one topic's messages into a value, with
  one subscription, held by every node that reads it, so a reload keeps the value. The Home Assistant
  topics, discovery JSON and each model's messages are pure (`homeassistant::discovery`,
  `light_state`, `light_color`, the models' functions).
  `mqtt::testing::FakeSession` is the in-memory broker the node tests use;
  `tests/mqtt_session.rs` runs one session contract against the fake and against the adapter
  on an in-process `rumqttd` broker (plain, with a login, and over TLS with a CA the test
  makes with `rcgen`), and holds the adapter's handling of refused subscriptions to a small
  scripted broker, since `rumqttd` refuses none.
- **Golden traces** (`parity/`, `rasl-parity`): the retired Python runtime's behaviour,
  recorded tick by tick on x86_64 with glibc 2.39 and numpy on its baseline kernels, is frozen
  there, and CI's `golden-traces` job holds the engine to it (`crates/rasl-parity/tests/rust_parity.rs`,
  bit-exact today). The colour maths call the C library's to match; deterministic pure-Rust
  maths compared by OKLab ΔE is the planned replacement (owner, 2026-12-17; rasl-c3x). A
  deliberate change in behaviour re-records each golden it breaks with `rasl-parity trace`;
  none is dropped. `parity/README.md` describes the format and the run rules.

- **Preview** (`rasl-preview`): `PreviewService` answers "what would these outputs show at
  these show times?" for the editor without touching the show. One worker thread at idle
  priority (`set_idle_priority`, `SCHED_IDLE`) takes one job at a time from a one-slot
  handoff (`rasl_graph::handoff`: one atomic swap, lock-free by a compile-time assertion), so
  a newer request pushes out the waiting one (`Superseded`). It loads the draft over the saved
  files (`SavedFiles`), or those files with an unsaved edit batch applied in memory
  (`PreviewRequest::with_edits`, through `rasl_config`'s editor; nothing is written), cuts
  the plan to the outputs' upstream nodes (`rasl_graph::seek`, which refuses a forward-only
  output such as `Smooth`), and ticks a headless runtime (`Runtime::headless`: its own sim
  clock, inline, no device node) at the asked times. A job whose caller dropped its
  `PreviewJob` stops before its next tick; one whose frames pass `MAX_FRAME_BYTES` (8 MiB,
  a placeholder) stops as `TooLarge`.

- **App** (`rasl-app`): `engine::Engine` loads a config and builds the runtime that runs it;
  it is the one place the crates are put together, and it links `rasl-nodes` and
  `rasl-devices` so their node types are registered. The `rasl` binary runs the show on its own thread (`ShowMode::Thread`); it is the composition root that
  starts the config reload (`rasl_config::reload::applying`, fed by `watch_files`, whose
  first load the show starts from; the watch is closed and its thread joined on exit), or
  under `--no-watch` a STATUS that never changes (`Changes::fixed`). Its web server (`server`, axum and async-graphql on the control
  side's tokio tasks) serves the API (`--api-port`/`--api-host` or the `ui`
  block; [web-api.md](web-api.md)): `GET /health`, `GET /metrics`, `/graphql` (queries and
  mutations by POST or GET, subscriptions over `graphql-transport-ws` only, no GraphiQL
  page; the socket runs subscriptions only and refuses an upgrade from another origin) and
  the built web UI from `RASL_UI_DIR`, else from `web/dist` of the checkout it was built
  from. Its schema is recorded in `crates/rasl-app/schema.graphql` (checked by
  `crates/rasl-app/tests/server.rs`), and includes the live parts: the `clocks` subscription (every clock, then again on each
  bump of `clock_changes`, until the runtime is dropped), the `clock(graph, command)` mutation (`accepted`, or refused
  `NO_SUCH_CLOCK` or `NOT_FINITE` at once), the `nodeEvents` subscription (every node's
  state, then each event, and every node again after falling behind), `clockSources` on
  `configGraph` (where each graph's rate is written: graph, node, type or nowhere), and the
  clock edits (`setClockRate`, `removeClockRate`, `setClockInput`, `removeClockInput`), the
  reload's change events (`changeEvents`, a union: STATUS first with the files and running
  versions, `settled`, the last failure and the restart set; then SAVED, RELOADED with what
  the update changed, RELOAD_FAILED with its `ReloadProblem` (a config problem placed in its
  file, an unreadable root file, a refused update, a stopped run), SUPERSEDED, NEEDS_RESTART
  and SETTLED as the publisher sends them; STATUS again after falling 64 events behind;
  nothing under `--no-watch`), and the editor's preview (`previewFrames`: frames of up to 16
  outputs at up to 600 times over a span of show time from a fresh start, for the saved
  files or with an unsaved edit batch on the running graph, from `rasl-preview`'s
  `PreviewService`, which the app starts beside the server for a watched config (one that
  cannot start is logged and left off, and the preview is refused as under `--no-watch`;
  the show runs on); a client that leaves drops its request, which stops its job; per output
  its `seekability` (`SEEKABLE`, `FORWARD_ONLY`, `LIVE`, `UNKNOWN_OUTPUT`), payload type and
  frames `[sample][row][column]`; a conflict, refused edit or build problem in `outcome`, as
  `previewEdits` answers them; `stopped` `TOO_LARGE`, `CANCELLED` (a newer preview, from
  any client, took its place) or `FAILED` with its reason; refused as edits are under
  `--no-watch`; a request out of bounds is a GraphQL error). The web UI (`web/`) reads the
  change events, node events, clocks and preview; `configChanged` stays for older clients. Counts and sequence numbers past 32 bits are `Counter`, a decimal string. It
  reads only what the runtime publishes: the statistics (ticks run, the last pull of a rate
  driver, per-node metrics), the node ledger (disabled and unstarted nodes) and when ticks
  became due (`RuntimeHandle::run_started_at`), and the config reload's STATUS (the running
  graph, the last reload, which `/health` reports). `/metrics` (`server::metrics`, encoded by
  `prometheus-client`; [metrics.md](metrics.md)) collects nothing of its own: each node's
  numbers are in its ledger cell (`rasl_runtime::NodeMeasures`), where the show thread and the
  node's background tasks write them with relaxed atomic operations, and a node counts what
  only it knows (`rasl_graph::NodeCount`: frames, problems) on counters it reports in `start`.
  The labels come from STATUS's running graph. A subscriber that sends no
  `connection_init` within 60 s is closed with 4408. A mutation by GET, or a
  POST whose body is not JSON (a form, multipart, plain text), is refused with 400, so no page on another site can change the config. The editor's part of the API:
  with a watched config, `configGraph` is the config as written,
  `previewEdits` and `applyEdits` check and save a batch through `rasl_config`'s Authoring
  (on blocking threads of the server's runtime, never the show's), and `configChanged`
  reports each reload's outcome as it ends, with `version` the files version ("" when the
  root file cannot be read); without one (`--no-watch`), `configGraph` is null, edits are
  `refused` and `configChanged` yields nothing. `nodeTypes` and `payloadTypes` come from the
  registries, with empty
  summaries. Profiling is not built (`--profile` is accepted and says so).
  `--version` prints the release version the binary was built with (`RASL_VERSION` at
  build time), else the crate's. Log lines carry colours only on a terminal without
  `NO_COLOR`. A second binary, `rasl-healthcheck` (`healthcheck`), is the container's health
  check: it exits 0 when `GET /health` on `127.0.0.1:$RASL_PORT` (default 8080) answers 200,
  else 1.

## Run

```bash
cargo run --release --bin rasl -- examples/family_room.conf              # until SIGINT or SIGTERM
cargo run --release --bin rasl -- examples/family_room.conf --validate   # load, report, exit
cargo run --release --bin rasl -- examples/family_room.conf --describe   # the graph as JSON
```

| Environment | At | What it does |
|---|---|---|
| `RASL_UI_DIR` | run time | The directory of the built web UI the server serves (default: `web/dist` of the checkout the binary was built from; `pnpm build` in `web/` writes it) |
| `RASL_VERSION` | build time | The version `--version` prints (default: the crate's version) |
| `RASL_PORT` | run time | The port `rasl-healthcheck` asks (default 8080) |
| `NO_COLOR` | run time | Set to anything but empty: no colours in log lines, even on a terminal |

The container image (`Dockerfile`) runs this binary with an entrypoint, a starter config, a
`/config` volume, ports and variables ([README: Container](../README.md#container)), on Ubuntu
24.04 (glibc 2.39, the golden traces' C library). `.github/workflows/image.yml` builds and
smoke-tests it, and on `alpha` pushes it as `ghcr.io/mcurcio/rasl:sha-<commit>`. Build it
locally from the repository root:

```bash
docker build -t rasl .
```

Device output (DDP, sACN, Govee, LIFX) is checked against bytes recorded from the Python
runtime, which drove the lights before; the Rust engine has run production since 2026-12-19. Home Assistant over MQTT is checked against an in-process
broker (`rumqttd`) only, not yet against the deployment's broker (Apache BifroMQ) or a real Home
Assistant.

## Build and test

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test --release -p rasl-parity --test rust_parity -- --ignored   # every golden trace, end to end
```

Three timed tests are `#[ignore]`d, because timing is too noisy for CI; run them locally in
a release build:

```bash
cargo test --release -p rasl-app --test nesting_cost -- --ignored --nocapture   # nesting adds at most 1% to a tick
cargo test --release -p rasl-app --test reload_cost -- --ignored --nocapture    # reload cost is linear in the graphs
cargo test --release -p rasl-app --test load_cost -- --ignored --nocapture      # load cost is linear in the graphs
```

CI counts instructions instead, under Valgrind (needs `valgrind`; about three minutes):

```bash
cargo xtask cost   # nesting adds at most 2% to a tick; twice as deep loads in at most 2.7x
```
