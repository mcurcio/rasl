<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-dark.svg">
    <img alt="rasl" src="docs/assets/logo.svg" width="378">
  </picture>
</p>

<p align="center">
  <b>Real-time Async Streaming for Lighting: describe a graph of effects, color and outputs in a config file, and rasl runs it.</b>
</p>

<p align="center">
  <a href="https://github.com/mcurcio/rasl/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/mcurcio/rasl/actions/workflows/ci.yml/badge.svg?branch=alpha"></a>
  <a href="https://github.com/mcurcio/rasl/actions/workflows/image.yml"><img alt="Container image" src="https://github.com/mcurcio/rasl/actions/workflows/image.yml/badge.svg?branch=alpha"></a>
</p>

---

rasl is a lighting engine. You write a graph of nodes in a config file: sources that make or receive
values, transforms that shape them, and sinks that send them to lights over sACN (E1.31), DDP, LIFX or
Govee. rasl runs the graph at the rate the sinks ask for, serves a web dashboard while it runs, and
applies your edits to the config without a restart.

**Status.** rasl is early (0.x): releases come from the `alpha`, `beta` and `main` channels as container images
(see [Container](#container)). It is not published to crates.io. Build it from a checkout with Cargo, or run
the container image. rasl is written in Rust (a Cargo workspace under `crates/`); its web UI is TypeScript
(`web/`).

## Features

- **Config-driven graphs.** Nodes and their connections live in a [knobly](https://github.com/mcurcio/knobly)
  file, with variables, snippets and includes. Errors point at the file, line and column.
- **32 built-in node types.** Waveforms, random fields, cron schedules, constants, color models and
  color correction, math, smoothing, crossfades, a twinkle effect, and a picture's main colors, plus graph
  types shipped with rasl (`@include "rasl:palette";`).
- **Outputs and inputs.** Send over sACN, DDP, LIFX and the Govee LAN API; receive sACN; print frames to the
  terminal for testing.
- **Live reload.** Save the config and only the nodes you changed restart. A broken edit is never applied.
- **Web UI and API.** A graph editor at `/`: wire ports and add or remove nodes, and the changes are written
  to the config file (comments kept) when you save. A GraphQL API at `/graphql`, `GET /health` for
  monitors, and Prometheus metrics of every node at `GET /metrics`.
- **Container image.** `ghcr.io/mcurcio/rasl`, with a health check, a seeded starter config and
  `PUID`/`PGID` support.
- **Your own nodes.** A node type is a Rust type that registers itself; a crate the binary links can add
  more the same way the built-in nodes do ([docs/writing-nodes.md](docs/writing-nodes.md)).

## Installation

### From source

rasl needs [Rust](https://rustup.rs/) (rustup installs the version `rust-toolchain.toml` pins) and
`python3`, which the config library's build script runs. The web UI needs Node 24 and pnpm (through
corepack).

```bash
git clone https://github.com/mcurcio/rasl.git
cd rasl
cargo build --release              # target/release/rasl and target/release/rasl-healthcheck
(cd web && corepack enable && pnpm install && pnpm build)   # the web UI, into web/dist
target/release/rasl --version      # rasl 0.0.0
```

`cargo install --path crates/rasl-app` puts `rasl` on your `PATH` instead. A binary built from a checkout
serves the web UI from that checkout's `web/dist`; set `RASL_UI_DIR` to serve it from elsewhere.

### Container

The image is published to `ghcr.io/mcurcio/rasl`, a public package. `latest` is the newest stable release, and
each release also has its version tag (`0.2.0`, or `0.2.0-alpha.1` for a prerelease). `alpha` and `beta` follow
the prerelease channels, and every build of `alpha` is also tagged `sha-<commit>`. The
[package page](https://github.com/mcurcio/rasl/pkgs/container/rasl) and the
[releases](https://github.com/mcurcio/rasl/releases) list them:

```bash
docker run -p 8080:8080 -p 5568:5568/udp -v "$PWD/rasl-config:/config" \
    -e PUID=1000 -e PGID=1000 -e TZ=America/New_York ghcr.io/mcurcio/rasl:latest
```

The config is `/config/rasl.conf` in the `/config` volume, here the `rasl-config` folder in the current
directory. If it does not exist when the container starts, the image writes a starter config there (an
empty graph) and never overwrites it after that. The web UI is on port 8080. Edit the file and rasl
reloads it.

sACN input arrives on 5568/udp. `SacnUniverse` takes both unicast and multicast: it joins each received
universe's multicast group. In a container, multicast needs `--network host`, because Docker's default
bridge network does not forward it; where the join fails, rasl logs a warning and receives unicast only.

| Variable | Default | What it does |
|---|---|---|
| `PUID`, `PGID` | `1000` | The user and group rasl runs as. The container starts as root, gives `/config` and everything in it to them, and drops to them before rasl starts. |
| `UMASK` | `022` | The umask for files rasl and the seed create (`002` makes them group-writable). |
| `TZ` | UTC | The time zone, e.g. `America/New_York`. |
| `RASL_PORT` | `8080` | The web UI and API port of the default command and the health check. |
| `MQTT_HOST` | unset | The MQTT broker that the Home Assistant nodes (`HassLight`, `HassSwitch`, `HassSensor` and the rest) use ([docs](docs/nodes.md#home-assistant-over-mqtt)). A config with one fails to load while it is unset. |
| `MQTT_PORT` | `8883` with TLS, else `1883` | The broker's TCP port. |
| `MQTT_TLS` | `false` | `true` to connect over TLS, checking the broker's certificate against the public web roots. |
| `MQTT_TLS_CA` | unset | A CA certificate file (PEM) to check the broker against instead, for a private CA. Needs `MQTT_TLS=true`. |
| `MQTT_USERNAME`, `MQTT_PASSWORD` | unset | The broker login: both or neither. |
| `MQTT_CLIENT_ID` | `rasl` | The MQTT client id and the first level of rasl's topics; one per rasl on a broker. |
| `RASL_RECORDINGS_DIR` | unset | The folder [`Recorder`](docs/nodes.md#recorder) nodes save under. It must exist, be writable by rasl, and be outside the config's folder. Unset, they record nothing. |

Started as another user instead (`docker run --user`, Kubernetes `runAsUser`), it runs as that user,
ignores `PUID`/`PGID` and changes no owners; the volume must then be writable by that user. Started
as root, it needs Docker's default capabilities (`CHOWN`, `SETUID`, `SETGID`): with `--cap-drop ALL`
it cannot switch users and exits.

The image's `HEALTHCHECK` asks `GET /health`. That answers 503 (unhealthy) when the graph has
rate-driving sinks but has stopped ticking, and 200 when it is `ok` or `degraded` (the last config
reload failed and the previous graph still runs). The GraphQL `health` field reports the same.

The default command is `rasl /config/rasl.conf --api-host 0.0.0.0 --api-port $RASL_PORT`. Arguments
replace it and go to `rasl`, e.g. `--validate /config/rasl.conf`.

## Quick start

This graph needs no lights. A waveform sweeps the hue, a color node turns it into RGB, and a console
sink prints one frame a second. All 150 pixels show the same color, which goes once round the hue
circle every 10 seconds.

Save it as `rainbow.conf`:

```nginx
graph {
    node Waveform hue {
        shape sawtooth;
        frequency_hz 0.1;
        output_channels 150;
    }

    node Compose hsl {
        ports { hue; saturation; lightness; }
        output_type color:okhsl;
        connect hue hue;
        fill saturation 1;
        fill lightness 0.5;
    }

    node Color rgb rgb { connect hsl; }

    node ConsoleSink console {
        fps 1;
        connect rgb;
    }
}
```

Check it, then run it with the dashboard:

```bash
rasl --validate rainbow.conf
# Config valid: 4 nodes, order: ('hue', 'hsl', 'rgb', 'console')

rasl rainbow.conf --api-port 8080
# Dashboard: http://127.0.0.1:8080/
```

Open http://127.0.0.1:8080/ to see the graph. Press Ctrl+C to stop.

To drive real lights, swap the sink. This graph receives sACN universe 1 (by multicast or unicast) and
sends it on to a controller as universe 0.

```nginx
graph {
    node SacnUniverse input {
        universe 1;
    }

    node SacnUniverse output {
        universe 0;
        target "10.0.60.30";
        connect input;
    }
}
```

## Configuration

Config files are written in [knobly](https://github.com/mcurcio/knobly): directives ended by `;`, blocks in
`{ }`, `#` comments. Its [language reference](https://mcurcio.github.io/knobly/language/) has the whole
syntax. rasl reads these directives:

- **`graph { ... }`** holds the nodes. At least one is required. Several unnamed `graph { }` blocks (in one
  file or in included files) run together as one graph; a node id written in two of them is an error that
  names both places. Other top-level blocks are ignored, except `ui`, `runtime` and a named `graph Name { }`
  (see [Node types written as graphs](#node-types-written-as-graphs)). Inside a `graph { }` only `node` lines
  are allowed; any other directive is an error on its line.
- **`node <Type> <id> { ... }`** declares a node. Each directive in its block sets one field of the node's
  settings: a repeated directive becomes a list, a bare directive means `true`, and a nested block becomes a
  map. An unknown field is an error. `node <id> { type <Type>; ... }` also works.
- **`connect <source> [<port>];`**, inside the node that receives, wires an input. The source is a node,
  optionally with an output port and a slice: `hue`, `input.universe_1`, `pixels[0~150]`,
  `input.channels[0~150]`. The port is the receiving node's input port; leave it out when the node has only
  one input, or a default one (`LifxSink`'s is `color`).
- **`ui { host "127.0.0.1"; port 8080; }`**, at the top level, starts the web server without `--api-port`.
- **`runtime { max_consecutive_errors 10; }`**, at the top level: a node whose pull fails this many times in a
  row is disabled (no longer pulled) until a config reload changes it or rasl restarts. The default is 10, and
  0 means never. A node's own `max_consecutive_errors` setting overrides it.
  `debug_frames true;` in the same block is read but has no effect yet (rasl logs that it is not built).
  `transition 500ms;` (a duration with a unit, default `0s`, at most `1h`) shows a reload over that time instead of
  at once. Two mechanisms share it. When a reload adds, removes, restarts
  or rewires a node upstream of an output device (a sink) that it keeps, the device fades from the last frame it
  showed, held still, to the new graph's live output, on a smooth curve; each fade lasts at least two of the
  device's update periods, so a short transition still blends on a slow device. A node that takes new settings in
  place eases the ones whose change would jump its output (levels, rates); other settings, and nodes that do not
  ease, still step.

A larger example, with a variable, a snippet and a slice:

```nginx
@set $pixels 150;
@set $leds_host "10.0.60.30";

@snippet twinkle $source {            # a reusable block
    mode brightness;
    connect $source;
}

graph {
    node Waveform hue { shape sawtooth; frequency_hz 0.1; output_channels 450; }
    node Compose hsl {
        ports { hue; saturation; lightness; }
        output_type color:okhsl;
        connect hue hue;
        fill saturation 1;
        fill lightness 0.5;
    }
    node Color rgb rgb { connect hsl; }
    node TwinkleEffect sparkle { @use twinkle rgb; }
    node DdpSink leds {
        target $leds_host;
        max_count $pixels;
        connect sparkle[0~450];       # a slice: bounds separated by ~
    }
    # @include "more_sinks.conf";     # another file's directives, spliced in here
}
```

Settings typed as a frequency or a duration take units: a frequency is a number, `20hz` or `30fps`; a
duration needs a unit, such as `50ms`, `2s` or `1.5min`. Settings whose name ends in `_ms` or `_s`, and
`Crossfade`'s `seconds`, take a plain number in that unit.

**Only nodes that feed a sink run.** The sinks set the tick rate. A node that no sink pulls from never runs,
and `--validate` warns about it.

### Node types written as graphs

A named graph, `graph Name { ... }` at the top level of a file, defines a new node type out of several
nodes. A line `node Name id { ... }` then makes an ordinary node of that type: it has its own id, its own
settings and its own ports, and it runs on its own, independent of every other node of the type.

```nginx
graph Blend {                       # the node type: written once
    param amount mix.mix;           # a setting of the type: `amount` goes to mix's `mix`
    input a;                        # the first input is the default one
    input b;
    node Math mix { operation lerp; connect a a; connect b b; }
    output out mix;                 # the first output is the default one
}

graph {
    node Waveform warm { shape sawtooth; output_channels 3; }
    node Waveform cool { shape sine; output_channels 3; }
    node Blend left  { amount 0.25; connect warm a; connect cool b; }
    node Blend right { amount 0.75; connect warm a; connect cool b; }
    node ConsoleSink sink {
        connect left  dmx[0~3];
        connect right dmx[3~6];
    }
}
```

The lines of a named graph:

- **`node ...`** lines are the type's graph. They are written like the nodes of a running graph, and may use
  other node types written as graphs, but a type may not use itself, directly or through others.
- **`param <name> <node>.<key> [<node>.<key> ...];`** makes a setting of the type: a node of the type writes
  `<name> <value>;`, and that value goes to each target's inner `<key>` setting, so one setting can keep
  several inner nodes in agreement (`param min_saturation hist.min_saturation accent.min_saturation;`). A node
  of the type may write no other setting. The setting is required when an inner node's type requires `<key>`
  and the type's graph gives it no value there (`param level th.level;` over `node Threshold th;`): a node of the type that leaves it out
  is refused on its own line, naming the setting (`rasl/invalid-node`). The editor marks it "required".
- **`input <name>;`** adds an input port. Inner nodes read it by its name in their `connect` lines
  (`connect a a;`), and a `connect` line outside fills it (`connect warm a;`). With no port named, a
  `connect` line fills the first input.
- **`output <name> <node>[.<port>];`** adds an output port that reads an inner node's output. A `connect`
  line outside reads it as `connect left.out`; with no port named it reads the first output.

Inner nodes run under path ids, `<node id>/<inner id>`: `left/mix` above (an input runs as one more plan node,
`left/a`). The path ids are what the log, `--describe` and the metrics show. Because `/` joins them, a
`/` in a written node id is an error (`rasl/node-id`).

rasl ships some graph types in files of its own: `@include "rasl:<name>";` (no `.conf`) at the top level
reads one, such as `rasl:palette` for a picture's main colors. rasl never writes those files and the editor
locks their lines ([docs/nodes.md](docs/nodes.md#graph-types-shipped-with-rasl) lists them).

Where a named graph may be written, and what is refused:

- At the top level of the root file, or of a file included once. Written inside another graph, in a snippet,
  or in a file included twice, it is `rasl/graph-type-place`.
- A type named like a built-in node type (`Math`, `Waveform`) is `rasl/type-name-clash`, and so are two
  named graphs with one name.
- Inside a named graph, only `node`, `param`, `input` and `output` lines are allowed, and a `connect` line
  there reads only that graph's own nodes and inputs (`rasl/graph-type-scope`).

A [snippet](https://mcurcio.github.io/knobly/language/) and a graph type differ in what they make. A snippet
fills in the lines of one node (`@use` inside a node block). A graph type makes a new node type out of
several nodes, with settings and ports of its own, and each node of it runs as those nodes.

In the editor, each node of a graph type is its own card with its own wires. Expand a card to see that node's
inner nodes, their live values and their wires in place; the inner nodes are read-only there, since changing
the type means editing its graph, a separate action. A file that holds nodes of the running graph and is
included from another file is drawn as a frame around its nodes, open when the editor opens, and a person can fold one.

A problem in a config is reported with its file, line and column, the source line and a caret:

```text
Error loading config: bad.conf:2:5: rasl/connect: Node 'rgb': Unknown source node 'hsl'
    node Color rgb rgb { connect hsl; }
    ^^^^
```

## Node types

Each type except `cron` also answers to its class name (`Waveform` and `WaveformNode` are the same). Every
node takes `metadata`. [docs/nodes.md](docs/nodes.md) lists every type's settings, with their types and
defaults, and has a working example for each sink.

| Type | What it does | Inputs | Outputs |
|---|---|---|---|
| **Sources** | | | |
| `Waveform` | Sine, triangle, sawtooth, square or attack-decay wave per channel | `phase`, `speed` | `out` |
| `SineSource` | Sine wave on every channel, for testing | | `dmx` |
| `SeededRandom` | Fixed random values per channel, drawn once from a seed | | `out` |
| `literal` | A constant, e.g. `node literal red color:srgb [[1,0,0]];` | | `out` |
| `cron` | 1 while the local time matches a cron schedule, else 0, e.g. `node cron night 0 22;` | | `out` |
| `SacnUniverse` | One sACN universe: receives it (raw channel values, a packet counter, a stream-terminated flag) when an output is connected, sends it when `dmx` is | `dmx` | `dmx` (the default), `count`, `terminated` |
| `HassLight` | Rust only: a light in Home Assistant (MQTT) whose on/off, brightness and effect drive the graph | | `on`, `brightness`, one per effect |
| `HassButton` | Rust only: a button in Home Assistant; counts its presses | | `pressed` |
| `HassScene` | Rust only: a scene in Home Assistant; counts its activations | | `activated` |
| `HassState` | Rust only: follows an on/off entity Home Assistant owns, through its MQTT Statestream | | `on` |
| **Transforms** | | | |
| `Compose` | Interleaves named inputs into one payload, such as a color | the names in `ports { }` | `out` |
| `Color` | Converts to a color model, e.g. `node Color rgb rgb { ... }` | `color` | `color` |
| `ColorCorrection` | Gamma, saturation, brightness and per-channel scale and offset; any color in, device levels out (for a sink that takes a matrix) | `input` | `out` |
| `Math` | Element-wise multiply, add, subtract, min, max, screen or lerp; a color operand's model is kept | `a`, `b` | `out` |
| `MatrixMultiply` | Applies a fixed matrix to each channel vector | `input` | `out` |
| `RangeMap` | Maps each channel to its own range | `input` | `out` |
| `Reshape` | Regroups values into rows of N components, e.g. DMX channels into RGB pixels | `input` | `output` |
| `RandomMap` | Scatters the input's rows over the output at random, drawn once (a shuffle when the output has at most as many rows), optionally seeded | `input` | `out` |
| `Smooth` | Smoothing and slew limiting over time, optionally sped up by a `rate` input or stepped once per new frame | `input`, `reset`, `rate` | `output` |
| `Comparator` | Rust only: whether the input matches a reference of the same shape, every value within a tolerance, and the largest difference | `input`, `reference` | `matches`, `difference` |
| `Threshold` | True once the input (its largest or mean value) has stayed below a level for a set time; no new frames count as below | `input` | `below` |
| `Rises` | Rust only: counts a bool's off-to-on changes, so a level can drive an input that takes a count (a `CueStack`'s `go`) | `input` | `out` |
| `SelectColumns` | Chosen columns of every row, in the order given, as a plain matrix | `input` | `out` |
| `PadRows` | Appends rows of one value after the last row, keeping the input's type where it can | `input` | `out` |
| `SlotPicker` | Picks a binned table's few main parts (slots: windows of bins a fraction of the range wide, or extra rows), with hysteresis, each keeping its row | `cover`, `score`, `part` (optional: the whole's part the rows stand for) | `slots` |
| `SlotSum` | Sums a binned table's rows over slots (SlotPicker's or a literal), column by column | `table`, `slots` | `sums` |
| `Shares` | Parts of a whole and its off part as shares summing to 1, the off row last, and the part no part counts | `parts`, `off` | `shares`, `uncounted` |
| `HueHistogram` | Sums a picture's cells by hue into a hue table (one bin per 1/360 turn of hue, a neutral row, a dark row) | `input` | `out` |
| `HueStats` | A hue table's readings, one port each: lit brightness, dark, neutral and coloured parts, dark depth, saturation, colored chroma per hue bin | `input` | `brightness`, `dark`, `neutral`, `coloured`, `dark_depth`, `saturation`, `hues` |
| `HueColor` | Summed hue-table rows (SlotSum's) as OKLab colors, each by its slot's kind | `sums`, `slots` | `out` |
| `HueDistance` | How far apart two hue tables are (symmetric) | `a`, `b` | `out` |
| `Lift` | Colors scaled to a brightness `level` (default full), hue kept, in the color's own model (srgb, linear, rec709_rgb_prime, oklab or oklch) | `input`, `level` | `out` |
| `Accent` | A picture's most colorful colored cell, as OKLab; black when none is colored | `input` | `out` |
| `Bands` | Lays a few colors along a string as bands sized by their shares, blended in OKLab | `colors`, `shares` | `out` |
| `Allocate` | Shares a string's lights out among a few rows (colors, or rows of any type and width) by their shares, at random places drawn once; each light keeps its row and only as many lights change as the shares require | `colors`, `shares` | `out` |
| `MatchDistribution` | Rows spread as a weighted set of rows is: a string that holds a picture's own mix of colors, each light moving as little as it can | `rows`, `shares` | `out` |
| `Energy` | How fast the input picture is changing (0 to 1), and a flag for a hard scene cut | `input` | `energy`, `cut` |
| `Propagate` | Delays each row more than the one before, so a change travels along the rows as a wave | `input` | `out` |
| `TwinkleEffect` | Per-pixel twinkle over a color input (writes rgb, or OkHSL in `whiteness` mode) | `input` | `out` |
| `Crossfade` | Fades between two colors when a selector changes, in the model that carries both | `input0`, `input1`, `selector` | `out` |
| `HassSwitch` | Rust only: a switch in Home Assistant whose state drives the graph; a change in `current` sets it | `current` | `on` |
| `HassSelect` | Rust only: a select in Home Assistant (one of named options); a change in `current` (an index) selects | `current` | `index`, one per option |
| `HassNumber` | Rust only: a number in Home Assistant, min to max; a change in `current` sets it | `current` | `value` |
| **Sinks** | | | |
| `ConsoleSink` | Prints frames to the log | `dmx` | |
| `SacnUniverse` | Sends one sACN universe when `dmx` is connected (see Sources) | `dmx` | |
| `DdpSink` | Sends pixels over DDP; converts colors to rgb on input, sends a plain matrix as it is | `input` | |
| `LifxSink` | Sets LIFX bulbs, while `enabled` is true when it is connected | `color`, `enabled` | |
| `GoveeLight` | Sets a Govee light over its LAN API | `light` | |
| `Recorder` | Saves what any outputs publish to disk, without changing the show, while `on` is true when it is connected | one per name in `ports`, `on` | |
| `HassBinarySensor` | Rust only: shows a bool in Home Assistant as a binary sensor | `state` | |
| `HassSensor` | Rust only: shows a number in Home Assistant as a sensor | `value` | |
| `HassEvent` | Rust only: each rising edge of an input is that event type in Home Assistant | one per event type | |

Graph types shipped with rasl, read with `@include "rasl:palette";` ([docs/nodes.md](docs/nodes.md#graph-types-shipped-with-rasl)):

| Type | What it does | Inputs | Outputs |
|---|---|---|---|
| `HueSmooth` | Smooths hue tables: rests while the picture is still, follows faster as it moves (by `response`, a setting or a connected signal) | `tables`, `response` | `out`, `drift` |
| `HueSlots` | Decides a hue table's few main colors (each a slice of the hue wheel `slice_width` turns wide, or the neutral slot), each keeping its row: a `SlotPicker` over the table's cells and chroma | `table` | `slots` (`count` x 3, centre and width in turns) |
| `HueSlice` | Counts a hue table over slots (HueSlots' or a literal meter in turns): each slot's color and share, and an off row for the dark part | `table`, `slots` | `colors`, `shares`, `uncounted` |
| `Palette` | A picture's main colors at full brightness, their shares with an off row for the dark part, its brightness, its most colorful cell at full brightness (colors and accent are OKLab), and the smoothed hue table and slots for readers | `cells`, `response` | `colors`, `shares`, `brightness`, `accent`, `table`, `slots` |
| `PaletteString` | A string of lights in a picture's main colors, as many lights per color as its share, at the picture's brightness, each easing to a new color (`easing`), all OKLab with no conversion inside; takes every Palette setting | `cells`, `response` | `out` |

`rasl --describe <file>` prints the nodes, their ports and the edges of a config as JSON.

## Command line

```text
rasl [-h] [-v] [--validate] [--describe] [--api-port PORT] [--api-host HOST] [--no-watch] [--profile] [config]
```

| Option | What it does |
|---|---|
| `config` | The config file to run. |
| `--validate` | Load the config, print the node count and run order, and exit. |
| `--describe` | Print the graph as JSON on stdout and exit. Log lines go to stderr, so the output can be piped (e.g. to `jq`). |
| `--api-port PORT` | Start the web server on this port. Overrides the `ui` block. |
| `--api-host HOST` | The address the web server binds when `--api-port` is given. Default `127.0.0.1`. Without `--api-port`, the `ui` block's `host` is used. |
| `--no-watch` | Do not reload the config when it changes. |
| `--profile` | Accepted, but profiling is not built yet: rasl says so and runs. |
| `-v`, `--version` | Print the version. |

Without `--api-port` or a `ui` block, no web server runs.

## Web UI and API

When the web server runs, it serves:

- **`/`**: the graph editor: the graph as the config file writes it, with each node's ports and live health.
  Drag from an output to an input to connect them (the ports that take the wire light up), drop a wire on
  empty canvas (or press ⌘K) to add a node, select and press Delete to remove, and edit a node's settings in
  the inspector, at a `$variable`'s definition or only on its line. Changes queue, drawn dashed, with the diff they make to the file and any
  error; **Save** writes the file and the running graph reloads it. Editing needs a watched config (no
  `--no-watch`). The page is built from `web/` and needs no internet access.
- **`/graphql`**: a GraphQL API. It reads the running graph, its
  metrics and health, and the config as written; its mutations are the editor's edits to the config files
  ([docs/web-api.md](docs/web-api.md)). Subscriptions run over the graphql-transport-ws protocol.
- **`GET /metrics`**: Prometheus metrics: what every node costs and how it fails, the frames each sink sent and
  skipped, and the state of the show and the config ([docs/metrics.md](docs/metrics.md)).
- **`GET /health`**: JSON with `status`, uptime, tick count, time since the last tick, disabled nodes and the
  result of the last reload. `status` is one of:

  | Status | Meaning | HTTP |
  |---|---|---|
  | `ok` | The graph is running. | 200 |
  | `degraded` | It is running, but a node was disabled after repeated failures (see `runtime` above), or the last config reload failed and the previous graph still runs. | 200 |
  | `stalled` | It has rate-driving sinks, but no tick has finished for 10 ticks at the slowest sink's rate (at least 5 seconds). | 503 |

The server has no authentication. It binds `127.0.0.1` unless `--api-host` (with `--api-port`) or the `ui`
block's `host` says otherwise (the container passes `0.0.0.0`).

## Live reload

rasl watches the config file, and every file it includes, while it runs. Save a change and the running graph
follows within about a second, at the next tick; nothing restarts but what changed:

| You change | What happens |
|---|---|
| a comment, the layout, the order of nodes | nothing |
| a node's settings | that node is restarted with the new settings (a node that can take them while running, like `Smooth`, keeps its state) |
| a node's `connect` lines | the routing changes; the node keeps running |
| a `@set` variable or an included file | the nodes that read it change, as above |
| add or remove a node | it is started or stopped |
| the `ui` or `runtime` block | nothing until rasl is restarted (a warning says so); a bad value is still reported |

A config with a problem is never applied, in whole or in part. The problem is printed with its file, line and
column, the graph keeps running as it was, and `/health` reports `degraded` until the files are valid again.

Run with `--no-watch` to turn this off.

## Documentation

- [docs/](docs/README.md): the documentation index.
- [knobly language reference](https://mcurcio.github.io/knobly/language/): the config file syntax.
- [CONTRIBUTING.md](CONTRIBUTING.md): the repository layout, building, testing and writing a node.
- [docs/architecture.md](docs/architecture.md): the crates and the contracts between them.

## Contributing

Bug reports and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) explains how to set up a
checkout, run the checks and open a pull request.

## License

rasl is released under the [MIT License](LICENSE).
