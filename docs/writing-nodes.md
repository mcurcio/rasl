# Writing a node

This page explains how to write a node type in rasl's Rust crates. It covers the trait a node implements, how
it registers its type name, how it reads its settings and declares its ports, what it does on each tick, push
sources, its lifecycle and live reload, the payload types it reads and writes, where a built-in node lives, and
the shape a node should take ([Designing a node](#designing-a-node)): how generic nodes and a domain's graph
types split the work ([Generic nodes and domain graphs](#generic-nodes-and-domain-graphs)), when and how to add
a payload type ([Designing a payload type](#designing-a-payload-type)), and how each layer is tested
([Testing a node and a graph type](#testing-a-node-and-a-graph-type)). It ends with a small worked node. The
built-in node types and their settings are in the [README](../README.md#node-types) and [nodes.md](nodes.md);
how a config file wires nodes together is in [README: Configuration](../README.md#configuration).

rasl began as a Python runtime, and the Rust crates, a port of it, keep its config files, node and setting
names and rules (some doc comments still name the Python original).

## The parts of a node

A node type is:

- a settings struct that serde reads (`Deserialize`) and schemars describes (`JsonSchema`);
- a node struct that implements the `Node` trait (`rasl_graph::Node`);
- a `build` function that reads the settings and returns `Box<dyn Node>`;
- a `NodeType` value registered with `register_node!`, which names the type and points at `build` and the
  settings' schema.

The config layer builds each node by calling its type's `build` with the node's settings as a `ConfigValue` (a
`serde_json::Value` map, the node's `id` included). `build` refuses bad settings with a `NodeConfigError`, which
the config shows on the directive's line.

Every node embeds a `NodeBase` (its id, the metadata it puts on frames, its error limit), built from the
`BaseNodeConfig` part of its settings. The `Node` trait asks for five accessors (`base`, `base_mut`, `inputs`,
`outputs`, `as_any`); every other hook has a default.

These are the imports a node in `rasl-nodes` usually needs:

```rust
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, FrameHeader, InputPortSpec, Node, NodeConfigError,
    NodeContext, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, UpdatePlan,
    Wiring,
};
use rasl_signal::{Frame, MatrixPayload, BOOL, MATRIX};    // payload types
use rasl_color::{COLOR, RGB};                            // color payload types, when needed
use rasl_units::{Duration, Frequency};                    // typed settings, when needed
use serde::Deserialize;

use crate::support::{check, matrix_of, node_accessors, parse, schema, NodeBase};
```

`crate::support` (`crates/rasl-nodes/src/support.rs`) holds what every node in `rasl-nodes` shares: strict
settings parsing (`parse`, `with_base!`), the schema (`schema`), bound checks with the config's messages
(`check`), the five accessors (`node_accessors!`), frame headers (`header`, `blank_header`, `stamp`,
`stamp_from`, `like`), and `clone_payload_like`. `with_base!` and `node_accessors!` are private to the crate. A
node in another crate (as in `rasl-devices`) uses `rasl_graph::parse_node_config` and
`rasl_graph::node_config_schema` and writes the accessors itself; `crates/rasl-graph/tests/contract.rs` is a
whole node written that way.

Good models among the built-in nodes:

| Node | File | Shows |
|---|---|---|
| `RangeMap` | `crates/rasl-nodes/src/effects/range_map.rs` | A plain transform: one input, one output, checked settings, a pass-through output |
| `Threshold` | `crates/rasl-nodes/src/effects/threshold.rs` | State kept between ticks, `tick.dt`, `Duration` settings, a reload taken in place |
| `Smooth` | `crates/rasl-nodes/src/effects/smooth.rs` | A feedback input, continuous settings |
| `ConsoleSink` | `crates/rasl-nodes/src/debug/console_sink.rs` | A sink that drives the tick rate with `pull_rate`, `start` and `stop` |
| `SineSource` | `crates/rasl-nodes/src/debug/sine_source.rs` | A push source that writes from a background task |
| `Crossfade` | `crates/rasl-nodes/src/effects/crossfade.rs` | `validate_connections`: refusing a config that leaves inputs unconnected |
| `Gain` (a test node) | `crates/rasl-graph/tests/contract.rs` | The whole contract on one page, outside `rasl-nodes` |

## Registering a type name: `register_node!`

```rust
register_node!(NodeType::new("StepNode", NodeKind::Transform, StepNode::build, schema::<StepConfig>)
    .with_aliases(&["Step"]));
```

`NodeType::new(name, kind, build, schema)` names the type; `kind` is `NodeKind::Source`, `Transform` or `Sink`.
The `with_*` methods add the rest: `with_aliases`, `with_update` (a reload check), `with_continuous`,
`with_positional` and `with_plan_warnings`, each below. A config can use the name or any alias:
`node Step gate { ... }` and `node StepNode gate { ... }` are the same. The built-in nodes register a long name
and a short alias.

`register_node!` submits the `NodeType` to an `inventory` collection, so the registry
(`rasl_graph::node_registry`, `get_node_type`, `list_node_types`) holds every type of every crate linked into
the binary, with no list to keep. Two consequences:

- The module that registers must be compiled: declare it (`pub mod step;`) in its parent `mod.rs`.
- The crate must be linked. The `rasl` binary links `rasl-nodes` and `rasl-devices`
  (`use rasl_nodes as _;` in `crates/rasl-app/src/engine.rs`). A test crate that needs the registry names the
  crate the same way (`crates/rasl-nodes/tests/time.rs`).

Names are global to the binary. When two types claim one name, the first read of the registry panics, naming
both, and rasl does not start (`crates/rasl-graph/tests/registry_clash.rs`). Pick names no built-in uses.

The web API and `rasl --describe` report `Node::type_name`, which is the Rust struct's name without its path
(`StepNode`), not the name the config used.

## Settings

A node's settings are a struct with `#[derive(Deserialize, schemars::JsonSchema)]` and
`#[serde(deny_unknown_fields)]`, so a misspelt directive is refused and named. Name each field as the directive
the config writes. The base settings (`id`, `metadata`, `max_consecutive_errors`: `BaseNodeConfig`) are read
apart from the node's own by `rasl_graph::parse_node_config`, so that `deny_unknown_fields` still works and an
error names its setting. In `rasl-nodes` the struct keeps the base beside its own fields:

```rust
fn half() -> f64 {
    0.5
}

/// Settings of a Step node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StepConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Values at or above this become 1; 0 to 1.
    #[serde(default = "half")]
    #[schemars(description = "Values at or above this become 1", range(min = 0.0, max = 1.0))]
    pub level: f64,
    /// Write 0 where the value is at or above `level`.
    #[serde(default)]
    #[schemars(description = "Write 0 where the value is at or above level")]
    pub invert: bool,
}

crate::support::with_base!(StepConfig);

impl StepConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a `level` outside 0..1.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::range("level", c.level, 0.0, 1.0)?;
        Ok(c)
    }
}
```

- `crate::support::parse` reads the base and the node's own settings and puts the base in `base`.
  `with_base!` lets it.
- serde checks types and fills defaults; anything more is checked after parsing, as `parse` does here. Return
  `NodeConfigError::field(name, message)` for one setting and `NodeConfigError::node(message)` for the whole
  node. `check` has `ge`, `gt`, `le`, `range`, `finite` and `min_length`.
- The schema (`schema::<StepConfig>`, which calls `rasl_graph::node_config_schema`) is what the editor shows,
  with the base settings added and no others allowed. The config layer refuses a setting the schema does not
  list. The `range` and `description` attributes go into it; they do not check anything, so check bounds in
  `parse` too.
- A source with a frame rate takes `#[serde(default)] fps: Option<rasl_graph::Fps>`: a `Frequency` from 0.1 to
  1000 Hz.

Each field is one directive in the node's block. [nodes.md: How settings are written](nodes.md#how-settings-are-written)
explains how directives become values: a repeated directive is a list, a bare directive is `true`, a nested
block is a map.

For a time or a rate, type the field as `rasl_units::Duration` or `rasl_units::Frequency`. A config then writes
`200ms`, `2s`, `30hz` or `30fps`, and the node reads `.seconds()` or `.hz()`. `Threshold` and `ConsoleSink` do
this.

To accept values on the node's own line, after its id (as `node Color rgb rgb;` does), register a
`PositionalFn` with `with_positional`. It gets the words as plain words and as written, and returns a map of
settings by name, which are read with the rest; return an error message to refuse them. Without one, any value
there is refused. `crates/rasl-nodes/src/color/color_node.rs` has an example.

## Ports

A node builds its ports when it is built, as two `PortSpecs` it keeps and returns from `inputs` and `outputs`:

```rust
inputs: PortSpecs::new([("input", InputPortSpec::new(&MATRIX))]),
outputs: PortSpecs::new([("out", OutputPortSpec::new(&BOOL).count_of("input"))]),
```

The name is the port's name, the one a config's `connect` line uses. A source has `PortSpecs::empty()` inputs;
a sink has empty outputs. Because ports are built in `build`, a setting may decide them: `ConsoleSink` names its
input after its `input_port` setting, and `Compose` makes one input per name in its `ports { }` block.

`InputPortSpec::new(accepts)` takes one payload type (`&MATRIX`, `&COLOR`) or a registered name (`"matrix"`,
`"color:rgb"`). Builder methods set `count`, `describe`, `components`, `values_multiple_of` and `feedback`. The
other fields are public: set `accepts`, `device_model` and `refuses` on the value after `new`.

- `accepts` is the list of payload types taken, each with its descendants. A connection is refused at load,
  with the file and line, when the source's type is not accepted. A port accepts its own type and its
  descendants, so do not list a type beside its ancestor: `MATRIX` and `COLOR` together is `MATRIX`.
  - `MATRIX` accepts every matrix, so colors and bools too.
  - `COLOR` accepts any color model, and a plain k x 3 matrix as sRGB (the port coerces it). A node whose maths
    needs one model converts inside with `rasl_color::color_rows(payload, &OKLAB)` or
    `rasl_color::to_model(color, &RGB)`, and only then (see rule 6 under Designing a node).
  - A specific model such as `RGB` accepts only that model: any other is refused at load, never converted by
    the port. A list of models (the `rgb|oklab` of the owner's wording) accepts any of them; `Lift` builds its
    list from `rasl_color::LIGHT_TYPES`.
  - `BOOL` accepts only bools.
- `count` is a `CountSpec`: `Any` (the default), `Fixed(n)`, or `CountSpec::range(min, max)`.
- `values_multiple_of`, when set, is a number the total values supplied (rows x components) must be a multiple
  of. Where every source's rows and width are known at load, a total that is not is refused there (`Reshape`
  uses it); otherwise the node checks each frame. It is for flat values the node regroups itself.
- `components`, when set, is the number of columns per element a plain matrix port takes (`SlotSum`'s `slots`
  takes rows of 3: `components(SLOT_COLUMNS)`). A source of a known other width is refused at load, and a frame
  built from several sources is that wide; a width known only when the graph runs is the node's to check. A
  graph type's input passes on what feeds it without this check, so a source of the wrong width into a graph
  type (the `HueSlice` graph type's `slots`) loads, and the inner node refuses each frame.
- `feedback()` makes it a feedback port: a connection into it is always a back edge, left out of the cycle
  search, so a loop closed through it builds with no cycle warning (`Smooth`'s `rate`). It reads the frame its
  source published by the end of the previous tick, even outside a loop (one tick of lag). Use it for a control
  input that may close a loop.
- `device_model`, on a sink's port, is its device's color type (`Some(&rasl_color::RGB)` on `DdpSink` and
  `SacnUniverse`): every color source is converted to it on input, each on its own before the rows of several
  sources are merged; a plain matrix stays raw. It is the one place a port converts between models.
- `refuses` lists types the port refuses although `accepts` takes them (with their descendants), at load and on
  each frame. `Color` refuses `LEVELS`: it labels a plain matrix with its model, and device levels are no color
  in any model.

`OutputPortSpec::new(produces)` takes exactly one payload type or name. Declare what the port really emits: a
node whose output type depends on its settings (like `Compose`'s `output_type`) builds the spec from the
resolved type. Builder methods set `count`, `describe`, `same_as`, `keeps`, `components`, `count_of` and
`pushed`.

`same_as(&["input"])` marks a pass-through output: one that passes on whatever payload type and element count
arrive at the named input, as a filter that keeps colors colors does (`Smooth`, `RangeMap`). When the graph is
built, the output is typed as whatever feeds that input, followed through chains of such nodes, so
`Color -> Smooth -> LifxSink` loads and `Waveform -> Smooth -> LifxSink` is refused. With nothing feeding the
input, or sources of different types, the output has its `produces` type. The plan fixes each output's type
once, and a node reads it with `io.carries(port)`, so the type the plan reported is the type the frame has.
`same_as` may name several inputs (`Math` does): the first one a type feeds sets it. `joins(rule)` makes the
one type from all of them instead (`Crossfade`, with `rasl_color::payloads::common_type`), and the node converts its inputs to
`io.carries(port)`. In a loop the type
comes from the inputs fed from outside it. `keeps` (a `Keeps`) limits
what is passed on: `Keeps::Family("color".into())` makes the output follow only a feed that is a color type, so
a plain matrix or a bool beside a color does not set it (`Math`, `Reshape`); `Keeps::OneOf(types)` names the
types. A node that passes a type through writes it with `crate::support::clone_payload_like(payload, data)`.

A name that no payload is registered under makes the connection fail with a list of the registered names.

### Element counts

Every connected port's element count is fixed when the config is loaded, and never depends on which sources
have written. A node says where each output's count comes from, in one of three ways:

- **From its settings:** `count(CountSpec::Fixed(n))` on the output, from a setting (`SineSource`'s
  `output_channels`, a literal's value).
- **From an input:** `same_as` (type and count) or `count_of("input")` (count only, for an output whose type is
  its own, such as `ColorCorrection`'s).
- **Computed:** the `Node::output_counts` hook. It receives each input's `InputSize { count, components }`
  (either may be `None`: not connected, or unknown) and returns sizes by output port name. Return
  `InputCountError { port, message }` when the inputs do not fit together; the error is placed on a connect line
  into that port. `Reshape`, `Math`, `Compose` and `SlotSum` do this.

An input's count is the furthest element its connections write: a target slice's end, or its start plus what
the source supplies (the source slice of its count, times `repeat`). A fixed input count must hold them. A
connection is refused at load, on its connect line, when its source's count cannot be resolved, when it supplies
another number of elements than its target slice takes, or when it writes past the end of its port. A frame
built for an input always has the input's count; elements a source has not written yet are zero.

`connect <source>;` with no port name works only when the receiving node has exactly one input, or
declares one of them the default (`PortSpecs::with_default`). Give a node with several inputs a short,
clear name for each.

### Checking connections

Implement `validate_connections(&self, incoming: &[Edge])` to refuse a graph that does not connect the node the
way it needs. It is called once all edges are known, with the edges that end at this node; each has `source`,
`source_port`, `target` and `target_port`. Return `Err(message)`; the message is shown when the config is
loaded.

## Each tick: `pull`

### How ticks happen

Sinks set the pace. A node whose `pull_rate` returns `Some(hz)` is a rate driver: it is pulled `hz` times a
second, counted from the same start as every other driver. At each tick the runtime pulls each due driver, and
before that, every node upstream of it, each at most once per tick. A node that no rate driver depends on is
started but never pulled, and `rasl --validate` warns about it.

```rust
fn pull_rate(&self, _wiring: &Wiring) -> Option<f64> {
    Some(self.fps)
}
```

The rate is read when the runtime is built and after each reload. It must be a positive, finite number, or
`None` (this node does not drive the graph: it runs only when a driver downstream pulls it). Anything else
stops the runtime with an error naming the node. Check the setting when it is parsed, so the config is refused
on its line instead.

A node whose rate depends on what is connected reads its wiring (the names of its ports that have edges):

```rust
fn pull_rate(&self, wiring: &Wiring) -> Option<f64> {
    wiring.has_input("dmx").then(|| self.config.fps.hz())   // drives only when something feeds dmx (SacnUniverse)
}
```

### Listeners

A node that returns `true` from `listens` takes what others publish without taking part in the show
(`Recorder`, `crates/rasl-nodes/src/recorder/mod.rs`, is the one there is). It runs once at the end of every
tick, after every sink, and runs none of its sources: each input holds its source's latest frame, whoever
made it run, and `io.updated(port)` says whether that was published in this tick. So adding one changes
nothing about when other nodes run, or what they compute.

It has no outputs and no pull rate (the runtime refuses it otherwise), its failures stop nobody, and an input whose source nothing else runs stays empty, which
`rasl --validate` and the log warn about. A read by a listener does not count towards a source's wiring for
`restart_on_wiring_change`, unless only listeners read that source.

### What `pull` does

`pull(&mut self, tick, io)` reads its input ports, computes, and writes its output ports. It is synchronous:
compute never awaits, and I/O belongs in a background task (below).

```rust
fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
    let Some(frame) = io.read("input")?.cloned() else {
        return Ok(());
    };
    let data = matrix_of(&frame, self.base.id())?.data();
    let mask = data.mapv(|v| if v >= self.level { 1.0 } else { 0.0 });
    io.write("out", frame.with_payload(MatrixPayload::of_type(&BOOL, mask, Default::default())?))
}
```

This version builds a new array each pull; the [Step example](#example-a-step-node) fills its output in place
instead.

- `io.read(port)` returns the port's frame for this tick, or `None`. It is `None` when nothing is connected
  (`io.connected(port)` says whether something is) and when the upstream node has not written anything yet.
  Always handle `None`. Clone the frame (`.cloned()`) before writing an output: a clone shares its data, and it
  frees `io` for the write.
- `io.write(port, frame)` hands a frame the node built downstream. It is published (readers see it) when the
  pull ends. A node that writes nothing in a tick leaves its last frame in place: downstream nodes read the frame
  it last wrote.
- An input fed by one whole connection gets the upstream frame as it was written. An input fed by slices,
  repeats or several connections gets a frame built in the port's own buffers, of the type the port takes.
- An `Err(NodeError)` from `pull` is logged against the node, and what the failed pull wrote is never
  published. A panic in `pull` counts the same as an error. The node is pulled again next tick. After
  `max_consecutive_errors` failures in a row (the config's `runtime` block, 10 by default, or the node's own
  setting) the node is disabled until a config reload changes it. `NodeError::new` takes a `&'static str`
  (which costs nothing) or a `String`.

`TickContext`:

| Field | Meaning |
|---|---|
| `tick` | Ticks run since the runtime started, from 0. |
| `t` | Wall-clock seconds since the runtime started, at the moment the tick was due (not when it ran). Never stretches. |
| `dt` | Wall-clock seconds since this node was last pulled; never negative. |
| `wall_time` | The tick's due time on the runtime's monotonic clock (`rasl_signal::monotonic`), the clock every frame is stamped on. |
| `show` | The node's show clock (`ShowTime`: `t`, `dt`, `rate`): the clock of the graph the node is written in, which a config's `clock { rate ...; }` block or a command can slow, pause or ease. With no `clock` block it equals `t` and `dt`. |

`dt` varies: a node upstream of sinks with different rates is pulled whenever any of them is due. A node that
changes over time should scale by `dt` or compute from `t`, never assume a fixed step. Content that should
follow its show (phase, motion, envelopes) reads `tick.show`; transitions, eases and smoothing read the wall
clock (`tick.t`, `tick.dt`). `Waveform` computes from `tick.show.t`; `Smooth` and `Threshold` scale by
`tick.dt`.

### Real time, and avoiding allocation

`pull` runs on the show thread, which is real-time: in the steady state a pull does not block, lock, make a
system call (no I/O, no sleeping) or allocate or free. A pull may allocate when a shape changes. `io.write`
needs a frame the node built, which usually means an allocation per pull; that is fine off a real-time path,
and the reason to prefer acquire and commit:

- `io.acquire(port, rows)` (or `acquire_with(port, rows, Some(components))`) lends the output's back buffer as
  `rows x components` (`Acquired::buf`). Its contents are unspecified (the frame before last, zeros, or NaN in
  debug builds): write every value.
- `io.commit(port, &header)` marks it complete, as a frame with that `FrameHeader` (topic, timestamp, payload
  type, tags, metadata). Build the header once and keep it in the node; each pull changes only what moved
  (`crate::support::stamp` for a node's own frames, `stamp_from` to carry an input frame's topic, timestamp and
  metadata). `commit` checks the header's type against the port.
- `io.previous(port)`, and `Acquired::previous` beside `buf`, is a read-only view of the frame readers see now,
  for a node that computes its new output from its last (`buf = previous * 0.9`). It is `None` before the first
  committed publish, after a written frame's publish, and when the shape asked for differs.

`acquire` borrows `io` mutably, so a node cannot hold an input's view while it fills an output, or fill two
outputs at once: clone the input's frame first, or fill one output after another. Keep working memory in the
node, sized in `build`, `start` or on a shape change. `Waveform`, `RangeMap` and `Threshold` fill their outputs
this way. `rasl_graph::testing::alloc::allocations` counts a pull's allocator calls; `crates/rasl-nodes/tests/alloc.rs`
holds nodes to zero.

### Frame lifetimes

A frame's data is shared copy-on-write (`MatrixPayload` holds an `Arc<Array2<f32>>`), so a frame never changes
under whoever holds it. A node may keep a frame past its next pull, or write an input frame on, as it is.
`Frame::detach` forces a private copy, and is rarely needed. Holding a frame past the producer's next publish
costs that producer a third buffer (counted as `OutputBuffers::fallbacks`), so a node on a real-time path keeps
only what it needs.

The config's `runtime { debug_frames true; }` is read but not yet acted on in the Rust runtime (rasl logs a
warning). Debug builds fill every acquired buffer with NaN instead, so a node that leaves values unwritten shows
it.

### Push sources

A source can also produce frames outside ticks, for data that arrives on its own schedule, such as packets from
the network. An output is pushed when it is declared `OutputPortSpec::new(..).pushed()`; a node all of whose
outputs are pushed returns `false` from `has_pull` (`SineSource`). In `start`, take a `Pusher` for the output
with `ctx.pusher(port)`, start a task with `ctx.start_background(async move { ... })`, and push frames from it
with `pusher.push(frame)`. Stamp each frame on the runtime's clock (`rasl_signal::monotonic()`, which
`ctx.now()` reads).

What a pushed output received is published at the start of the next tick, latest wins, so every reader in a tick
sees the same frame, and a source may push any number of times between ticks; it never causes a tick.
`Pusher::push_all` hands several outputs' frames over as one batch. A node that needs pushed frames held back to
even out network jitter returns a `JitterSpec` from `push_jitter` (`SacnUniverse`).

A node with inputs that also pushes (one that sends what its input carries and receives on its outputs, like
`SacnUniverse`) declares those outputs `pushed()`. A node reading a pushed output gets its latest frame without
pulling the writer, so the writer runs only at its own rate (if it declares one), not whenever a reader is due.

A sink does its I/O the other way round: its `pull` copies what it sends into a `rasl_graph::mailbox` (a
latest-wins `Mailbox` or an every-value `Queue`, both wait-free), and a task the node started sends it. Make
mailboxes and queues in `start`, with `ctx.bell()`, never in `pull`. `DdpSink` (`crates/rasl-devices/src/ddp/sink.rs`)
is the model.

## Lifecycle

| Hook | When | Use |
|---|---|---|
| `build` (the type's) | When the config is loaded, and again on a reload that restarts the node | Read settings into fields, build ports and headers. Do not open connections here: `rasl --validate` builds the node too. |
| `async start(&mut self, ctx)` | Once, before the first `pull` | Open sockets, take pushers, make mailboxes, start background tasks. |
| `pull(&mut self, tick, io)` | Each tick the node is needed | The work. |
| `async stop(&mut self, ctx)` | Once, at shutdown or when a reload removes or restarts the node | Close what `start` opened; release leases. |
| `apply_update` (with the type's reload check) | On a reload that changes this node's settings, if its type takes them in place | Take new settings without a restart. |

When the show starts, a node whose `start` fails ends the run before it begins, and every node is stopped
again. A node that a reload starts is treated more gently: a failed `start` is logged, the runtime runs `stop`
to release what it acquired, and tries again later, waiting longer after each failure (1 s, doubling, up to
60 s). An error from `stop` is logged.

`NodeContext` has `node_id`, `span` (a `tracing` span carrying the node's id: log with
`tracing::info!(parent: &ctx.span, ...)`), `wiring` (which of the node's ports the running plan connects),
`start_background`, `pusher`, `bell`, `now`, `report` and `acquire`. Background tasks are cancelled when the node stops,
whether or not `stop` ends them.

Say in `start` what the node counts about itself, and [the metrics](metrics.md) carry it: `ctx.report(count, &counter)`
hands the runtime a `Counter` the node keeps and adds to (one relaxed atomic add, fine on the show thread). A
`NodeCount` is `FramesOffered`, `FramesSent` and `FramesSkipped` for a sink, or `Problem(code)` for trouble it
carries on through, `code` being the event name of the log line that reports it; `Problems` keeps one counter
for each code a node declares. The runtime itself measures every pull, failure and background task, and counts
what a `Pusher` pushes. A mailbox's `put` returns whether it replaced a value nobody had read, which for a sink
is a skipped frame.

`ctx.acquire(key, open, close)` shares things such as sockets between nodes. It returns a `Lease` on the
resource that `key` (a `ResourceKey { kind, params }`) names: the first node to ask opens it, later ones share
it, and it closes when the last lease is released. Release it in `stop` (`lease.release().await`); a lease
dropped unreleased logs a warning. `lease.get::<T>()` gives the resource as its type. During a live reload a
resource whose holders are all replaced stays open across the swap. `lease.on_end_tick(hook)` registers an
`EndOfTick` hook, called once after every tick's pulls under the same real-time rules as `pull`; the sACN sender
sends its synchronization packets there.

A node whose behaviour follows its wiring returns `true` from `restart_on_wiring_change`: a reload that changes
which of its ports have edges restarts it, even when another node's `connect` line made the change. A type can
also register a plan check with `with_plan_warnings`: a function given the plan and the ids of its nodes, which
returns a `PlanWarning { node_id, code, message }` (`code` is `rasl/<name>`) for problems only visible across
its nodes (two nodes sending one sACN universe); the loader logs each on the node's line.

Nodes start in graph order, sources first, and stop in the reverse order.

### Config reload

When the config changes while rasl runs ([README: Live reload](../README.md#live-reload)), a node whose settings
changed is, by default, stopped and replaced by a new node built from the new settings. A node type that holds
state worth keeping registers a reload check with `with_update`. This one is the `Gain` test node's
(`crates/rasl-graph/tests/contract.rs`), whose `width` fixes its output's shape:

```rust
fn update(old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    let (_, old): (_, GainConfig) = parse_node_config(old)?;
    let (_, new): (_, GainConfig) = parse_node_config(new)?;
    if new.width != old.width {
        return Ok(UpdatePlan::Restart);          // fixed when the graph is built
    }
    Ok(UpdatePlan::InPlace(Box::new(new)))
}
```

A reload is two-phase, so a refused reload changes nothing:

1. On the control side, the type's check gets the settings the node runs with and the new ones, both complete.
   It parses and checks the new ones and returns `UpdatePlan::Restart` (rebuild and restart the node) or
   `UpdatePlan::InPlace(value)`, a value only the node reads (its parsed settings, typically). Compare settings
   after parsing (`"1000ms"` and `"1s"` are equal). List the settings it cannot take in place (ones fixed when
   the graph is built: an output's count, a random draw) by returning `Restart` when they change. A node that
   restarts is built here, so settings its type refuses fail the reload before anything changes. The default
   check, `restart_on_update`, restarts on any change.
2. On the show thread, between ticks, the runtime calls `Node::check_update` on every node of the reload, for
   checks only the running node can make (`SlotPicker` checks its `width` against the table it has seen). A
   refusal still changes nothing. It compares and returns, nothing more.
3. Then it commits: `Node::apply_update` gets the value, and the base settings (metadata, error limit) are
   applied after it. `apply_update` cannot fail and only moves the prepared values in: no parsing, building,
   I/O or allocation.

A reload may carry a transition (the config's `runtime { transition 500ms; }`). The runtime then calls
`apply_update_eased(update, seconds)`, which by default ignores the time and calls `apply_update`. A node that
eases a setting moves from what it shows now to the new value over `seconds` of `tick.t`
(`crate::support::Eased`), returns `true` from `fading` while it does, and lists that setting in
`with_continuous`. A setting that acts only through time (a smoothing period) is listed too. A change to any other
setting taken in place steps, so a reload with a transition crossfades the sinks below the node instead.
`Propagate`, `Cycle` and `Bands` ease; `rasl_graph::testing::assert_fades` checks the contract, and
`crates/rasl-nodes/tests/fades.rs` lists every continuous setting.

A node whose `connect` lines changed but whose settings did not is left running.

## Payloads

Frames carry the data. `rasl_signal::Frame`:

| Part | Meaning |
|---|---|
| `topic()` | A label for where the frame came from, such as `waveform.hue`. Nothing in rasl reads it today. |
| `timestamp()` | Seconds on the runtime's monotonic clock when the frame was made. |
| `payload()` | The data: a `Payload`, either `Payload::Matrix(MatrixPayload)` or `Payload::Counter(RollingCounter)`. |
| `metadata()` | A read-only map of extra facts. |

`frame.with_payload(p)` returns a copy with a new payload and the same topic, timestamp and metadata; a transform
normally builds its output this way. `frame.with_metadata(updates)` returns a copy with keys added. A source
makes new frames with `Frame::with_all(topic, timestamp, payload, Arc::clone(self.base.metadata_arc()))`, so
the node's `metadata` setting reaches them.

A payload type is a `static PayloadType` in a single-parent tree, registered by name with
`register_payload_type!`. Ports name types by the static (`&MATRIX`) or by a registered name (`"matrix"`).

| Type | Static | Registered as | Data |
|---|---|---|---|
| `MatrixPayload` | `rasl_signal::MATRIX` | `matrix`, `array` | float32 rows, `count x channels`. |
| `BoolPayload` | `rasl_signal::BOOL` | `bool`, `boolean` | A mask: any input becomes 1.0 where non-zero, else 0.0. |
| `LevelsPayload` | `rasl_signal::LEVELS` | `levels` | Device levels, already encoded for a device (`ColorCorrection`'s output): no color model, and not a color, so every color port and `Color` refuse it; a sink that takes a matrix sends it as it is. |
| `ColorPayload` | `rasl_color::COLOR` | `color` | A matrix tagged with a color model (`Tags::model`). |
| One type per model | `rasl_color::RGB`, `LINEAR`, `REC709_RGB_PRIME`, `RGBW`, `RGBWW`, `HSL`, `HSV`, `XYY`, `OKHSL`, `OKHSV`, `HSBK`, `OKLAB`, `OKLCH` | `color:srgb` (and `color:rgb`), `color:linear`, `color:hsl`, `color:oklab`, ... | Three components per element (four for `rgbw` and `hsbk`, five for `rgbww`). |
| `HueTablePayload` | `rasl_color::hue_table::HUE_TABLE` | `hue_table` | A matrix, 362 x 7, whose `n` column sums to 1 ([nodes.md: Bins, slots and hue tables](nodes.md#bins-slots-and-hue-tables)). |
| `RollingCounter` | `rasl_signal::COUNTER` | `counter` | Not a matrix: a count (`value()`) that wraps at `modulus()` (default 65536), and its source, one life of the count from 0. See below. |

`HSV` is HSV over sRGB (hue in turns, saturation, value); `XYY` is CIE 1931 xyY (chromaticity x and y,
luminance Y, 1 for sRGB's white; black reads as D65's chromaticity). `RGBWW` is sRGB plus a cold white and a
warm white channel; to another model its whites are dropped, from another they are 0. Every model converts to
and from every other; `HassLight`'s `color` output uses `HSV`, `XYY` and `RGBWW`.

`MatrixPayload::data()` is the shared array itself: read it, never change an input's data. `count()` is the
number of elements (rows) and `channels()` the components per element. Values are normally in 0 to 1. Build a
payload with `MatrixPayload::new(data)` (a plain matrix) or `MatrixPayload::of_type(&TYPE, data, tags)`, which
runs the type's check. A color converts with `rasl_color::to_model(color, &RGB)`; a node that only needs rows of
one model takes `rasl_color::color_rows(payload, &OKLAB)`.

A moment travels as a count, never as a bool true for one pull ([nodes.md: Counts](nodes.md#counts)). A node
that owns a count makes it with `RollingCounter::start()` (0, of a new source) each time the count starts, and
moves it with `advanced(by)`. A node that reacts to a count keeps a `CountReader` as its state; `read(reading)`
gives the steps since its last reading from the same source (0 for a first reading, a new source or no frame).
A bool's rising edge is `rasl_signal::rose(before, now)`, which never fires on a first reading. A counter
cannot be sliced, repeated or share an input with another connection (refused at load).

A new payload type is a `static PayloadType` registered with `register_payload_type!`. Ports can then name it.
[Designing a payload type](#designing-a-payload-type) says when a new type is worth it and what it needs.

## Where a node lives

There is no plugin loading: every node type is compiled into the `rasl` binary. A built-in processing node goes
in `crates/rasl-nodes/src/` (`effects/` for generic nodes, `color/` for color formulas, `debug/` for test
sources and sinks); a device protocol goes in `crates/rasl-devices/src/`. Declare its module in the parent
`mod.rs` so it compiles and registers. A node kept outside this repository lives in a crate that the binary
depends on and names (`use your_crate as _;`), as `crates/rasl-app/src/engine.rs` names the two built-in node
crates.

Then:

- **Settings in the docs.** List the node and its settings in [nodes.md](nodes.md), with an example config, and
  add a row to the README's node table.
- **Tests.** Unit tests go in the node's file (`#[cfg(test)] mod tests`), through its ports
  ([Testing a node and a graph type](#testing-a-node-and-a-graph-type)). Classify its time model in
  `crates/rasl-nodes/tests/time.rs` (`MODELS`; a registered type left out fails
  `every_registered_type_is_classified`), and prove it there if it declares `TimeModel::Pure`. List each
  continuous setting in `crates/rasl-nodes/tests/fades.rs`. Add an effect node to the `TYPES` list in
  `crates/rasl-nodes/src/effects/mod.rs`, which checks that it refuses a setting it does not have.
- **Doc comments.** Every public item has one (the workspace sets `missing_docs`, and CI runs clippy with
  `-D warnings`). Say what the node does, the shapes and units it reads and writes, and what it refuses.
- **Dependencies go one way.** The crates depend on each other in one direction
  (`app` -> `preview` -> `config` -> `runtime` | `nodes` | `devices` -> `graph` | `color` -> `signal` -> `units`),
  and crates joined by `|` never depend on each other. So `rasl-nodes` and `rasl-devices` may use
  `rasl-graph`, `rasl-color`, `rasl-signal` and `rasl-units`, never `rasl-runtime`, `rasl-config` or
  `rasl-app`, nor each other. `crates/rasl-app/tests/layers.rs` checks every crate's dependencies.

### Time model

`Node::time_model` says how a node's payloads depend on time: `TimeModel::Stateful` (the default, which promises
nothing), `Pure` (a function of its show time `tick.show.t`, its settings and this tick's inputs, the same for a
fresh node and in any order of `t`) or `External` (the outside world: a network source). The graph builder reads
it once and works out which outputs the editor's preview can seek to. A node that declares `Pure` proves it with
`rasl_graph::testing::assert_pure`.

## Designing a node

The sections above say how a node is written; this one says what shape it should take. Each rule is guidance:
it says when to break it, and a node that breaks one says why in its doc comment. These owner statements stand
behind them:

- On types (2026-11-16): "all types have an inheritance chain and should be allowed to coerce a more general type
  to a more specific type implicitly".
- On colors (2026-12-05, answering whether a plain k x 3 matrix counts as an sRGB color on every color port, PR
  #29): "Parent types may be implicitly coerced into a more specific type that inherits from it".
- On readings (2026-12-05, PR #29, choosing between one node with a menu setting and one node with a port per
  reading): "Port per reading".
- On node size (2026-12-05, PR #29): "nodes should be as minimal as possible to maximize reuse. More nodes = more
  extensibility".
- On input types (2026-12-05, PR #29): "nodes should take the lowest input type needed. Eg matrix > color > rgb".
- On converting colors (2026-12-08, PR #29): "Nodes should not convert output colors by default. They should only
  do that when that is a nodes primary purpose or if some config parameter explicitly demands it. By default,
  nodes should convert on the input side and output whatever they used internally. The goal is to minimize
  conversions. Also: nodes should generally try to work with whatever input type they receive. So a color node
  should ideally work equally well with rgb/hsl/oklab/etc and only convert when it needs to."
- On input types, refined (2026-12-08, PR #29): an input type can enumerate several types, such as `rgb|oklab`;
  "Lifx and govee make sense to accept raw Color as each Lifx and govee output device accepts a different color
  format, so those nodes have to manage conversions dynamically."
- On hue (2026-12-05, PR #29): "is hue represented as 0..1 or 0..360? My preference is to normalize to 0..1".

All of them are guidance, not rules.

1. **One job per node: split the decision from the computation.** A stateful choice (hysteresis, identity, a
   schedule) and the pure maths that uses it go in separate nodes, and the decision crosses as a plain matrix.
   *Why:* the pure node can then be tested without state and fed by any producer, a literal included.
   *Example:* `SlotPicker` (stateful: hysteresis, and each slot keeping its row) writes `slots` (kind, centre,
   width per row), and `SlotSum` (no state) sums a table's rows over them. A literal
   `[[1, 0.0819, 0.111], [1, 0.3958, 0.111], [1, 0.7347, 0.111]]` (bin centres in turns, 40 of 360 bins wide) in
   place of the `SlotPicker` makes a red, green and blue meter. *Break it when* the parts weight each other,
   share one state update, or none has a second consumer that exists today: `HueDistance`'s terms are weighted
   by each other's parts, and `Lift`'s probe, clip and normalise are one gamut-safe step. Keep the logic as
   plain functions in a library module so the node stays a thin adapter, and promote a function to a node when a
   second user appears.

2. **Readings of one input: one node with a port per reading. Unused ports cost nothing.** A node that reads
   several measurements of the same input gives each its own output port, named for the reading, with its own
   shape. *Why:* a wire names the reading it takes, a reading's shape never depends on which other readings are
   wanted, and a port nothing reads costs nothing downstream. *Example:* `HueStats` has `brightness`, `dark`,
   `neutral`, `coloured`, `dark_depth`, `saturation` (each 1 x 1) and `hues` (360 x 1), all from one table. *Break
   it when* the readings come from different inputs or need settings of their own: then they are different nodes.

3. **Accept the most general type the logic needs, and declare the shape.** Use a specific payload type only
   when the node relies on an invariant it cannot cheaply recheck. A layout alone is a documented column enum on
   a plain matrix (`slots`, `sums`), not a payload type. A port of a type takes any more general type it
   inherits from (matrix, then color, then a color of one model), checked by width: declare the width
   (`components`, or a type that fixes it) so a wrong wire fails when the config loads, not on every tick.
   *Why:* a narrow type blocks generic nodes, and a shapeless broad type turns a wiring mistake into a stream of
   runtime errors. A port takes one of three kinds of type: a base matrix (raw numbers, any model ignored:
   `Allocate`, `SacnUniverse`), the base color (any model; the node converts inside only if its maths needs it),
   or a model or a list of models (`rgb`, or `rgb|oklab`) that the node can use as it is, where the port refuses
   every other model and the user adds a `Color` node upstream (`Lift` takes the models whose light it scales
   exactly). A sink converts colors to its device's model on input (`DdpSink` takes any matrix and converts a
   color to rgb). *Example:* color readers (`Accent`, `HueHistogram`, `Bands`) declare `COLOR`: a plain k x 3
   matrix feeds them as sRGB, and a hue table (362 x 7, not a color) is refused at load. Table readers
   (`HueStats`, `HueDistance`) declare `HUE_TABLE` because they rely on its `n` column summing to 1.
   `SlotPicker` and `SlotSum` declare `MATRIX`: a hue table is one binned table among others, and the slots'
   columns are `rasl_signal::bins::SlotCol`, with `components(SLOT_COLUMNS)` on the port. *Break it when*
   lowering the type removes the meaning of the formula: `HueDistance` on an arbitrary matrix returns a number
   that means nothing.

4. **Read a type in one place.** How a plain matrix becomes a color is the coercion's rule (`COLOR`'s
   `from_data`, reached through `PayloadType::coerce`), not a branch in each `pull`. A port of a type takes its
   descendants, so `MATRIX` and `COLOR` together is `MATRIX`: list only the more general. *Why:* per-node
   readings drift apart in how they handle clipping, NaN and width. *Example:* `Accent`, `HueHistogram` and
   `Allocate` once each read "a matrix is sRGB" their own way; they now take what the port hands them, and
   `Accent` and `HueHistogram` read an OKLab picture through `rasl_color::hue_table::read_cells` as it is.

5. **A node that only moves or selects rows keeps the input's type and width.** Only a node that computes in a
   color space converts. *Why:* routing commutes with conversion, and converting inside a router hides a
   decision and limits reuse. *Example:* `Allocate` gathers rows of any width and type (single numbers, RGBW,
   OKLab) and hands them on as they are.

6. **Convert on input only when the maths needs it, and write the model you worked in.** A node does not
   convert its output unless converting is its purpose (`Color`, `ColorCorrection`'s device levels) or a setting
   asks for it. Work with whatever model arrives where the maths allows (`Smooth` blends in the
   input's model, `Crossfade` in its two inputs' common one, `Math` keeps its color operand's model), convert an input only to the model the maths is
   defined in (`Bands` mixes in OKLab, so reads OKLab and writes OKLab; `ColorCorrection` works in linear RGB),
   and write that model, so a chain converts as little as it can. Where the maths holds in several models, take
   all of them and pass the model through (`Lift` takes five and writes the one it got). *Why:* every conversion
   is a cost and a place for the color to move. *Cost:* a node that takes only some models needs a `Color` node
   before it (`Lift` takes five), and the user sees a model change only where they put a node. *Example:*
   `Lift` takes a `level`, scales each color so its largest sRGB channel is `level` in linear light in its own
   model, and gives the same model back; `PaletteString` is `Lift`, `Allocate` and `Smooth` in OKLab with no
   `Color` node. A node that fades hue columns uses `rasl_color::difference` and `wrap_hues`, not a plain
   subtraction.

7. **Setting or input: who changes it, and when?** A value is an input when another node's signal could
   plausibly drive it each tick. It is a setting when it fixes structure (port counts, types, random-number
   identity, a mode) or is a human tuning value. When it is both, give the setting and the input the same name:
   the setting is the default and a connected input wins. A constant that sets the trade between two goals
   becomes a setting whose default is today's value. *Why:* hidden trade knobs force code edits, and ports
   nobody drives are noise. *Example:* `SlotPicker`'s `stickiness` (stable against fast) is a setting;
   `HueSmooth`'s `response` is both a setting and an input; `count` and `seed` stay settings. *Break it when*
   a live signal would churn structure: `SlotPicker`'s `width` moves the window edges, so it stays a setting.

8. **One source of truth for a shared policy.** When two nodes must agree on a threshold, wire it (a shared node
   or input) or fan one graph-type setting out to both. Never call one node's private helper from another node,
   and never keep two copies in one graph type. A node used on its own keeps its own setting: whoever combines
   two such nodes owns the one value, as a `param` that reaches both. *Why:* nodes that disagree on "dark" or
   "neutral" report contradictions, such as a grey accent beside a table that says the picture has no color.
   *Example:* `Palette`'s `param min_saturation hist.min_saturation accent.min_saturation;`.

9. **Outputs: stamp, hold, declare.** Stamp a derived frame with its source frame's timestamp (the newest of
   several), never the wall clock. Write on every pull once a source exists, holding the last value. Use a small
   vocabulary of shapes (1 x 1 scalar, N x 1 per bin, (slots + off row) x 1 per slot). State the unit and range
   where the port is declared (`describe`), and clip only to the stated range. Never export a bare internal where
   a consumer needs identity, such as a bin index or an enum code split from the matrix that gives it meaning. A
   decision matrix with its layout documented (rule 1: `SlotPicker`'s `slots`, which `Palette` exports) and a
   control signal documented as one (`HueSmooth`'s `drift`) are payloads, not internals. *Why:* downstream nodes
   decide what is a new frame by its timestamp, and consumers wire by shape and range. *Example:* `Lift` passes
   the frame's timestamp through, and `Allocate` stamps the newer of its inputs' (a wall-clock stamp made every
   pull look new); `HueStats`' `saturation` is documented as 0 or more and is not clipped to 1.

10. **Name by function; roles belong to the graph.** Name a node by its operation and add a domain prefix only
    when it reads a domain payload. Name ports for what the function does with them, not for the one graph that
    wires them. *Example:* `HueDistance`'s ports are `a` and `b` (the distance is symmetric), and `HueSmooth`'s
    wiring says which one is the table shown.

11. **A graph type is a recipe with a small, tested API.** Export the product and the intermediate payloads,
    not every reading of them. Readers attach to the payload. A convenience wrapper forwards every setting of
    what it wraps, or none and says to compose. Test a graph type through its public inputs and outputs only.
    A domain's meaning (its columns, rows and constants) is wired in a shipped graph type that keeps the
    domain's name; the nodes inside stay generic. *Why:* exports are frozen. Unconnected branches cost nothing
    at run time, so a wide surface costs only in frozen names and brittle tests; and a generic node written
    once serves every domain, while the domain's numbers live in one readable file. *Example:* `Palette`
    exports `colors`, `shares`, `brightness`, `accent`, `table` and `slots`; a user who wants the dark part
    attaches `node HueStats readings { connect tv.table; }` and reads `readings.dark`. `PaletteString` forwards
    every setting of `Palette`. The `HueSlots` graph type wires the hue table's `n` and `chroma` columns, the
    chroma scale and the neutral row into a `SlotPicker`; the `HueSlice` graph type wires the table's two extra
    rows and its dark row into `SlotSum` and `Shares` ([Generic nodes and domain graphs](#generic-nodes-and-domain-graphs)).

12. **Fractions at the surface.** Every position, width or share on a port or setting is a fraction 0..1 of its
    range or of the whole, and hue is in turns (22 degrees is about 0.061 turn). Bins, degrees and counts are
    internal, converted at the node's edge by one shared type (`rasl_signal::bins::Binning`: `bin`, `centre`,
    `span`, `width`). A bin count is derived from the rows it describes, never restated: `SlotPicker` takes
    `extras` and counts the bins as the rows of `cover` less `extras` (`Binning::from_rows`). *Why:* a fraction
    means the same thing at any resolution, so one setting or slots row fits a table of 8 bins or 360, and
    nodes compose without agreeing on a unit; one converter makes rounding one rule (a width rounds to whole
    bins half to even, a position falls in `floor(position x bins)`), so what a picker scored is what a summer
    sums; and a restated count drifts from the rows it counts. *Example:* `SlotPicker`'s `width` is `0.061`
    (about 22 degrees on a hue table), never a count of bins, and its `slots` give a window's centre as
    `(b + 0.5) / bins`. *Break it when* the value is not a part of a range: a duration or a rate
    (`rasl_units`), a count of things (`count`, `lights`, `rows`), an index into a layout (`columns`, an extra
    row's index), or a physical quantity with a unit of its own (OKLab chroma).

*Cost:* each node is one more pull per tick, and a graph type of many small nodes is many pulls. Count nodes by
reuse, not by run time; make unchanged input free in the framework rather than merging nodes to save pulls.

## Generic nodes and domain graphs

A node is generic when its logic needs only a matrix and settings in fractions; a domain (hue, a brightness
histogram, a spectrum) is then a recipe of generic nodes, shipped as a graph type with the domain's name. The
palette's slots are the worked example.

**Before:** two node types that only took a hue table. `HueSlots` read its `n` and `chroma` columns, scored
each row, picked windows of hue with hysteresis and kept each slot in its row; `HueSlice` summed each slot's
rows and turned the sums into colors and shares. A brightness histogram could use neither.

**After:** the same behaviour from generic nodes, with the hue meaning in two graph types in
`crates/rasl-config/shipped/palette.conf`:

| Graph type | Inside | What is hue-only |
|---|---|---|
| `HueSlots` | `SelectColumns` (`n`), `SelectColumns` (`chroma`), three `Math` (the score), a `Math` (the lit part, 1 - dark), `SlotPicker` | the column indices, the 0.2 chroma scale, the neutral row as the one extra row, the dark row left out of the slots and read as the lit part |
| `HueSlice` | `SlotSum`, `HueColor`, `PadRows`, two `SelectColumns`, `Shares` | `extras 2`, the `n` column, the dark row as the off part, the color formula (`HueColor`) |

A config still writes `node HueSlots` and `node HueSlice`, after `@include "rasl:palette";`, and `Palette`'s
text did not change. The prior art: segment sum (`np.add.reduceat`, `tf.math.segment_sum`) for `SlotSum`; peak
picking with hysteresis and track association (scipy `find_peaks(distance=)`, the Schmitt trigger, partial
tracking) for `SlotPicker`; ROOT's underflow and overflow bins, generalised, for extra rows; subgraph
abstractions (Max abstractions, TouchDesigner components, Houdini digital assets, GStreamer bins) for graph
types.

**Where each piece lives** (dependencies go one way: [Where a node lives](#where-a-node-lives)):

| Piece | Where | Example |
|---|---|---|
| A pure function with no color | `rasl-signal` | `rasl_signal::bins`: `Binning`, `pick`, `assign`, `encode_slots`, `slot_rows`, `slot_sums` |
| A pure function with color | `rasl-color` | `rasl_color::hue_table::slot_colors` |
| A generic node | `crates/rasl-nodes/src/effects/` | `SlotPicker`, `SlotSum`, `SelectColumns`, `Shares`, `PadRows` |
| A node of color formulas | `crates/rasl-nodes/src/color/` | `HueColor`, `HueHistogram` |
| A domain's graph types | `crates/rasl-config/shipped/<name>.conf`, listed in `SHIPPED` (`crates/rasl-config/src/load.rs`), read as `@include "rasl:<name>";` | `HueSlots`, `HueSlice`, `Palette` in `palette.conf` |

The shipped files are compiled into the binary (`include_str!`), so a new one needs its line in `SHIPPED`. How a
graph type is written (`param`, `input`, `output`, `@include "rasl:..."` and the shipped files) is in
[README: Node types written as graphs](../README.md#node-types-written-as-graphs).

**What stays domain-only, and why.** `HueColor`, `HueHistogram` and `HueDistance` stay hue nodes: their formulas
(a slot's color from summed `L`, `a`, `b`, `chroma` and `satw`; a cell's bin by OKLCH hue; an earth mover's
distance round the hue wheel) mean nothing on other data. Their ports still follow rule 3, each taking the lowest
type its formula needs: `HueColor` a plain matrix 7 wide (`MATRIX`, `components(COLUMNS)`), `HueHistogram` any
color, and only `HueDistance` the `HUE_TABLE` whose invariant it relies on. What keeps a node a hue node is the
meaning its formula gives the columns and rows (step 1 of the `generic-nodes` skill asks which columns and which
invariant), not the type of its ports.

**What a graph type costs.** A graph type is not a node, and two limits follow. (Its inputs do keep the width
checks: the width an inner port declares is checked at load against what feeds the graph type's input, and a
mismatch fails on the config's own `connect` line; test that case through the public ports.)

- Every value that crosses a port is float32 (`MatrixPayload` holds `f32`). A score built by `Math` nodes
  reaches `SlotPicker` rounded to float32, so two windows whose scores differ by less than float32 resolves
  rank as a tie and may be ordered otherwise than one node computing in float64 would order them.
- A graph-type setting carries no range: `HueSlots`' `vividness` goes to a `Math` constant, and a negative score
  counts as 0; its `slice_width` is checked only against `SlotPicker`'s generic `width` range (over 0 up to 1,
  at least one bin), not against limits that suit hue.

## Designing a payload type

A payload type is worth adding only when a reader relies on an invariant it cannot cheaply recheck (rule 3):
`HUE_TABLE`'s `n` column sums to 1, which `HueStats` and `HueDistance` rely on. A layout with no invariant is a
column enum on a plain matrix, not a type.

- **The type tree.** Declare a `static PayloadType` whose `parent` is the most general type whose data you hold:
  `MATRIX` for a matrix (`BOOL`, `COLOR` and its models, `HUE_TABLE`), `FRAME_PAYLOAD` for anything else
  (`COUNTER`). Start from `PayloadType::plain(class_name, domain, parent, components, kind)` and set the
  overrides you need with `..`. Register its names with `register_payload_type!(TYPE, "name")`, so ports and
  configs can name it. A pure, color-free type goes in `rasl-signal`; a color-domain type in `rasl-color`
  (`HUE_TABLE` is in `crates/rasl-color/src/hue_table.rs`). A port of the type takes its descendants, and the
  more general types it inherits from by coercion.
- **The descriptor fields.** `class_name` is what messages and `describe` print (`HueTablePayload`); `domain`
  is the type's short name for introspection (`hue_table`). `components` fixes the width, so a port of the type
  refuses another known width when the config loads, and coercion refuses it on the frame.
- **One check.** A matrix type with an invariant sets `validate`, which `MatrixPayload::of_type` and every
  retyping run, so no invalid payload of the type exists anywhere. It returns `PayloadError` for data that
  breaks the invariant (`HUE_TABLE`'s runs `hue_table::check`: the shape, finite values, `n` not negative and
  summing to 1). Give the type a constructor that goes through it (`hue_table::new_hue_table`).
- **Coercion.** `PayloadType::coerce` is the port's entry: it hands on a payload that already is the type, and
  otherwise retypes a matrix from a strict ancestor, checking the width and then `validate`; it refuses the rest
  with `PayloadCoercionError`, the check's message kept. Override `from_data` to build the type another way
  (`COLOR` reads a plain matrix as sRGB). A type that must never be made from a more general payload sets
  `coerces_from` to return `false` (`COUNTER`). `coerced_type` and `is_compatible_with` change which type a
  coercion makes and which types a port takes as they are; color models use them.
- **Mixing.** `mix` says how two payloads of the type blend in a crossfade (`mix_linear` for values that blend
  linearly). It is not inherited. A type without one (a mask, a table) switches from one payload to the other
  halfway.
- **Degrading on clone.** A node that changes data but keeps its input's type builds its output with
  `rasl_nodes::support::clone_payload_like`: the input's type where the new data passes its check, else the
  nearest ancestor that takes it. A hue table that `PadRows` or `Smooth` (with a rate per value) no longer keeps
  valid comes out a plain matrix, and a table reader's port refuses that frame when it fails to retype it
  (`CoercionError`, naming both ends of the connection). The fast path (`keeps_type`, `type_like`) must agree.
- **The layout.** Give the columns a `#[repr(usize)]` enum, the width a `const`, and the layout a `*_LAYOUT`
  string, in the module that owns the type or layout, and start every port description from the string:
  `hue_table::Col`, `COLUMNS` and `TABLE_LAYOUT`; `bins::SlotCol`, `SLOT_COLUMNS` and `SLOTS_LAYOUT`.
- **The tests a type needs:** the check refusing each broken invariant; a plain matrix coercing through a port of
  the type only when it is valid; a node that clones it degrading to the base when it breaks the invariant; a
  port of the type refusing a source of the wrong width when the config loads. Add the type to the table in
  [Payloads](#payloads).

## Testing a node and a graph type

Test each layer at its own surface, through the real artifact. `cargo test --workspace` runs them all; `cargo
test -p rasl-nodes` runs one crate's.

- **Pure functions** are tested directly, over several bin counts (5, 8 and 360), circular and linear, including
  the float32 round trips a port imposes (`centre` and `width` read back as the same bin and span):
  `crates/rasl-signal/tests/bins.rs`.
- **Each node** is tested through its ports, without a runtime, with `rasl_graph::testing`: `TestIo::for_node`
  gives ports shaped like the node's, `io.set(port, frame)` sets an input, `testing::pull(&mut node, &tick, &mut
  io)` pulls and publishes as the runtime does, and `io.last(port)` (or `io.written(port)`) reads what was
  published. `test_context` and `block_on` start a node whose `start` does no I/O. Inside `rasl-nodes`,
  `crate::support::testing` adds `with_id`, `tick`, `col`, `m`, `frame`, `data` and `reload` (a reload as the
  runtime does it: prepare, check, commit). `crates/rasl-nodes/src/effects/threshold.rs` is the model.
- **Load errors** (a refused connection, a wrong width) are tested where a config is parsed: in `rasl-config`'s
  tests, with `rasl_config::parse_config` (`crates/rasl-config/tests/node_configs.rs`, `color_ports.rs`). A node
  that computes its counts tests `output_counts` directly too (`SlotSum`'s tests).
- **Purity.** A node that declares `TimeModel::Pure` is proved with `rasl_graph::testing::assert_pure` in
  `crates/rasl-nodes/tests/time.rs` (or `crates/rasl-devices/tests/time.rs`).
- **Allocation.** A node on the real-time path is held to zero allocations per pull
  (`rasl_graph::testing::alloc`, `crates/rasl-nodes/tests/alloc.rs`).
- **Conformance boundaries** are tested from both sides: what `encode_slots` writes, `slot_rows` reads back as
  the window `pick` scored, on a hue binning and a linear one.
- **Graph types** are tested only through their public inputs and outputs: a config built with `parse_config`
  and ticked with `rasl_runtime::Ticker`, outputs read through the expansion record (`Expansion::of_type`), never
  an inner node (`crates/rasl-config/tests/hue_slots_graph.rs`, `hue_slice_graph.rs`, `palette_graph.rs`).
- **A shipped .conf's numbers** (column and row indices, the extra-row count) are guarded by tests that read the
  file and check them against the layout enums (the shipped palette layout section of
  `crates/rasl-config/tests/build_path.rs`).
- **Docs examples** load in tests: an example in [nodes.md](nodes.md) gets a test of its node or graph type that
  parses it (as the `HueSlots`, `HueSlice` and `PaletteString` examples have, in their graph tests), and every
  example in `crates/rasl-config/tests/fixtures/doc-examples/` is loaded by `test_doc_examples_load`, so an
  example that stops loading fails a test.
- **Mutation probes.** Before trusting a test, break the line it guards on purpose (flip a comparison, drop a
  `connect`, change an index in the .conf) and see the test fail; then undo the change.

## Example: a Step node

This node writes 1 for each input value at or above a level, and 0 for the rest. It fills its output in place,
declares itself `Pure`, and takes new settings on a reload without a restart. As a built-in node it is one file,
`crates/rasl-nodes/src/effects/step.rs`, declared with `pub mod step;` in `crates/rasl-nodes/src/effects/mod.rs`:

```rust
//! Step: writes 1 for each value at or above a level, else 0.

use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, FrameHeader, InputPortSpec, Node, NodeConfigError, NodeError,
    NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, TimeModel, UpdatePlan, Wiring,
};
use rasl_signal::{BOOL, MATRIX};
use serde::Deserialize;

use crate::support::{blank_header, check, matrix_of, node_accessors, parse, schema, stamp_from, NodeBase};

fn half() -> f64 {
    0.5
}

/// Settings of a Step node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StepConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Values at or above this become 1; 0 to 1.
    #[serde(default = "half")]
    #[schemars(description = "Values at or above this become 1", range(min = 0.0, max = 1.0))]
    pub level: f64,
    /// Write 0 where the value is at or above `level`.
    #[serde(default)]
    #[schemars(description = "Write 0 where the value is at or above level")]
    pub invert: bool,
}

crate::support::with_base!(StepConfig);

impl StepConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a `level` outside 0..1.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::range("level", c.level, 0.0, 1.0)?;
        Ok(c)
    }
}

/// Writes 1 for each input value at or above `level`, else 0 (the other way round with `invert`). The output
/// has the input's shape, rows x columns, as a `BoolPayload`.
pub struct StepNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    level: f32,
    invert: bool,
    /// The header of every frame it commits, kept so a pull allocates nothing.
    header: FrameHeader,
}

impl StepNode {
    /// A node with these settings.
    pub fn new(config: &StepConfig) -> Self {
        let base = NodeBase::new(&config.base);
        let mut node = Self {
            header: blank_header(&base, &BOOL),
            base,
            inputs: PortSpecs::new([("input", InputPortSpec::new(&MATRIX))]),
            outputs: PortSpecs::new([("out", OutputPortSpec::new(&BOOL).count_of("input"))]),
            level: 0.0,
            invert: false,
        };
        node.apply_settings(config);
        node
    }

    fn apply_settings(&mut self, config: &StepConfig) {
        self.level = config.level as f32;
        self.invert = config.invert;
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&StepConfig::parse(value)?)))
    }
}

#[async_trait::async_trait]
impl Node for StepNode {
    node_accessors!();

    /// Pure: a function of this tick's input and the settings.
    fn time_model(&self, _wiring: &Wiring) -> TimeModel {
        TimeModel::Pure
    }

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        let config = update.downcast::<StepConfig>().expect("update gives a StepConfig");
        self.apply_settings(&config);
    }

    /// Compare the input with `level` and write the mask to `out`, in the output's buffer. Writes nothing when
    /// `input` has no frame.
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read("input")?.cloned() else {
            return Ok(());
        };
        let data = matrix_of(&frame, self.base.id())?.data();
        stamp_from(&mut self.header, &frame);
        let (level, invert) = (self.level, self.invert);
        let mut out = io.acquire_with("out", data.nrows(), Some(data.ncols()))?.buf;
        out.zip_mut_with(data, |o, &v| *o = if (v >= level) != invert { 1.0 } else { 0.0 });
        io.commit("out", &self.header)
    }
}

/// The reload check: every change is taken in place.
fn update(_old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    Ok(UpdatePlan::InPlace(Box::new(StepConfig::parse(new)?)))
}

register_node!(NodeType::new("StepNode", NodeKind::Transform, StepNode::build, schema::<StepConfig>)
    .with_update(update)
    .with_aliases(&["Step"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use rasl_graph::testing::TestIo;
    use serde_json::json;

    fn step(settings: serde_json::Value) -> StepNode {
        StepNode::new(&StepConfig::parse(&with_id("gate", settings)).unwrap())
    }

    fn run(node: &mut StepNode, values: &[f32]) -> Vec<f32> {
        let mut io = TestIo::for_node(node);
        io.set("input", frame(0.0, col(values)));
        rasl_graph::testing::pull(node, &tick(0, 0.0, 0.0), &mut io).unwrap();
        let out = io.last("out").unwrap();
        assert_eq!(out.payload().payload_type(), &BOOL);
        data(out).iter().copied().collect()
    }

    #[test]
    fn values_at_or_above_the_level_become_one() {
        assert_eq!(run(&mut step(json!({"level": 0.5})), &[0.2, 0.5, 0.9]), [0.0, 1.0, 1.0]);
        assert_eq!(run(&mut step(json!({"invert": true})), &[0.2, 0.9]), [1.0, 0.0]);
    }

    #[test]
    fn a_new_level_is_taken_in_place() {
        let mut node = step(json!({"level": 0.5}));
        let old = with_id("gate", json!({"level": 0.5}));
        let new = with_id("gate", json!({"level": 0.95}));
        assert!(matches!(reload("StepNode", &mut node, &old, &new), Reloaded::Applied));
        assert_eq!(run(&mut node, &[0.9]), [0.0]);
    }

    #[test]
    fn the_level_is_bounded() {
        assert!(StepConfig::parse(&with_id("gate", json!({"level": 1.5}))).is_err());
    }
}
```

Because it declares `Pure`, it also gets a row in `MODELS` in `crates/rasl-nodes/tests/time.rs`
(`("StepNode", Pure, r#"{"level": 0.5}"#, "")`) and a proof beside the others there:

```rust
#[test]
fn step_is_pure() {
    prove("StepNode", r#"{"level": 0.5}"#, no_ports, |t, io| {
        io.set("input", plain(grid(t, 9, 1, 1.0)));
    });
}
```

A config that uses it, `step.conf`. A sine wave at 0.5 Hz goes through the step node, and a console sink
prints the result twice a second:

```nginx
graph {
    node Waveform wave {
        shape sine;
        frequency_hz 0.5;
        output_channels 4;
    }

    node Step gate {
        level 0.5;
        connect wave;
    }

    node ConsoleSink console {
        fps 2;
        connect gate;
    }
}
```

Check it and run it from a rasl checkout:

```bash
cargo run --release --bin rasl -- step.conf --validate
# Config valid: 3 nodes, order: ('wave', 'gate', 'console')

cargo run --release --bin rasl -- step.conf
```

The console sink logs one `console_sink_frame` line each half second, and the mask follows the wave: all 1
while the sine is at or above 0.5, all 0 while it is below. Changing `level 0.5;` to `level 0.9;` while it runs
keeps the node and takes the new level in place.
