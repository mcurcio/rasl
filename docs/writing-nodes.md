# Writing a node

This page explains how to write a node type for the Python runtime. It covers the class a node extends, how it
registers its type name, how it declares its settings and ports, what it does on each tick, its lifecycle, the
payload types it reads and writes, how a separate package makes its nodes available to `rasl`, and the shape a
node should take ([Designing a node](#designing-a-node)): how generic nodes and a domain's graph types split the
work ([Generic nodes and domain graphs](#generic-nodes-and-domain-graphs)), when and how to add a payload type
([Designing a payload type](#designing-a-payload-type)), and how each layer is tested
([Testing a node and a graph type](#testing-a-node-and-a-graph-type)). It ends with a small node that was run as
written. The
built-in node types and their settings are in the [README](../README.md#node-types) and [nodes.md](nodes.md); how
a config file wires nodes together is in [README: Configuration](../README.md#configuration).

## The parts of a node

A node type is a Python class that:

- extends `BaseNode` (`rasl.graph.node`);
- is registered under one or more type names with the `@node` decorator;
- has a nested pydantic class named `Config`, which holds its settings;
- declares its ports as the class attributes `inputs` and `outputs`;
- implements `async def pull(self, tick)`, and optionally `start`, `stop`, `update_config` and
  `validate_connections`.

The config loader builds each node by calling the class with its validated config: `MyNode(config)`. So
`__init__` takes exactly one argument, the `Config` instance, and must call `super().__init__(config)` first.
That call sets `self.id`, stores the node's `metadata` setting as `self._metadata`, and gives the node its own
copy of the ports its class declares.

These are the imports a node usually needs:

```python
from rasl.graph.node import BaseNode, NodeContext, TickContext, node, pull_rate
from rasl.graph.node import SinkNodeConfig, SourceNodeConfig, TransformNodeConfig
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import BoolPayload, Frame, MatrixPayload
from rasl.color import ColorPayload, RgbColorPayload   # color payloads, when needed
from rasl.units import Duration, Frequency             # typed settings, when needed
```

Good models among the built-in nodes:

| Node | File | Shows |
|---|---|---|
| `RangeMap` | `src/rasl/nodes/effects/range_map.py` | A plain transform: one input, one output, a validated setting |
| `Smooth` | `src/rasl/nodes/effects/smooth.py` | State kept between ticks, `tick.dt`, `update_config`, `Duration` settings |
| `ConsoleSink` | `src/rasl/nodes/debug/console_sink.py` | A sink that drives the tick rate with `@pull_rate`, `start` and `stop` |
| `SineSource` | `src/rasl/nodes/debug/sine_source.py` | A push source that writes from a background task |
| `Crossfade` | `src/rasl/nodes/effects/crossfade.py` | `validate_connections`: refusing a config that leaves inputs unconnected |

## Registering a type name: `@node`

```python
@node("StepNode", "Step")
class StepNode(BaseNode):
    ...
```

`@node(name, *aliases)` registers the class under each name it is given. A config can use any of them:
`node Step gate { ... }` and `node StepNode gate { ... }` are the same. The built-in nodes register
their class name and a short name.

- The decorator raises `TypeError` if the class has no nested `Config`.
- Names are global to the process. Registering a name that another class already has raises
  `NodeRegistryError`, naming both classes, and rasl does not start; pick names no built-in uses.
- The web API and `rasl --describe` report a node's Python class name (`StepNode`), not the name the config
  used.

## Settings: the `Config` class

A node's settings are a pydantic model nested in the class as `Config`. Base it on one of three classes:

| Base | For | Adds |
|---|---|---|
| `SourceNodeConfig` | Nodes with no inputs | `fps`: an optional `Frequency` from 0.1 to 1000 Hz. It does nothing unless the node reads it. |
| `TransformNodeConfig` | Nodes with inputs and outputs | nothing |
| `SinkNodeConfig` | Nodes with no outputs | nothing |

All three extend `BaseNodeConfig`, which gives every node `id` (set from the config's node name), `metadata`
(a `dict[str, str]`) and `max_consecutive_errors` (an `int` or None). Models are frozen and refuse unknown fields (`extra="forbid"`), so a misspelt directive is
an error that names its line in the config file.

Each field is one directive in the node's block. [nodes.md: How settings are written](nodes.md#how-settings-are-written)
explains how directives become values: a repeated directive is a list, a bare directive is `true`, a nested
block is a map. Use pydantic's `Field` for defaults, bounds and a `description`, and `field_validator` for
anything more. A `ValueError` from a validator is reported at the directive that set the field.

```python
class Config(TransformNodeConfig):
    """Settings of a Step node."""

    level: float = Field(0.5, ge=0.0, le=1.0, description="Values at or above this become 1")
    invert: bool = Field(False, description="Write 0 where the value is at or above level")
```

For a time or a rate, type the field as `rasl.units.Duration` or `rasl.units.Frequency`. A config then writes
`200ms`, `2s`, `30hz` or `30fps`, and the node reads `.seconds` or `.hz`. `Smooth` and `ConsoleSink` do this.

To accept values on the node's own line, after its name (as `node Color rgb rgb;` does), override the classmethod
`from_positional(cls, words, written)` on the `Config`. It returns a dict of settings by field name, which are
validated with the rest; raise `ValueError` to refuse the values. The default refuses any value there.
`src/rasl/nodes/color/color_node.py` has an example.

## Ports

A node declares its ports once, as class attributes. Each node gets its own copy at construction.

```python
inputs = PortGroup.inputs(input=InputPortSpec(MatrixPayload))
outputs = PortGroup.outputs(out=OutputPortSpec(BoolPayload))
```

The keyword is the port's name, the one a config's `connect` line uses. A source leaves out `inputs`; a sink
leaves out `outputs`.

`InputPortSpec(accepts, count=None, description="", values_multiple_of=None, feedback=False, components=None, device_model=None, refuses=())`:

- `accepts` is a payload class, a registered payload name such as `"matrix"` or `"color:rgb"`, or a tuple of
  either (all classes or all names). A connection is refused at load time, with the file and line, when the
  source port's payload type is not accepted. A port accepts its own type and its subclasses, so a tuple that
  lists a class and its subclass raises `ValueError`: `(MatrixPayload, ColorPayload)` is `MatrixPayload`.
  - `MatrixPayload` accepts every matrix, so colors and bools too.
  - `ColorPayload` accepts any color model, and a plain k x 3 matrix as sRGB (the port coerces it). A node
    whose maths needs one model converts inside with `color_rows(payload, OklabColorPayload)` or
    `payload.to_model(...)`, and only then (see rule 6 under Designing a node).
  - A specific model such as `RgbColorPayload` accepts only that model: any other is refused at load, never
    converted by the port. A tuple of models (`(RgbColorPayload, OklabColorPayload)`, the `rgb|oklab` of the
    owner's wording) accepts any of them; `Lift` builds its tuple from `rasl.color.LIGHT_MODELS`.
  - `BoolPayload` accepts only bools.
- `count` is the number of elements: an `int` (fixed), `(min,)`, `(min, max)`, or `None` (any).
- `values_multiple_of`, when set, is a number the total values supplied (rows × components) must be a
  multiple of. Where every source's rows and width are known at load, a total that is not is refused there
  (`Reshape` uses it); otherwise the node checks each frame. It is for flat values the node regroups itself.
- `components`, when set, is the number of columns per element a plain matrix port takes (`SlotSum`'s `slots`
  takes rows of 3). A source of a known other width is refused at load (`COMPONENTS`), and a frame built from
  several sources is that wide; a width known only when the graph runs is the node's to check. A graph type's
  input passes on what feeds it without this check, so a source of the wrong width into a graph type (the
  `HueSlice` graph type's `slots`) loads, and the inner node refuses each frame.
- `feedback=True` makes it a feedback port: a connection into it is always a back edge, left out of the cycle
  search, so a loop closed through it builds with no cycle warning (`Smooth`'s `rate`). It reads the frame its
  source published by the end of the previous tick, even outside a loop (one tick of lag), and its source is
  pulled after the node on every tick the node runs. Use it for a control input that may close a loop.
- `device_model`, on a sink's port, is its device's color type (`RgbColorPayload` on `DdpSink` and
  `SacnUniverse`): every color source is converted to it on input, each on its own before the rows of several
  sources are merged, so colors of several models on one port each arrive right; a plain matrix stays raw. It
  is the one place a port converts between models (sinks convert to their device's model on input).
- `refuses` lists types the port refuses although `accepts` takes them (with their subclasses), at load and on
  each frame. `Color` refuses `LevelsPayload`: it labels a plain matrix with its model, and device levels are
  no color in any model.

`OutputPortSpec(produces, count=None, description="", same_as=None, count_of=None, keeps=None)` takes exactly one payload
class or name; a tuple raises `ValueError`. Declare what the port really emits: a node whose output type depends
on its settings (like `Compose`'s `output_type`) sets `self.outputs` in `__init__` with the resolved class.

`same_as="input"` marks a pass-through output: one that passes on whatever payload type and element count
arrive at the named input, as a filter that keeps colors colors does (`Smooth`, `RangeMap`). When the graph is
built, the output is typed as whatever feeds that input, followed through chains of such nodes, so
`Color → Smooth → LifxSink` loads and `Waveform → Smooth → LifxSink` is refused. With nothing feeding the input,
or sources of different types, the output has its `produces` type. The plan fixes each output's type once
(`ExecutionPlan.output_types`) and the runtime binds it onto the port (`OutputPort.carries`), so a node writes
the carried type and the type the plan reported is the type the frame has. `same_as` may name several inputs
(`same_as=("a", "b")`, as `Math` does): the first one a type feeds sets it. `keeps="color"` makes the output
follow only a feed that is a color type, so a plain matrix or a bool beside a color does not set it (`Math`,
`Reshape`). A node that passes a type through writes it with `clone_payload_like(payload, rows)`
(`rasl.nodes._payload_utils`).

A name that no payload is registered under makes the connection fail with a list of the registered names.

### Element counts

Every connected port's element count is fixed when the config is loaded, and never depends on which sources
have written. A node says where each output's count comes from, in one of three ways:

- **From its config:** `count=` on the output, set in `__init__` from a setting (`Waveform`'s `output_channels`,
  a literal's value).
- **From an input:** `same_as="input"` (type and count) or `count_of="input"` (count only, for an output whose
  type is its own, such as `ColorCorrection`'s).
- **Computed:** an `output_counts(self, inputs)` method. It receives each input's `InputSize(count, components)`
  (either may be None: not connected, or unknown) and returns counts by output port name. Raise
  `InputCountError(port, message)` (from `rasl.graph`) when the inputs do not fit together; the error is placed on
  a connect line into that port. `Reshape`, `Math`, `Compose` and `ColorNode` do this.

An input's count is the furthest element its connections write: a target slice's end, or its start plus what
the source supplies (the source slice of its count, times `repeat`). A fixed input `count` must hold them. A
connection is refused at load, on its connect line, when its source's count cannot be resolved, when it supplies
another number of elements than its target slice takes, or when it writes past the end of its port. A frame
built for an input always has the input's count; elements a source has not written yet are zero.

`connect <source>;` with no port name works only when the receiving node has exactly one input. Give a node
with several inputs a short, clear name for each.

A node may build its port groups in `__init__` instead, when a setting decides them. `ConsoleSink` names its
input after its `input_port` setting this way, and `Compose` makes one input per name in its `ports { }` block.

### Checking connections

Override `validate_connections(self, incoming_edges)` to refuse a graph that does not connect the node the way
it needs. It is called once all edges are known, with the edges that end at this node; each has `source`,
`source_port`, `target` and `target_port`. Raise `ValueError`; its message is shown when the config is loaded.

## Each tick: `pull`

### How ticks happen

Sinks set the pace. A node whose `pull` is decorated with `@pull_rate(hz)` is a rate driver: it is pulled at
`hz` times a second, counted from the same start as every other driver. At each tick the runtime pulls each due
driver, and before that, every node upstream of it, each at most once per tick. A node that no rate driver
depends on is started but never pulled, and `rasl --validate` warns about it.

`hz` is a number, or a function of the node, which is how a sink reads its rate from its config:

```python
@pull_rate(lambda self: self._fps)
async def pull(self, tick: TickContext) -> None:
    ...
```

The rate is read when the runtime is built and after each reload. It must be a positive, finite number, or
None: a function that returns None says this node does not drive the graph (it runs only when a driver
downstream pulls it). Anything else stops rasl with a `ValueError` when it starts. Validate the setting in the
`Config` so the config is refused with its line number instead.

A node whose rate depends on what is connected asks for its wiring, the names of its ports that have edges
(`Wiring.inputs`, `Wiring.outputs`):

```python
@pull_rate(lambda self, wiring: self._fps if "dmx" in wiring.inputs else None, wiring=True)
async def pull(self, tick: TickContext) -> None:
    ...  # drives the graph only when something feeds dmx (SacnUniverse)
```

### What `pull` does

`pull(self, tick)` reads its input ports, computes, and writes its output ports:

```python
async def pull(self, tick: TickContext) -> None:
    frame = self.inputs.input.read()
    if frame is None:
        return
    mask = frame.payload.data >= self._level
    self.outputs.out.write(frame.with_payload(BoolPayload(mask)))
```

- `self.inputs.<name>.read()` returns the port's frame for this tick, or `None`. It is `None` when nothing is
  connected (`self.inputs.<name>.connected` says whether something is) and when the upstream node has not
  written anything yet. Always handle `None`.
- `self.outputs.<name>.write(frame)` hands a frame downstream. It is published (readers see it) when the pull
  ends. A node that writes nothing in a tick leaves its last frame in place: downstream nodes read the frame it
  last wrote.
- An input fed by one whole connection gets the upstream frame object as it was written. An input fed by slices,
  repeats or several connections gets a frame built in the port's own buffers, of the type the port takes.
- Frames have a lifetime (see [Frame lifetimes](#frame-lifetimes)): copy the data of a frame you keep past your
  next pull, and call `frame.detach()` before writing a frame you did not build, such as an input frame.
- Exceptions from `pull` are logged against the node, and what the failed pull wrote is never published. That
  sink's pull ends for the tick, and the node is pulled again next tick. After `max_consecutive_errors` failures in a row (the config's `runtime` block, 10 by default,
  or the node's own setting) the node is disabled until a config reload changes it.

`TickContext` is a frozen dataclass:

| Field | Meaning |
|---|---|
| `tick` | Ticks run since the runtime started, from 0. |
| `t` | Seconds since the runtime started, at the moment the tick was due (not when it ran). Evenly spaced. |
| `dt` | Seconds since this node was last pulled. The first time, seconds since it was started. |
| `wall_time` | The tick's due time on the monotonic clock (`time.monotonic()`), in seconds. |

`dt` varies: a node upstream of sinks with different rates is pulled whenever any of them is due. A node that
changes over time should scale by `dt` or compute from `t`, never assume a fixed step. `Smooth` scales by `dt`;
`Waveform` computes from `t`.

### Avoiding allocation

A node that writes large frames every tick can reuse a buffer instead of allocating one. `acquire(count)` on an
output port returns a writable float32 view of shape `(count, components)` of the port's back buffer; fill it
(numpy operations can write straight into it with `out=`), wrap it in a payload, and call `commit(frame)`. The
port publishes the frame when the pull ends, and only then swaps its two buffers. `commit` checks the payload type
against the port; `write` does not. `Waveform` and `SeededRandom` do this.

What `acquire` returns holds old data (the frame from two publishes ago), not your last output. To update your last
output instead of rewriting it, read `previous`, a read-only view of the frame readers see now:

```python
buf = self.outputs.out.acquire(n)
np.multiply(self.outputs.out.previous, 0.9, out=buf)   # decay the last output: one vector operation, no copy
self.outputs.out.commit(Frame(topic="fade", timestamp=tick.wall_time, payload=MatrixPayload(buf)))
```

`previous` is None before the first `commit` is published, after a published `write`, and when the shape asked
for differs from the published one.

### Frame lifetimes

A frame's dataclass is frozen, but the array behind its payload may belong to a port's buffers. A frame a port
published stays unchanged until its producer's first fill after its next publish. Ports publish:

- an output, at the end of its node's pull (at most once per pull);
- a pushed output, at the start of each tick (at most once per tick), so a frame read in a tick is unchanged for
  the rest of that tick, however often its source writes meanwhile;
- an input fed by slices, repeats or several connections, before its node's pull.

So a frame is safe to use during the pull that read it. Two rules cover the rest:

- To keep a frame past your next pull, copy its data.
- To write a frame you did not build (an input frame, or one another node wrote), call `frame.detach()` first. It
  copies the data and keeps the topic, timestamp and metadata. Otherwise the frame you passed on changes under its
  readers when its producer refills the buffer, for example while your node is disabled or on a slower rate.

Setting `debug_frames true;` in the config's `runtime` block makes mistakes fail: every `acquire` gets a fresh
buffer and the buffer it replaces is filled with NaN, reading such a frame fails the reading node, writing a frame
whose data a port owns fails the writer, and committing a frame not built on the latest `acquire` fails. It is
slower; use it while developing a node.

### Push sources

A source can also produce frames outside ticks, for data that arrives on its own schedule, such as packets from
the network. In `start`, launch a background task with `ctx.start_background(func, *args)`, and write to an output
port from that task whenever data arrives, with `write` or `acquire` and `commit`. An output is pushed when its
node has no `pull` of its own (`SineSource`), or when it is declared `OutputPortSpec(..., pushed=True)`. What a pushed output
produced is published at the start of the next tick, so every reader in a tick sees the same frame, and a source
may write any number of times between ticks; it never causes a tick. Do not `await` between `acquire` and
`commit`: a tick that starts in between keeps the previous frame.

A node with inputs that also pushes (one that sends what its input carries and receives on its outputs, like
`SacnUniverse`) declares those outputs `pushed=True`. A node reading a pushed output gets its latest frame without
pulling the writer, so the writer runs only at its own rate (if it declares one), not whenever a reader is due.

## Lifecycle

| Method | When | Use |
|---|---|---|
| `__init__(config)` | When the config is loaded, and again on a reload that restarts the node | Read settings into attributes. Do not open connections here: `rasl --validate` builds the node too. |
| `async start(ctx)` | Once, before the first `pull` | Open sockets, start background tasks, keep `ctx` for logging. |
| `async pull(tick)` | Each tick the node is needed | The work. |
| `async stop(ctx)` | Once, at shutdown or when a reload removes or restarts the node | Close what `start` opened. |
| `update_config(config)` | On a reload that changes this node's settings, if the method exists | Take new settings without a restart. |

`NodeContext` has `node_id`, `logger` (a structlog logger bound to the node, used as
`ctx.logger.info(event="...", key=value)`), `start_background`, `wiring` (which of the node's ports
the running plan connects) and `resources`. Background tasks are cancelled when the node stops, whether or not
`stop` ends them. An exception from `stop` is suppressed.

`ctx.resources` shares things such as sockets between nodes. `await ctx.resources.acquire(key, open, close)`
returns a lease on the resource that `key` (a `ResourceKey(kind, params)`) names: the first node to ask opens
it, later ones share it, and it closes when the last lease is released, so release it in `stop`. During a live
reload a resource whose holders are all replaced stays open across the swap. A resource whose value has
`end_tick(tick)` (the `EndOfTick` protocol) is called once after every tick's pulls; the sACN sender sends its
synchronization packets there.

A class whose behaviour follows its wiring sets `restart_on_wiring_change = True`: a reload that changes which of
its ports have edges restarts it, even when another node's `connect` line made the change. A class can also
define `plan_warnings(cls, plan, node_ids)`, returning `(node id, "rasl/<code>", message)` for problems only
visible across its nodes (two nodes sending one sACN universe); the loader logs each on the node's line.

Nodes start in graph order, sources first, and stop in the reverse order.

### Config reload

When the config changes while rasl runs ([README: Live reload](../README.md#live-reload)), a node whose settings
changed is stopped and replaced by a new object built from the new config. A node that defines
`update_config(self, config)` is kept instead: the runtime calls the method between ticks with the new, validated
config. Define it when the node holds state worth keeping. List the settings it cannot take in place (ones
fixed when the graph is built: an output's count, a random draw) in the class variable `restart_on_change`: a
reload that changes one of them restarts the node instead, so `update_config` never sees that change.
`SlotPicker` takes `width`, `min_coverage` and `stickiness` in place and lists `count`, `extras` and
`circular`. A value it cannot take (a `width` under one bin) makes it raise `ValueError` before it changes
anything, which refuses that node's reload whole. Call `self._apply_base_config(config)` in it, since metadata is
a setting too. An exception from it is logged, and the node goes on running. A node whose `connect` lines changed but whose settings did not is left running.

## Payloads

Frames carry the data. `rasl.signal.Frame` is a frozen dataclass:

| Field | Meaning |
|---|---|
| `topic` | A label for where the frame came from, such as `waveform.hue`. Nothing in rasl reads it today. |
| `timestamp` | Monotonic seconds when the frame was made. |
| `payload` | The data: a `FramePayload`. |
| `metadata` | A read-only mapping of extra facts. |

`frame.with_payload(p)` returns a copy with a new payload and the same topic, timestamp and metadata; a transform
normally builds its output this way. `frame.with_metadata(**updates)` returns a copy with keys added. A source
makes new frames, and should pass `metadata=self._metadata` so the node's `metadata` setting reaches them.

The payload types:

| Type | Module | Registered as | Data |
|---|---|---|---|
| `MatrixPayload` | `rasl.signal` | `matrix`, `array` | float32, shape `(count, channels)`. A 1D array becomes one column. |
| `BoolPayload` | `rasl.signal` | `bool`, `boolean` | A mask: any input becomes 1.0 where non-zero, else 0.0. |
| `LevelsPayload` | `rasl.signal` | `levels` | Device levels, already encoded for a device (`ColorCorrection`'s output): no color model, and not a color, so every color port and `Color` refuse it; a sink that takes a matrix sends it as it is. |
| `ColorPayload` | `rasl.color` | `color` | A matrix tagged with a color model (`.model`). |
| `RgbColorPayload` and one class per model | `rasl.color` | `color:rgb`, `color:srgb`, `color:hsl`, `color:okhsl`, `color:oklch`, ... | Three components per element (four for `rgbw` and `hsbk`). |
| `HsvColorPayload`, `XyyColorPayload` | `rasl-color` (the Rust runtime only) | `color:hsv`, `color:xyy` | HSV over sRGB (hue in turns, saturation, value), and CIE 1931 xyY (chromaticity x and y, luminance Y, 1 for sRGB's white; black reads as D65's chromaticity). Each converts to and from every other model, through sRGB (hsv) or CIE XYZ (xyy). `HassLight`'s `color` output uses them. |
| `RgbwwColorPayload` | `rasl-color` (the Rust runtime only) | `color:rgbww` | sRGB plus a cold white and a warm white channel (columns `red`, `green`, `blue`, `cold_white`, `warm_white`, each 0 to 1). It converts as `rgbw` does: to another model its whites are dropped (they have no colour of their own), from another they are 0. `HassLight`'s `color` output uses it for Home Assistant's `rgbww` mode. |
| `HueTablePayload` | `rasl.color.hue_table` | `hue_table` | A matrix, 362 x 7, whose `n` column sums to 1 ([nodes.md: Bins, slots and hue tables](nodes.md#bins-slots-and-hue-tables)). |
| `RollingCounter` | `rasl.signal` | `counter` | Not a matrix: an immutable `value` that wraps at `modulus` (default 65536). `advanced(by)` returns the next counter; `advanced_since(previous)` the steps between two readings. A counter cannot be sliced, repeated or share an input with another connection (refused at load). In the Rust runtime a counter also carries its source, one life of the count from 0: a node that owns a count makes it with `RollingCounter::start()` (0, of a new source) each time the count starts, and a node that reacts to a count reads it with a `CountReader` held as its state, which gives the steps since its last reading from the same source (0 for a first reading, a new source or no frame). A moment travels as a count, never as a bool true for one pull ([nodes.md: Counts](nodes.md#counts)). |

`payload.data` is the backing array itself, not a copy: do not change an input's data in place, because other
nodes may read the same frame. `payload.count` is the number of elements (rows) and `payload.channels` the
components per element. Values are normally in 0 to 1. A color payload converts with
`payload.to_model(RgbColorPayload)`.

A new payload type subclasses `FramePayload` (or `MatrixPayload`) and registers a name with `@payload("name")`
from `rasl.signal`. Ports can then name it. [Designing a payload type](#designing-a-payload-type) says when a
new type is worth it and what it needs.

## Making nodes available

rasl finds node types through the `rasl.nodes` entry-point group. Each entry names a module that registers its
nodes when it is imported. `rasl` imports every entry before it reads a config. The built-in nodes are entries
too (`pyproject.toml`):

```toml
[project.entry-points."rasl.nodes"]
builtin = "rasl.nodes"
devices = "rasl.devices"
```

A module that fails to import stops rasl with `NodeRegistryError` (`Node plugin '<name>' (...) failed to load:
...`), naming the entry point and the cause.

### In your own package

Add an entry to your package's `pyproject.toml` and install the package in the same Python environment as rasl:

```toml
[project.entry-points."rasl.nodes"]
step = "rasl_step"
```

Do not list `rasl` as a dependency: rasl is not on PyPI, and a different package named `rasl` is, so an
installer would fetch that one instead.

From a rasl checkout, `uv run --with <path to your package> rasl ...` runs rasl with the package installed for
that one command.

### In this repository

A built-in node goes in `src/rasl/nodes/` (a device protocol goes in `src/rasl/devices/`). Import its module in
that package's `__init__.py` so it registers, list its settings in [nodes.md](nodes.md), and add tests under
`tests/nodes/` or `tests/devices/`. Two repository rules apply:

- **Docstrings.** `uv run ruff check src tests` requires a docstring on every public module, class, method and
  function, including the nested `Config` and `pull`. Say what the node does, the shapes and units it reads and
  writes, and what it raises. See [CONTRIBUTING: Docstrings](../CONTRIBUTING.md#docstrings).
- **Imports go one way.** A module in `rasl.nodes` or `rasl.devices` may import `rasl.graph`, `rasl.color`,
  `rasl.signal` and `rasl.units`. It may not import `rasl.runtime`, `rasl.config` or `rasl.app`, and the two
  packages may not import each other. `uv run lint-imports` checks this, and so does the test suite.

## Designing a node

The sections above say how a node is written; this one says what shape it should take. Each rule is guidance:
it says when to break it, and a node that breaks one says why in its docstring. These owner statements stand
behind them:

- On types (2026-11-16, in `rasl.signal.FramePayload.coerces_from`): "all types have an inheritance chain and
  should be allowed to coerce a more general type to a more specific type implicitly".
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
   module functions so the node stays a thin adapter, and promote a function to a node when a second user
   appears.

2. **Readings of one input: one node with a port per reading. Unused ports cost nothing.** A node that reads
   several measurements of the same input gives each its own output port, named for the reading, with its own
   shape. *Why:* a wire names the reading it takes, a reading's shape never depends on which other readings are
   wanted, and a port nothing reads costs nothing downstream. *Example:* `HueStats` has `brightness`, `dark`,
   `neutral`, `coloured`, `dark_depth`, `saturation` (each 1 x 1) and `hues` (360 x 1), all from one table. *Break
   it when* the readings come from different inputs or need settings of their own: then they are different nodes.

3. **Accept the most general type the logic needs, and declare the shape.** Use a specific payload type only
   when the node relies on an invariant it cannot cheaply recheck. A layout alone is a documented column enum on
   a plain matrix (`slots`, `sums`), not a payload class. A port of a type takes any more general type it
   inherits from (matrix, then color, then a color of one model), checked by width: declare the width
   (`components`, or a type that fixes it) so a wrong wire fails when the config loads, not on every tick.
   *Why:* a narrow type blocks generic nodes, and a shapeless broad type turns a wiring mistake into a stream of
   runtime errors. A port takes one of three kinds of type: a base matrix (raw numbers, any model ignored: `Allocate`,
   `SacnUniverse`), the base color (any model; the node converts inside only if its maths needs it), or a model
   or a union of models (`rgb`, or `rgb|oklab`) that the node can use as it is, where the port refuses every
   other model and the user adds a `Color` node upstream (`Lift` takes the models whose light it scales
   exactly). A sink converts colors to its device's model on input (`DdpSink` takes any matrix and converts a
   color to rgb). *Example:* color readers (`Accent`, `HueHistogram`, `Bands`) declare `ColorPayload`: a plain
   k x 3 matrix feeds them as sRGB, and a hue table (362 x 7, not a color) is refused at load. Table readers
   (`HueStats`, `HueDistance`) declare `HueTablePayload` because they rely on its `n` column summing to 1.
   `SlotPicker` and `SlotSum` declare `MatrixPayload`: a hue table is one binned table among others, and the
   slots' columns are `rasl.signal.bins.SlotCol`, with `components=3` on the port. *Break it when* lowering the
   type removes the meaning of the formula: `HueDistance` on an arbitrary matrix returns a number that means
   nothing.

4. **Read a type in one place.** How a plain matrix becomes a color is the coercion's rule
   (`ColorPayload.coerce`), not a branch in each `pull`. A port of a type takes its subclasses, so
   `(MatrixPayload, ColorPayload)` is `MatrixPayload`; `InputPortSpec` refuses such a tuple. *Why:* per-node
   readings drift apart in how they handle clipping, NaN and width. *Example:* `Accent`, `HueHistogram` and
   `Allocate` once each read "a matrix is sRGB" their own way; they now take what the port hands them, and
   `Accent` and `HueHistogram` read an OKLab picture through `rasl.color.hue_table.read_cells` as it is.

5. **A node that only moves or selects rows keeps the input's type and width.** Only a node that computes in a
   color space converts. *Why:* routing commutes with conversion, and converting inside a router hides a
   decision and limits reuse. *Example:* `Allocate` gathers rows of any width and type (single numbers, RGBW,
   OKLab) and hands them on as they are.

6. **Convert on input only when the maths needs it, and write the model you worked in.** A node does not
   convert its output unless converting is its purpose (`Color`, `ColorCorrection`'s device levels) or a setting
   asks for it. Work with whatever model arrives where the maths allows (`Smooth` and `Crossfade` blend in the
   input's model, `Math` keeps its color operand's model), convert an input only to the model the maths is
   defined in (`Bands` mixes in OKLab, so reads OKLab and writes OKLab; `ColorCorrection` works in linear RGB), and
   write that model, so a chain converts as little as it can. Where the maths holds in several models, take all
   of them and pass the model through (`Lift` takes five and writes the one it got). *Why:* every conversion is
   a cost and a place for the color to move. *Cost:* a node that takes only some models needs a `Color` node before it
   (`Lift` takes five), and the user sees a model change only where they put a node. *Example:* `Lift` takes
   a `level`, scales each color so its largest sRGB channel is `level` in linear light in its own model, and
   gives the same model back; `PaletteString` is `Lift`, `Allocate` and `Smooth` in OKLab with no `Color`
   node. A node that fades hue columns uses `rasl.color.difference` and `wrap_hues`, not a plain subtraction.

7. **Setting or input: who changes it, and when?** A value is an input when another node's signal could
   plausibly drive it each tick. It is a setting when it fixes structure (port counts, types, random-number
   identity, a mode) or is a human tuning value. When it is both, give the setting and the input the same name:
   the setting is the default and a connected input wins. A constant that sets the trade between two goals
   becomes a setting whose default is today's value. *Why:* hidden trade knobs force code edits, and ports
   nobody drives are noise. *Example:* `SlotPicker`'s `stickiness` (stable against fast) is a setting;
   `HueSmooth`'s `response` is both a setting and an input; `count` and `seed` stay settings. *Break it when*
   a live signal would churn structure: `SlotPicker`'s `width` moves the window edges, so it stays a setting.

8. **One source of truth for a shared policy.** When two nodes must agree on a threshold, wire it (a shared node
   or input) or fan one graph-type setting out to both. Never import one node's helper into another node, and
   never keep two copies in one graph type. A node used on its own keeps its own setting: whoever combines two
   such nodes owns the one value, as a `param` that reaches both. *Why:* nodes that disagree on "dark" or
   "neutral" report contradictions, such as a grey accent beside a table that says the picture has no color.
   *Example:* `Palette`'s `param min_saturation hist.min_saturation accent.min_saturation;`.

9. **Outputs: stamp, hold, declare.** Stamp a derived frame with its source frame's timestamp (the newest of
   several), never the wall clock. Write on every pull once a source exists, holding the last value. Use a small
   vocabulary of shapes (1 x 1 scalar, N x 1 per bin, (slots + off row) x 1 per slot). State the unit and range
   where the port is declared, and clip only to the stated range. Never export a bare internal where a consumer
   needs identity, such as a bin index or an enum code split from the matrix that gives it meaning. A decision
   matrix with its layout documented (rule 1: `SlotPicker`'s `slots`, which `Palette` exports) and a control
   signal documented as one (`HueSmooth`'s `drift`) are payloads, not internals. *Why:* downstream nodes decide
   what is a new frame by its timestamp, and consumers wire by shape and range. *Example:* `Lift` passes the
   frame's timestamp through, and `Allocate` stamps the newer of its inputs' (a wall-clock stamp made every pull
   look new); `HueStats`' `saturation` is documented as 0 or more and is not clipped to 1.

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
    internal, converted at the node's edge by one shared function (`rasl.signal.bins.Binning`: `bin`, `centre`,
    `span`, `width`). A bin count is derived from the rows it describes, never restated: `SlotPicker` takes
    `extras` and counts the bins as the rows of `cover` less `extras` (`Binning.from_rows`). *Why:* a fraction
    means the same thing at any resolution, so one setting or slots row fits a table of 8 bins or 360, and
    nodes compose without agreeing on a unit; one converter makes rounding one rule (a width rounds to whole
    bins half to even, a position falls in `floor(position x bins)`), so what a picker scored is what a summer
    sums; and a restated count drifts from the rows it counts. *Example:* `SlotPicker`'s `width` is `0.061` (about
    22 degrees on a hue table), never a count of bins, and its `slots` give a window's centre as
    `(b + 0.5) / bins`. *Break it when* the value is not a part of a range: a duration or a
    rate (`rasl.units`), a count of things (`count`, `lights`, `rows`), an index into a layout (`columns`, an
    extra row's index), or a physical quantity with a unit of its own (OKLab chroma).

*Cost:* a trivial node costs about 7 microseconds per tick. `Palette` is 22 working nodes (and 7 graph inputs
that pass frames on); on a development machine one of its ticks took about 0.45 ms (measured at 21) with a new 144-cell
picture every tick and about 0.27 ms with a still picture, under 3% of a 60 Hz frame. Count nodes by reuse, not
by run time; make unchanged input free in the framework rather than merging nodes to save pulls.

## Generic nodes and domain graphs

A node is generic when its logic needs only a matrix and settings in fractions; a domain (hue, a brightness
histogram, a spectrum) is then a recipe of generic nodes, shipped as a graph type with the domain's name. The
palette's slots are the worked example.

**Before:** two node classes that only took a hue table. `HueSlots` read its `n` and `chroma` columns, scored
each row, picked windows of hue with hysteresis and kept each slot in its row; `HueSlice`
summed each slot's rows and turned the sums into colors and shares. A brightness histogram could use neither.

**After:** the same behaviour from generic nodes, with the hue meaning in two graph types in
`src/rasl/config/shipped/palette.conf`:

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

**Where each piece lives** (imports go one way: [In this repository](#in-this-repository)):

| Piece | Where | Example |
|---|---|---|
| A pure function with no color | `rasl.signal` | `rasl.signal.bins`: `Binning`, `pick`, `assign`, `encode_slots`, `slot_rows`, `slot_sums` |
| A pure function with color | `rasl.color` | `rasl.color.hue_table.slot_colors` |
| A generic node | `src/rasl/nodes/effects/` | `SlotPicker`, `SlotSum`, `SelectColumns`, `Shares`, `PadRows` |
| A node of color formulas | `src/rasl/nodes/color/` | `HueColor`, `HueHistogram` |
| A domain's graph types | `src/rasl/config/shipped/<name>.conf`, read as `@include "rasl:<name>";` | `HueSlots`, `HueSlice`, `Palette` in `palette.conf` |

How a graph type is written (`param`, `input`, `output`, `@include "rasl:..."` and the shipped files) is in
[README: Node types written as graphs](../README.md#node-types-written-as-graphs).

**What stays domain-only, and why.** `HueColor`, `HueHistogram` and `HueDistance` stay hue nodes: their formulas
(a slot's color from summed `L`, `a`, `b`, `chroma` and `satw`; a cell's bin by OKLCH hue; an earth mover's
distance round the hue wheel) mean nothing on other data. Their ports still follow rule 3, each taking the lowest
type its formula needs: `HueColor` a plain matrix 7 wide (`MatrixPayload`, `components=7`), `HueHistogram` any
color, and only `HueDistance` the `HueTablePayload` whose invariant it relies on. What keeps a node a hue node is
the meaning its formula gives the columns and rows (step 1 of the `generic-nodes` skill asks which columns and
which invariant), not the type of its ports.

**What a graph type costs.** A graph type is not a node, and two limits follow. (Its inputs do keep the width
checks: the width an inner port declares is checked at load against what feeds the graph type's input, and a
mismatch fails on the config's own `connect` line; test that case through the public ports.)

- Every value that crosses a port is float32 (`MatrixPayload` casts its data). A score built by `Math` nodes
  reaches `SlotPicker` rounded to float32, so two windows whose scores differ by less than float32 resolves
  rank as a tie and may be ordered otherwise than one node computing in float64 would order them.
- A graph-type setting carries no range: `HueSlots`' `vividness` goes to a `Math` constant, and a negative score
  counts as 0; its `slice_width` is checked only against `SlotPicker`'s generic `width` range (over 0 up to 1,
  at least one bin), not against limits that suit hue.

## Designing a payload type

A payload type is worth adding only when a reader relies on an invariant it cannot cheaply recheck (rule 3):
`HueTablePayload`'s `n` column sums to 1, which `HueStats` and `HueDistance` rely on. A layout with no invariant
is a column enum on a plain matrix, not a type.

- **The subclass chain.** Subclass the most general type whose data you hold: `MatrixPayload` for a matrix
  (`BoolPayload`, `ColorPayload` and its models, `HueTablePayload`), `FramePayload` for anything else
  (`RollingCounter`). Register it with `@payload("name")` from `rasl.signal`, so ports can name it.
  A port of the type takes its subclasses, and the more general types it inherits from by coercion.
- **The class variables.** `domain` is the type's name for introspection (`describe()`). `components` fixes the
  width, so a port of the type refuses another known width when the config loads, and coercion refuses it on
  the frame.
- **The constructor is the one check.** It raises `ValueError` for data that breaks the invariant, so every
  instance is valid wherever it was made (`HueTablePayload.__init__`: the shape, finite values, `n` not negative
  and summing to 1).
- **Coercion.** `FramePayload.coerce` is the port's entry: it hands on an instance of the type and refuses the
  rest with `PayloadCoercionError`. `MatrixPayload.coerce` checks the width and calls `_from_data`; a matrix type
  with an invariant overrides `_from_data` to build through the constructor and raise `PayloadCoercionError`
  with its message (`HueTablePayload._from_data`). A type outside the matrix chain overrides `coerce`. A type
  that cannot be made from a more general payload overrides `coerces_from` to say so (`RollingCounter` returns
  False).
- **Degrading on clone.** A node that changes data but keeps its input's type builds its output with
  `rasl.nodes._payload_utils.clone_payload_like`: the input's type where the new data passes its constructor,
  else the nearest base class that takes it. A hue table that `PadRows` or `Smooth` (with a rate per value) no
  longer keeps valid comes out a plain matrix, and a table reader's port refuses that frame when it fails to
  retype it (`CoercionError`, naming both ends of the connection).
- **The layout.** Give the columns an `IntEnum` and the layout a `*_LAYOUT` string in the module that owns the
  type or layout, and start every port description from the string: `hue_table.Col` and `TABLE_LAYOUT`,
  `bins.SlotCol` and `SLOTS_LAYOUT`.
- **The tests a type needs:** the constructor refusing each broken invariant; a plain matrix coercing through a
  port of the type only when it is valid; a node that clones it degrading to the base when it breaks the
  invariant; a port of the type refusing a source of the wrong width when the config loads. Add the type to the
  table in [Payloads](#payloads).

## Testing a node and a graph type

Test each layer at its own surface, through the real artifact:

- **Pure functions** are tested directly, over several bin counts (5, 8 and 360), circular and linear, including
  the float32 round trips a port imposes (`centre` and `width` read back as the same bin and span):
  `tests/signal/test_bins.py`.
- **Each node** is tested through its ports with literal inputs: write frames into its inputs, pull, read its
  outputs; load errors through a parsed config (`tests/nodes/test_slot_sum_node.py`).
- **Conformance boundaries** are tested from both sides: what `encode_slots` writes, `slot_rows` reads back as
  the window `pick` scored, on a hue binning and a linear one.
- **Graph types** are tested only through their public inputs and outputs: a config built with `parse_config`
  and ticked (`tests/runtime/ticking.py`), outputs read through the expansion record, never an inner node
  (`tests/nodes/test_hue_slots_graph.py`, `test_hue_slice_graph.py`, `test_palette_graph.py`).
- **A shipped .conf's numbers** (column and row indices, the extra-row count) are guarded by one test that reads
  the file and checks them against the layout enums (`tests/config/test_shipped_palette_layout.py`).
- **Docs examples** load in tests: every `graph { ... }` example in a docstring is loaded by
  `tests/config/test_samples.py`, and an example in [nodes.md](nodes.md) gets a test of its node or graph type
  that parses it (as the `SlotPicker`, `HueSlots`, `HueSlice` and `PaletteString` examples have), so an example
  that stops loading fails a test.
- **Mutation probes.** Before trusting a test, break the line it guards on purpose (flip a comparison, drop a
  `connect`, change an index in the .conf) and see the test fail; then undo the change.

## Example: a Step node

This node writes 1 for each input value at or above a level, and 0 for the rest. It keeps its settings across a
reload with `update_config`.

The package has two files:

```text
rasl-step/
├── pyproject.toml
└── src/rasl_step/__init__.py
```

`pyproject.toml`:

```toml
[project]
name = "rasl-step"
version = "0.1.0"
requires-python = ">=3.11"
dependencies = []

[project.entry-points."rasl.nodes"]
step = "rasl_step"

[build-system]
requires = ["uv_build>=0.8.18,<0.9.0"]
build-backend = "uv_build"
```

`src/rasl_step/__init__.py`:

```python
"""Step: a rasl node that turns each value into 1 or 0."""

from pydantic import Field

from rasl.color import ColorPayload
from rasl.graph.node import BaseNode, TickContext, TransformNodeConfig, node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import BoolPayload, MatrixPayload


@node("StepNode", "Step")
class StepNode(BaseNode):
    """Write 1 for each input value at or above ``level``, else 0.

    The output has the input's shape, (count, channels), as a ``BoolPayload``.
    """

    class Config(TransformNodeConfig):
        """Settings of a Step node."""

        level: float = Field(0.5, ge=0.0, le=1.0, description="Values at or above this become 1")
        invert: bool = Field(False, description="Write 0 where the value is at or above level")

    inputs = PortGroup.inputs(input=InputPortSpec(MatrixPayload))
    outputs = PortGroup.outputs(out=OutputPortSpec(BoolPayload))

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self._apply(config)

    def _apply(self, config: Config) -> None:
        self._level = config.level
        self._invert = config.invert

    def update_config(self, config: Config) -> None:
        """Take new settings on a config reload without a restart."""
        self._apply_base_config(config)
        self._apply(config)

    async def pull(self, tick: TickContext) -> None:
        """Compare the input with ``level`` and write the mask to ``out``.

        Writes nothing when ``input`` has no frame.
        """
        frame = self.inputs.input.read()
        if frame is None:
            return
        mask = frame.payload.data >= self._level
        if self._invert:
            mask = ~mask
        self.outputs.out.write(frame.with_payload(BoolPayload(mask)))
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
uv run --with ./rasl-step rasl --validate step.conf
# Config valid: 3 nodes, order: ('wave', 'gate', 'console')

uv run --with ./rasl-step rasl step.conf
```

The console sink logs one frame each half second, and the mask follows the wave (log lines shortened):

```text
[info] console_sink_frame  node=ConsoleSinkNode.console frame_count=1 tick=0 t=0.0 data=BoolPayload<len=4 data=[[1],[1],[1],[1]]>
[info] console_sink_frame  node=ConsoleSinkNode.console frame_count=2 tick=1 t=0.5 data=BoolPayload<len=4 data=[[1],[1],[1],[1]]>
[info] console_sink_frame  node=ConsoleSinkNode.console frame_count=3 tick=2 t=1.0 data=BoolPayload<len=4 data=[[0],[0],[0],[0]]>
[info] console_sink_frame  node=ConsoleSinkNode.console frame_count=4 tick=3 t=1.5 data=BoolPayload<len=4 data=[[0],[0],[0],[0]]>
[info] console_sink_frame  node=ConsoleSinkNode.console frame_count=5 tick=4 t=2.0 data=BoolPayload<len=4 data=[[1],[1],[1],[1]]>
```

Changing `level 0.5;` to `level 0.9;` while it runs keeps the node and calls `update_config`:

```text
[info] config_reloaded  changes=1 detail=['changed graph > node "gate" > level']
[info] plan_updated     added=[] removed=[] restarted=[] updated=['gate'] rerouted=[] duration_ms=0.12
```
