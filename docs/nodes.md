# Node settings

This page lists the settings of every built-in node type. The [README](../README.md#node-types) lists
the types, with their inputs and outputs, and [Configuration](../README.md#configuration) explains the
config file itself.

The tables come from each node's settings model (its `Config` class in `src/rasl/nodes/` or
`src/rasl/devices/`). "Required" means the config fails to load without it.

## How settings are written

Each directive in a node's block sets one setting. A repeated directive becomes a list, a bare directive
means `true`, and a nested block becomes a map. An unknown setting is an error.

```nginx
node DdpSink leds {
    target "192.168.1.50";   # a string
    fps 30;                  # a frequency
    push_every_packet;       # a bare directive: true
    connect rgb;
}
```

Three types also take values on the node's own line, after the name:

| Type | Line | Sets |
|---|---|---|
| `Color` | `node Color <id> <model>;` | `model` |
| `literal` | `node literal <id> <kind>[:<subtype>] <value>;` | `payload_kind`, `payload_subtype`, `literal_value` |
| `cron` | `node cron <id> <field> [<field> ...];` | `schedule` (1 to 5 cron fields) |

Every other type refuses values there.

Value types used below:

- **frequency**: a number (hertz), or a number with `hz` or `fps`, such as `20hz` or `30fps`.
- **duration**: a number with a unit, such as `50ms`, `2s` or `1.5min`.
- **float**, **int**, **bool**, **string**: plain values. A setting whose name ends in `_ms` or `_s`, and
  `Crossfade`'s `seconds`, takes a plain number in that unit.

### Settings every node takes

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `metadata` | map of strings | empty | Key-value metadata attached to the node's frames: `metadata { room den; zone 2; }`, or `metadata "room=den" "zone=2";`. Both forms may be used together; a key given twice is an error. |
| `max_consecutive_errors` | int, 0 or more | the `runtime` block's (10) | Disable this node after this many failed pulls in a row; 0 means never. |

Source nodes (`Waveform`, `SineSource`, `SeededRandom`, `literal`, `cron`, `HassLight`) also accept `fps`
(a frequency from 0.1 to 1000 Hz, unset by default). Only `SineSource` uses it; the other sources run at
the rate the sinks set.

`ConsoleSink`, `DdpSink` and `GoveeLight` take `input_port`, which renames their input port.
Their defaults are `dmx`, `input` and `light`. The name matters only when a `connect` line names
the port.

### Connecting to a node with more than one input

`connect <source>;` with no port works only when the receiving node has one input. `Waveform` (`phase`,
`speed`), `Math` (`a`, `b`), `Smooth` (`input`, `reset`), `Crossfade` and `Compose` have more than one, so
name the port: `connect m input;`. Without it the config fails with `No default port`.

## Sources

### Waveform

A periodic wave per channel. The optional `phase` input offsets each channel's phase (0 to 1), and the
optional `speed` input multiplies each channel's frequency.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `output_channels` | int | `512` | Number of output channels. |
| `shape` | `sine`, `triangle`, `sawtooth`, `attack_decay`, `square` | `sine` | Wave shape. |
| `frequency_hz` | float | `1.0` | Base frequency in hertz. |
| `attack_ratio` | float | `0.33` | Fraction of the cycle spent rising, for `attack_decay`. |
| `duty` | float | `0.5` | Fraction of the cycle that is high, for `square`. |
| `topic` | string | `waveform.<id>` | Topic name on the output frames. |

```nginx
node Waveform hue { shape sawtooth; frequency_hz 0.1; output_channels 150; }
```

### SineSource

A sine wave on every channel, for testing. Unlike the other sources it runs on its own timer, at `fps`.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `fps` | frequency | 30 | Rate at which it writes frames. |
| `output_channels` | int | `512` | Number of output channels. |
| `frequency_hz` | float | `1.0` | Sine frequency in hertz. |
| `amplitude` | float | `0.5` | Wave amplitude. |
| `offset` | float | `0.5` | Value at the centre of the wave. |
| `topic` | string | unset | Topic name on the output frames. |

### SeededRandom

Fixed random values per channel, drawn once from a seed.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `seed` | int | `42` | Random seed. |
| `output_channels` | int | `512` | Number of output channels. |
| `output_type` | `phase`, `speed`, `uniform`, `binary` | `uniform` | `phase`: 0 to 1. `speed`: `min_speed` to `max_speed`. `uniform`: `min_value` to `max_value`. `binary`: 0 or 1. |
| `min_value`, `max_value` | float | `0.0`, `1.0` | Range for `uniform`. |
| `min_speed`, `max_speed` | float | `1.0`, `3.0` | Range for `speed`. |
| `density` | float | `0.1` | Probability of a 1, for `binary`. |
| `topic` | string | unset | Topic name on the output frames. |

```nginx
node SeededRandom rnd { seed 7; output_channels 3; output_type speed; min_speed 1; max_speed 2; }
```

### literal

A constant. It is written on one line: the payload kind, an optional subtype after `:`, then the value.
The kind is `color` (the subtype is a color model; default `srgb`) or `matrix`.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `payload_kind` | string | required | `color` or `matrix`. |
| `payload_subtype` | string | unset | The color model, for `color`. |
| `literal_value` | string | required | The value, as a number or a nested list. One row per element. |

```nginx
node literal red color:srgb [[1, 0, 0]];
node literal gains matrix [[1.0, 0.9, 0.8]];
```

### cron

1 while the local time matches a cron schedule, else 0. The fields are minute, hour, day of month, month
and day of week; missing trailing fields mean `*`. This type answers only to `cron`, not to its class
name.

A field is `*`, a value (`5`), a range (`1-5`) or a comma-separated list of those (`0,15,30-40`). `/n`
after any of them takes every n-th value: `*/15` counts from the field's lowest value, `10-40/10` from 10,
and `5/15` from 5 to the field's highest. Day of week runs 0 to 6 from Sunday, and 7 is Sunday too, so
`*/2` is Sunday, Tuesday, Thursday and Saturday. Every field must match: when a day of month and a day of
week are both given, both are required (cron itself takes either).

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `schedule` | string or list of strings | `*` | The cron fields, on the node's line or as one string in the block. |

```nginx
node cron night 0 22;                          # 22:00 to 22:00:59
node cron evening { schedule "0 22-23 * * *"; }
```

### SacnUniverse

One sACN (E1.31) universe, in either direction or both. It receives the universe when any of its outputs is
connected, and sends it when its `dmx` input is; with nothing connected it opens nothing.

| Output | Type | Meaning |
|---|---|---|
| `dmx` (default) | matrix, `channels` rows of 1 column | Each DMX slot / 255 (0 to 1). A packet with fewer slots leaves the rest at 0. |
| `count` | counter | Advances once per data packet accepted, identical data included. Wraps at 65536. |
| `terminated` | bool, 1 element | 1 once the source ends its stream (and no other source is live), 0 again when data arrives. |

It makes no policy of its own: grouping channels into pixels is `Reshape`, joining universes is `connect`
ranges, and what to do when a stream stops is wiring downstream: `count` stops advancing and `terminated`
turns 1. No built-in node reads a `count` yet; the nodes that will (detecting a count that stops) are planned
(bead rasl-2lg.6).

Every SacnUniverse on the same `bind` and `port` shares one socket. It joins the universe's multicast
group (239.255.hi.lo) and takes unicast too; universe 0 has no group and is unicast only. If the join fails (as
on a Docker bridge network) rasl logs a warning and receives unicast only. Packets rasl sent itself are dropped.
Of several sources on one universe, the one with the highest priority wins; at equal priority the first seen
holds it until it ends its stream or is silent for 2.5 s.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `universe` | int, 0 to 63999 | required | Universe number. |
| `channels` | int, 1 to 512 | `512` | Rows on the `dmx` output, and slots in each packet sent. |
| `bind` | string | `0.0.0.0` | Local address. Receiving: the interface multicast groups are joined on (on Linux the socket still takes unicast on every interface). Sending: the address packets leave from, and the interface multicast goes out on. |
| `port` | int | `5568` | UDP port to receive on. |
| `target` | string | unset | Send to this IP address by unicast; unset sends to the universe's multicast group. Required to send universe 0. |
| `fps` | frequency, 1 to 1000 Hz | `40hz` | Packets sent per second; the node drives the graph at this rate while sending. |
| `priority` | int, 0 to 200 | `100` | sACN priority of packets sent. |
| `source_name` | string | `RASL` | sACN source name of packets sent (63 bytes at most). |
| `ttl` | int | `8` | Time to live of multicast packets sent. |
| `send_port` | int | `0` | Local UDP port to send from (0 picks one). |
| `sync` | int, 0 to 63999 | `0` | Synchronization universe of packets sent; 0 for none. |

**Sending.** `fps` times a second the node sends its input's latest frame as one packet: values row by
row, clipped to 0..1, times 255 (truncated), cut or padded to `channels` slots. Nothing is sent before the
first frame. Nodes sending on the same `bind` and `send_port` share one socket, under one sACN
source id (CID) per rasl. When no node sends a universe any more, three stream-terminated packets go out; a
live reload that keeps the universe sends none. Two nodes sending the same universe to the same place load
with a warning: their packets interleave.
Its outputs are pushed: a node reading them gets the latest frame without pulling the SacnUniverse, so a node
wired both ways still sends at its own `fps`.

**Synchronization.** Universes sent with the same `sync` change together on receivers that support
E1.31 synchronization: after each tick in which they sent data, rasl sends one synchronization packet for
that universe (to its multicast group, or to each `target`). Give them equal rates, or whole multiples
(40 and 20 Hz); other rates rarely share a tick and load with a warning. When receiving, data that names a
synchronization universe is held until its source's synchronization packet releases it, all universes at
once; if the source has sent none in the last 2.5 s, data is delivered as it arrives. The receiver joins the
synchronization universe's multicast group the first time data names it.

A live reload restarts the node when its wiring changes, since what it opens follows its wiring.

Receive two universes as one run of RGB pixels:

```nginx
node SacnUniverse u1 { universe 1; channels 432; }
node SacnUniverse u2 { universe 2; channels 24; }
node Reshape pixels {                # 152 RGB pixels: 144 from universe 1, then 8 from universe 2
    components 3;
    connect u1 input[0~432];
    connect u2 input[432~456];
}
```

Send 340 RGB pixels across two universes that change together (510 channels each):

```nginx
node Waveform pattern { output_channels 1020; }
node SacnUniverse wall_1 { universe 10; channels 510; sync 99; connect pattern[0~510]; }
node SacnUniverse wall_2 { universe 11; channels 510; sync 99; connect pattern[510~1020]; }
```

### HassLight

A light in Home Assistant whose settings drive the graph. It appears in Home Assistant through MQTT discovery
as a light with on/off, brightness and an effect list (the JSON schema), and what Home Assistant sets comes out
of its outputs. It needs Home Assistant's MQTT integration and a broker both can reach; see
[Home Assistant over MQTT](#home-assistant-over-mqtt) for the topics and the shared connection.

| Output | Type | Meaning |
|---|---|---|
| `on` | bool, 1 element | Whether the light is on. |
| `brightness` | matrix, 1 element, 1 column | The output level, 0 to 1: the level set while on, 0 while off. Multiply a look by it (`Math`) to dim it and black it out when the light is off. |
| one per effect, named as the effect | bool, 1 element | True for the effect selected, false for the others, whether the light is on or off. Each can drive a `Crossfade` selector or mask a `Math`. |

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `effects` | block of names | none | The effects, in the order Home Assistant lists them: `effects { movie; ambient; }`. Each is an output, so each must be a port name (letters, digits and `_`), not `on` or `brightness`, and not named twice. |
| `broker` | string | required | The MQTT broker's host name or IP address. |
| `port` | int, 1 to 65535 | `1883`, or `8883` with `tls` | The broker's TCP port. |
| `tls` | bool | `false` | Connect over TLS, checking the broker's certificate. |
| `tls_ca` | string | unset | A CA certificate file (PEM) to check the broker against; unset uses the system's trusted CAs. Needs `tls`. |
| `username` | string | unset | The user to sign in as; unset signs in anonymously. |
| `password_env` | string | unset | The name of the environment variable that holds the password (never the password itself). Needs `username`; without `tls` the node loads with a warning (`rasl/mqtt-cleartext-password`), as the password would cross the network in the clear. |
| `client_id` | string | `rasl` | The MQTT client id, and the first level of every topic this rasl publishes. Give each rasl on one broker its own. |
| `discovery_prefix` | string | `homeassistant` | Home Assistant's MQTT discovery prefix. |
| `object_id` | string | the node id | The entity's id within this rasl, and its topic level: letters, digits, `_` and `-`. A node whose id is not one (a quoted id) must set it. |
| `name` | string | the node id | The name Home Assistant shows. |

- **Starting.** Until Home Assistant or the broker says otherwise, the light is on, at full brightness, in the
  first effect. At start it takes the first retained state the broker sends, if one comes before any command,
  as its state: its last setting, from before a restart or a reload. It publishes no state of its own until
  it has restored one or taken a command, so a first run never overwrites a setting the broker holds.
- **Commands.** Turned off, it keeps its brightness and effect for when it comes back. Turned on from off
  without an effect named, it shows the first effect; already on, it keeps its effect. A brightness of 0
  turns it off, as Home Assistant does. Transitions and colors are ignored. A command it cannot read (an
  unknown effect, a brightness out of range) is logged and changes nothing.
- **Echo.** Every change goes back to Home Assistant on the state topic, retained, and is published again
  on every reconnect.
- **Outputs are pushed.** They are written as commands arrive and published at the start of the next tick;
  the node has no rate of its own.
- **Outages.** It never waits for the broker. While the broker is unreachable the outputs stay as they were
  and Home Assistant shows the light unavailable.

```nginx
node HassLight living_room {
    broker mqtt.example.lan;
    tls true;
    username rasl;
    password_env RASL_MQTT_PASSWORD;
    name "Living Room";
    effects { movie; ambient; }
}
```

## Transforms

### Compose

Interleaves named inputs into one payload, such as a color. Its inputs are the names in `ports`, in order.
Every port needs a `connect` line or a `fill` value.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `ports` | block of names | required | Input port names, in interleave order: `ports { hue; saturation; lightness; }`. |
| `fill` | `<port> <value>`, repeated | none | A constant for a port that is not connected. |
| `output_type` | string | `array` | `array` for plain numbers, or a payload type such as `color:okhsl`. |
| `output_channels` | int | unset | Values per port. Required when every port uses `fill`. |

```nginx
node Compose hsl {
    ports { hue; saturation; lightness; }
    output_type color:okhsl;
    connect hue hue;
    fill saturation 1;
    fill lightness 0.5;
}
```

### Color

Converts its input to a color model, given on the node's line.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `model` | `oklch`, `oklab`, `okhsl`, `okhsv`, `hsbk`, `srgb`, `rgbw`, `rgb`, `hsl`, `linear`, `rec709`, `rec709_rgb_prime` | required | Output color model. |

```nginx
node Color rgb rgb { connect hsl; }
```

### ColorCorrection

Gamma, saturation, brightness, and per-channel scale and offset.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `gamma` | float | `2.2` | Output gamma curve. |
| `saturation` | float | `1.0` | Saturation multiplier. |
| `brightness` | float | `1.0` | Brightness multiplier. |
| `r_scale`, `g_scale`, `b_scale` | float | `1.0` | Per-channel scale. |
| `r_offset`, `g_offset`, `b_offset` | float | `0.0` | Per-channel offset. |

### Palette

Finds the main colors of a picture sent as a few hundred cells (for example a TV picture as a 16x9 grid).
A plain average of such a picture turns grey; Palette keeps its strong colors instead. On each new frame it
groups the cells by color (k-means in OKLab) into `count` slots. A slot's color has the mean lightness and
hue of its cells and the average chroma (colorfulness) of its cells, so a group of reds stays as red as its
cells. Slots are ranked by `share x (1 + vividness x chroma / 0.2)`, so a colorful slot can rank above a duller
one that covers a little more of the picture. A slot passes the one above it only when its score is more than
10% higher, so near-equal slots do not swap from frame to frame.

Outputs, written on every pull once the first frame has arrived (nothing before that):

- `colors`: `count` rows of sRGB, best first.
- `shares`: `count` x 1 matrix, the fraction of cells in each slot. A picture with fewer distinct colors than
  `count` fills the rest with share 0.
- `accent`: one row, the most colorful cell that is not dark, as it came in.

The input is a color payload of any model, or a plain N x 3 matrix taken as sRGB. A new frame is one with a
new timestamp; the clustering starts from the last frame's slots, so the palette follows a changing picture
smoothly. A slot of cells whose hues disagree (red with cyan, say) fades toward grey rather than taking a
vivid color neither has. Slot colors are clipped into sRGB, so a very vivid mix can shift a little in hue at
the gamut edge. `count` sets the output sizes when the graph is built, so a config reload that changes it is
refused whole (the node keeps all its old settings and logs the error); restart to change it. The clustering stops once no cell changes slot;
a new frame of 144 cells takes about 0.2 ms with the defaults and under 0.8 ms at the largest settings
(measured on an arm64 laptop).

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `count` | int, 1 to 8 | `4` | How many colors the palette holds. |
| `vividness` | float, 0 to 4 | `1.0` | How much a slot's chroma raises its rank; 0 ranks by share alone. |
| `iterations` | int, 1 to 20 | `4` | Clustering steps run on each new frame. |

```nginx
node Palette screen { count 4; vividness 1.5; connect cells; }
```

### Math

Element-wise arithmetic on inputs `a` and `b`. A constant can stand in for an input that is not
connected.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `operation` | `multiply`, `add`, `subtract`, `min`, `max`, `screen`, `lerp` | `multiply` | The operation. |
| `constant_a`, `constant_b` | float | unset | Value used for `a` or `b` when it is not connected. |
| `mix` | float | `0.5` | Mix factor, for `lerp`. |
| `clamp` | bool | `true` | Clamp the output to 0 to 1. |

```nginx
node Math dim { operation multiply; constant_b 0.5; connect shuffle a; }
```

### MatrixMultiply

Applies a fixed square matrix to each channel vector.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `matrix` | list of rows, repeated | required | One `matrix [ ... ];` directive per row. Rows and columns must match. |

```nginx
node MatrixMultiply swap { matrix [0, 1, 0] [1, 0, 0] [0, 0, 1]; connect rgb; }
```

### RangeMap

Rescales each component from its own `[min, max]` range to 0 to 1.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `ranges` | list of `[min, max]` pairs | required | One pair per component; max must be above min. |
| `clamp` | bool | `true` | Clamp inputs to the range before rescaling. |

```nginx
node RangeMap rm { ranges [0, 1] [0, 1] [0, 1]; connect rnd; }
```

### Reshape

Regroups a matrix's values into rows of `components`, reading and writing row by row: 510 single
channels become 170 RGB triplets with `components 3`, and 170 triplets become 510 channels with
`components 1`. Nothing is reordered. The input is `input` and the output `output`, a plain matrix of
`components` columns.

The input's total values (rows × columns) must be a multiple of `components`. When every source's rows
and width are known at load, a total that is not is refused there, on the `connect` line: 512 channels
into `components 3` fails, 510 loads. Several sources joined into the input by target slices count the
frame the input receives, gaps included. Otherwise the node fails on the frame that breaks the rule.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `components` | int, at least 1 | required | Values per output row. Changing it restarts the node. |

```nginx
node SacnUniverse dmx { universe 1; channels 510; }   # 510 channels: a multiple of 3
node Reshape rgb { components 3; connect dmx; }       # 170 RGB pixels
```

### RandomMap

Maps input channels to output channels at random.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `channel_count` | int | input count | Number of output channels. |
| `seed` | int | unset | Seed for a repeatable mapping. |

### Smooth

Smoothing and slew limiting over time. Its inputs are `input` and `reset`, so name the port when you
connect it.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `smooth_period` | duration | `50ms` | Response time; `0ms` turns smoothing off. |
| `slew_period` | duration | `0s` | Shortest time a full-scale change (0 to 1) may take; smaller changes take proportionally less. `0ms` turns it off. |
| `bypass_epsilon` | float | `0.0` | Reuse the previous output when the change is below this. |

```nginx
node Smooth s { smooth_period 200ms; connect dim input; }
```

### Threshold

One boolean, `below`: true once the input has stayed strictly below `level` for `below_for`, false once it has
stayed at or above `level` for `above_for`. A change shorter than that time never flips it. No picture counts
as dark: before the first frame, and once no new frame has arrived for `below_for`, the input counts as below.
It writes false on its first pull and a value on every pull, so it can drive a `Crossfade` selector.

- Between new frames the last frame's value holds. A new frame is one with a new timestamp.
- The source must keep re-sending a static picture. A source that sends only when the picture changes goes
  quiet on a paused picture, and after `below_for` that counts as no picture.
- A `below_for` shorter than the source's frame period (`0s` included) makes each pull between two frames
  count as no picture, so the output can flip when the node is pulled faster than its source sends.
- Feed `input` from one connection. A frame built from several connections carries the first one's
  timestamp, so new frames from the others are not seen as new.
- `level` is compared with the stored values as they are: for a color payload, its encoded values (sRGB,
  linear, ...), not a perceived brightness. NaN values are ignored; a matrix with no numbers counts as 0.
- A span is counted from the first pull that sees the new condition.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `level` | float, 0 to 1 | required | Values strictly below this count as below. |
| `measure` | `max`, `mean` | `max` | How the matrix becomes one number: its largest value, or the average of all its values. |
| `below_for` | duration | `0s` | How long the input must stay below before `below` turns true. |
| `above_for` | duration | `0s` | How long the input must stay at or above before `below` turns false. |

```nginx
node Threshold tv_off { level 0.05; below_for 30s; above_for 2s; connect picture; }
```

### Bands

Lays `colors` along a string as bands as wide as their `shares`. `colors` is k colors (a color payload, or a
plain matrix taken as sRGB) and `shares` is k numbers (k x 1); only their ratio matters, so 3:1 gives a band of
three quarters of the string and one of a quarter. The bands follow the input order from the first light to the
last. A share below `min_share` of the total is dropped and the others fill the string (if every share is that
small, the largest is kept). Negative or non-number shares count as 0, and if the inputs differ in length the
extra rows of the longer one are ignored.

- `repeat` lays the whole pattern that many times along the string.
- Each light takes the color at its centre, so band edges move a little at a time when shares change (with
  `blend` 0 an edge still moves one whole light at a time).
- `blend` softens each edge: the zone is `blend` times the width of the narrower band beside it, centred on the
  edge, mixed in OKLab (red and green meet at a clean orange). The last band blends into the first, so the
  pattern has no seam.
- `drift` scrolls the pattern by that many lights per second toward higher light numbers (negative toward
  lower), counted from the tick time so it does not depend on the pull rate. A config reload keeps the offset.
- With no frame on an input, or shares that are all 0, it writes nothing. Otherwise it writes `count` rows of
  sRGB on every pull.
- `count` is fixed when the graph is built: a reload that changes it is refused whole (the node keeps all its
  old settings and logs the error); restart to change it. A color that is not a number reads as black.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `count` | int, 1 or more | required | Number of lights in the output. |
| `repeat` | int, 1 or more | `1` | How many times the pattern repeats along the string. |
| `blend` | float, 0 to 1 | `0.3` | Share of each band edge cross-faded into its neighbour. |
| `drift` | float | `0.0` | Lights per second the pattern scrolls. |
| `min_share` | float, 0 to 1 | `0.02` | Bands whose share of the total is below this are dropped. |

```nginx
node Bands stripes {
    count 530; repeat 2; blend 0.3; drift 4;
    connect screen.colors colors;
    connect screen.shares shares;
}
```

### Energy

Measures how fast the input picture is changing, and flags a hard cut. Each new frame (one with a new
timestamp) is compared with the previous new frame: the raw change is the mean absolute difference of all their
stored values (encoded values for a color payload; NaN left out). A re-read of the same frame adds no change
and cannot fire a cut.

- `energy`: a 1 x 1 matrix in 0..1, the raw change times `gain` (clipped), smoothed with a time constant of
  `smoothing`. Between new frames it keeps heading for the last frame's value, so the pull rate does not matter;
  once no new frame has arrived for 0.25 s it heads for 0, so a static or stalled picture decays to 0.
- `cut`: a 1 x 1 boolean, true from the frame whose raw change reached `cut_level` until `cut_hold` has passed.
  A new cut during the hold restarts it. False on the first pull.
- A frame of a different shape counts as a cut and restarts the comparison from the new frame.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `gain` | float, above 0 | `4.0` | Scales the raw change into 0..1. |
| `smoothing` | duration | `500ms` | Time constant of the smoothing of `energy`; `0s` turns it off. |
| `cut_level` | float, 0 to 1 | `0.25` | Raw change per new frame at or above which a scene cut fires. |
| `cut_hold` | duration | `300ms` | How long `cut` stays true. |

```nginx
node Energy motion { gain 4; smoothing 500ms; cut_level 0.25; connect cells; }
```

### Propagate

Turns a change in the input into a wave along the rows. Row `i` of the output is row `i` of the input as it was
a while ago, and the wait grows in a straight line from nothing at row 0 to `spread` at the last row. A change
shows on row 0 at once and reaches the last row `spread` later. With `reverse` the last row is first.

- The input is a matrix with one row per pixel (any number of components) or a color payload; the output has the
  same type and shape. Rows are copied, never blended between two moments.
- Time is the sum of the tick's `dt`, pulls without a frame included, so the delays do not depend on the pull
  rate. Until the history reaches back far enough, a row shows the oldest input held. Each frame it writes is
  stamped with the tick's time, since the rows change while the input holds.
- The history holds about `spread x pull rate + 2` copies of the input (3 s at 40 Hz of 530 x 3 values is about
  0.8 MB). A shape change clears it. A pull with no frame writes nothing.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `spread` | duration | required | The delay of the last row. |
| `reverse` | bool | `false` | When true the delay grows from the last row back to the first. |

```nginx
node Propagate wave { spread 3s; connect stripes input; }
```

### TwinkleEffect

Per-pixel twinkle over a color input.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `seed` | int | `42` | Seed for the per-pixel values. |
| `mode` | `brightness`, `whiteness` | `brightness` | Fade to black or to white. |
| `frequency_hz` | float | `0.3` | Base twinkle frequency in hertz. |
| `attack_ratio` | float | `0.33` | Fraction of the cycle spent rising. |
| `min_speed`, `max_speed` | float | `1.0`, `3.0` | Range of the per-pixel speed multiplier. |

### Crossfade

Fades between `input0` and `input1` when the `selector` changes: false shows `input0`, true shows `input1`.
The blend is done in HSL and the output is HSL.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `seconds` | float | `1.0` | Fade time in seconds. |

```nginx
node Crossfade fade {
    seconds 2;
    connect red input0;
    connect blue input1;
    connect night selector;
}
```

### Example: a screen-reactive string

The four nodes above together, for a picture sent as a 16x9 grid of RGB cells. The picture's main colors
become bands along the string, a sparkle in the most colorful cell brightens with the picture's motion, and
changes travel outward along the string.

```nginx
graph {
    node SacnUniverse capture { universe 1; channels 432; }
    node Reshape cells { components 3; connect capture; }

    # The picture's four main colors and their shares, strongest first.
    node Palette screen { count 4; vividness 1.5; connect cells; }
    node Energy motion { gain 4; connect cells; }

    # Palette into Bands: the colors become bands sized by their shares.
    node Bands stripes {
        count 530; blend 0.3;
        connect screen.colors colors;
        connect screen.shares shares;
    }

    # Energy scales the accent: a still picture dims the sparkle, motion brightens it.
    node Math sparkle_level { operation multiply; connect screen.accent a; connect motion.energy b; }
    # Math writes a plain matrix: Color reads it back as an sRGB color.
    node Color sparkle rgb { connect sparkle_level; }

    # Propagate carries a change in the bands outward over three seconds.
    node Propagate wave { spread 3s; connect stripes input; }
}
```

`wave` is the string's base color; `sparkle` is the accent scaled by `Energy`, as a color, ready to feed a
`TwinkleEffect`, a `Crossfade` or a second string. `motion.cut` is true for a moment at a scene cut, so it can drive a
`Crossfade` selector to flash to the new colors.

## Sinks

Each sink declares a pull rate, `fps`. rasl runs a sink, and the nodes it reads from, at that rate. A node
that no sink reads from never runs. A `SacnUniverse` with its `dmx` input connected is a sink too: see
[SacnUniverse](#sacnuniverse) under Sources.

### ConsoleSink

Prints frames to the log, for testing.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `fps` | frequency | `30hz` | Rate at which it pulls and prints frames. |
| `max_channels` | int | `16` | Most channels to print. |
| `as_bytes` | bool | `true` | Print 0 to 255 instead of 0.0 to 1.0. |
| `include_metadata` | bool | `true` | Include frame metadata in the log line. |
| `label` | string | the node id | Label in the log line. |
| `input_port` | string | `dmx` | Name of the input port. |

### DdpSink

Sends pixels over DDP, for example to WLED.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `target` | string | required | IP address to send to. |
| `fps` | frequency | `20hz` | Pull rate. |
| `max_count` | int | unset | Most elements (pixels) to send. |
| `push_every_packet` | bool | `false` | Set the DDP push flag on every packet, not only the last. |
| `input_port` | string | `input` | Name of the input port. |

```nginx
graph {
    node Waveform hue { shape sawtooth; frequency_hz 0.1; output_channels 150; }
    node Compose hsl {
        ports { hue; saturation; lightness; }
        output_type color:okhsl;
        connect hue hue;
        fill saturation 1;
        fill lightness 0.5;
    }
    node Color rgb rgb { connect hsl; }
    node DdpSink leds {
        target "192.168.1.50";
        fps 30;
        connect rgb;
    }
}
```

### LifxSink

Sets LIFX bulbs over the LAN. Each row of the color input goes to one target when the counts match; a
single row goes to every target; a single target gets the first row. Any other combination drops the
frame.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `target` | string | required | Comma-separated bulb addresses: `ip`, `ip:port`, or `mac@ip:port`. |
| `fps` | frequency | `30hz` | Pull rate. |
| `duration_ms` | float | `0.0` | Fade time per command, in milliseconds (0 to 60000). |
| `rapid` | bool | `false` | Send without asking for acknowledgements. |
| `log_unresolved_interval_s` | float | `5.0` | Seconds between warnings about targets that do not resolve (at least 0.5). |

```nginx
graph {
    node literal warm color:srgb [[1, 0.6, 0.2]];
    node LifxSink bulbs {
        target "192.168.1.60,192.168.1.61";
        fps 10;
        duration_ms 100;
        connect warm;
    }
}
```

### GoveeLight

Sets a Govee light over its LAN API. At start it asks the device for its segments and channel count. Each
frame sends one color per segment; a frame whose row count differs from the segment count is dropped.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `host` | string | required | The device's IPv4 address or host name. |
| `port` | int | `4003` | The device's LAN TCP port. |
| `fps` | frequency | `20hz` | Pull rate. |
| `segment_channels` | `3` or `4` | discovered | Override the channel count: 3 for RGB, 4 for RGBW. |
| `input_port` | string | `light` | Name of the input port. |

```nginx
graph {
    node literal blue color:srgb [[0, 0, 1]];
    node GoveeLight lamp {
        host "192.168.1.70";
        fps 10;
        connect blue;
    }
}
```

### HassBinarySensor

Shows a bool from the graph in Home Assistant as a binary sensor (MQTT discovery), such as whether the TV is
on. `fps` times a second it reads its `state` input (bool, 1 element; a matrix counts as true when any value
is not 0). When the value differs from the one last published it publishes `ON` or `OFF`, retained. Before
its first frame it publishes nothing, so Home Assistant shows the sensor as unknown. On every connect it
publishes its discovery config and then its current value, so a broker outage loses nothing that matters.
It shares its connection, topics and broker settings with [HassLight](#hasslight).

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `fps` | frequency | `10hz` | How often it reads its input. |
| `broker` | string | required | The MQTT broker's host name or IP address. |
| `port` | int, 1 to 65535 | `1883`, or `8883` with `tls` | The broker's TCP port. |
| `tls` | bool | `false` | Connect over TLS, checking the broker's certificate. |
| `tls_ca` | string | unset | A CA certificate file (PEM) to check the broker against; unset uses the system's trusted CAs. Needs `tls`. |
| `username` | string | unset | The user to sign in as; unset signs in anonymously. |
| `password_env` | string | unset | The name of the environment variable that holds the password (never the password itself). Needs `username`; without `tls` the node loads with a warning (`rasl/mqtt-cleartext-password`), as the password would cross the network in the clear. |
| `client_id` | string | `rasl` | The MQTT client id, and the first level of every topic this rasl publishes. Give each rasl on one broker its own. |
| `discovery_prefix` | string | `homeassistant` | Home Assistant's MQTT discovery prefix. |
| `object_id` | string | the node id | The entity's id within this rasl, and its topic level: letters, digits, `_` and `-`. A node whose id is not one (a quoted id) must set it. |
| `name` | string | the node id | The name Home Assistant shows. |

```nginx
node Threshold tv_dark { level 0.05; below_for 30s; connect pixels; }
node HassBinarySensor tv_dark_sensor { broker mqtt.example.lan; name "TV dark"; connect tv_dark.below state; }
```

### Home Assistant over MQTT

`HassLight` and `HassBinarySensor` are entities in Home Assistant through its
[MQTT discovery](https://www.home-assistant.io/integrations/mqtt/#mqtt-discovery). Home Assistant groups them
under one device named after `client_id`. Each entity uses these topics (`<client_id>` and `<object_id>` are
the settings):

| Topic | Retained | What |
|---|---|---|
| `<discovery_prefix>/<light or binary_sensor>/<client_id>/<object_id>/config` | yes | The discovery config, published on every connect. |
| `<client_id>/<object_id>/state` | yes | The entity's state. |
| `<client_id>/<object_id>/set` | no | Home Assistant's commands (lights only). |
| `<client_id>/status` | yes | `online` while rasl is connected, `offline` once it is not (MQTT's last will covers a crash). |

- **One connection per broker.** Nodes with the same broker settings share one connection, so many entities
  cost one client. A live reload that keeps the settings keeps the connection; one that changes them opens a
  new connection and closes the old one. Two nodes with one `client_id` on one broker but other settings
  that differ (a user, TLS) would push each other off, and load with a warning (`rasl/mqtt-client-id`); so
  do two entities with one `object_id` (`rasl/ha-object-id`), which would share topics.
- **The password** never goes in the config file: `password_env` names the environment variable that holds
  it, read when the connection opens. A node whose variable is not set fails to start, with the variable's
  name in the error. Where a password goes (broker, port, TLS, user and variable) is set in the config files
  only: the graph editor refuses an edit that would send one anywhere the config does not already send it
  ([web API, Security](web-api.md#security)).
- **Outages.** The connection is kept up by its own task: the graph never waits for the broker, and a lost
  connection is logged and tried again after 1 s, then 2, 4 ... up to 60 s. The wait starts again at 1 s
  only after a connection has stayed up 10 s, so a broker that accepts and then drops at once is retried
  ever more slowly too. What is published while it is down is dropped; each entity publishes its state
  again when it is back.
- **Message size.** A message larger than 64 KiB on a topic rasl reads is dropped and logged, never parsed:
  commands and states are a few hundred bytes.

### Example: Home Assistant controls the lights and sees the TV

`HassLight` picks the look and dims it before an sACN output; `Threshold` decides whether the TV is showing a
picture, and `HassBinarySensor` reports it.

```nginx
graph {
    # The light Home Assistant shows as "Living Room": on/off, brightness, and two effects.
    node HassLight living_room {
        broker mqtt.example.lan;
        tls true;
        username rasl;
        password_env RASL_MQTT_PASSWORD;
        name "Living Room";
        effects { movie; ambient; }
    }

    # The TV's picture, as two RGB pixels.
    node SacnUniverse capture { universe 1; channels 6; }
    node Reshape pixels { components 3; connect capture; }
    node Color picture rgb { connect pixels; }
    node literal warm color:srgb [[1, 0.6, 0.2], [1, 0.6, 0.2]];

    # The ambient effect picks the look: false shows the picture, true the warm color.
    node Crossfade look {
        seconds 2;
        connect picture input0;
        connect warm input1;
        connect living_room.ambient selector;
    }
    node Color look_rgb rgb { connect look; }
    # brightness is 0 while the light is off, so this blacks the look out.
    node Math dimmed { operation multiply; connect look_rgb a; connect living_room.brightness b; }
    node SacnUniverse lights { universe 2; channels 6; connect dimmed; }

    # The TV counts as off once its picture has been dark for 30 s; the sensor reports it on.
    node Threshold tv_dark { level 0.05; below_for 30s; above_for 2s; connect pixels; }
    node Math tv_on { operation subtract; constant_a 1; connect tv_dark.below b; }
    node HassBinarySensor tv {
        broker mqtt.example.lan;
        tls true;
        username rasl;
        password_env RASL_MQTT_PASSWORD;
        name "TV";
        connect tv_on state;
    }
}
```

Both nodes have the same broker settings, so they share one connection. With more effects, each effect's
output can drive its own `Crossfade` or mask (`Math multiply`) its own look.
