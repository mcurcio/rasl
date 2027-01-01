# Node settings

This page lists the settings of every built-in node type. The [README](../README.md#node-types) lists
the types, with their inputs and outputs, and [Configuration](../README.md#configuration) explains the
config file itself.

The tables come from each node's settings struct (in `crates/rasl-nodes/` or
`crates/rasl-devices/`). "Required" means the config fails to load without it.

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
- **size**: a number with a unit, such as `500MB` or `10GB` (powers of 1000), or `2GiB` (powers of 1024).
- **float**, **int**, **bool**, **string**: plain values. A setting whose name ends in `_ms` or `_s`, and
  `Crossfade`'s `seconds`, takes a plain number in that unit.

### Units

A position, width or share is a fraction 0 to 1: of its range (a position along a table's bins, a window's
width) or of the whole (a share of a picture). Hue is in **turns**, a fraction of the hue wheel that wraps round:
22 degrees is about 0.061 turn, and 0.5 turn is the opposite hue. A width over a table's bins is rounded to
whole bins (half to even): `0.061` over 360 bins is 22 bins. A position given in a literal is best written at a
bin's centre, `(b + 0.5) / bins`, so float32 rounding cannot move it into the next bin: `0.0819` is the centre
of hue bin 29 of 360. How bins, slots and extra rows are laid out is in
[Bins, slots and hue tables](#bins-slots-and-hue-tables). Times and rates have units of their own (above), and
counts and indices are whole numbers.

### Settings every node takes

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `metadata` | map of strings | empty | Key-value metadata attached to the node's frames: `metadata { room den; zone 2; }`, or `metadata "room=den" "zone=2";`. Both forms may be used together; a key given twice is an error. |
| `max_consecutive_errors` | int, 0 or more | the `runtime` block's (10) | Disable this node after this many failed pulls in a row; 0 means never. |

Source nodes (`Waveform`, `SineSource`, `SeededRandom`, `literal`, `cron`, and `HassLight` in the Rust
runtime) also accept `fps`
(a frequency from 0.1 to 1000 Hz, unset by default). Only `SineSource` uses it; the other sources run at
the rate the sinks set.

`ConsoleSink`, `DdpSink` and `GoveeLight` take `input_port`, which renames their input port.
Their defaults are `dmx`, `input` and `light`. The name matters only when a `connect` line names
the port.

### Connecting to a node with more than one input

`connect <source>;` with no port works only when the receiving node has one input, or a default one: `input` on
`Lift` and `TwinkleEffect`, `color` on `LifxSink`. `Waveform` (`phase`,
`speed`), `Math` (`a`, `b`), `Smooth` (`input`, `reset`, `rate`), `HueDistance` (`a`, `b`), `SlotPicker`
(`cover`, `score`, `part`), `SlotSum` (`table`,
`slots`), `HueColor` (`sums`, `slots`), `Shares` (`parts`, `off`), `Comparator` (`input`, `reference`), `Allocate` (`colors`, `shares`), `MatchDistribution` (`rows`, `shares`), `Crossfade`
and `Compose` have more than one, so name the port:
`connect m input;`. `HassEvent` has one input per event type and `Recorder` one per name in `ports`: name it too. Without it the config fails with `No default port`. A node of a graph type reads its first
input by default (`cells` on `Palette`); `HueSlice` has two (`table`, `slots`), so name the port there too.

### What a port takes, and what a node writes

A node does not change a color's model unless that is its job (`Color`, `ColorCorrection`) or a setting asks
for it. It converts what it reads only if its maths needs another model, and it writes the model it worked in,
so a chain of nodes converts as little as it can. A port's input type says which colors it takes:

| Input type | Takes | Example |
|---|---|---|
| a matrix | any matrix, read as raw numbers (colors too, with their model ignored), except at a sink, which converts colors to its device's model and sends a plain matrix raw | `Allocate` `colors`, `SacnUniverse`, `DdpSink` |
| a color | a color of any model; the node converts inside only if its maths needs it | `Accent`, `Bands`, `Crossfade`, `LifxSink`, `GoveeLight` |
| a model, or a union | only those models, such as `rgb`, or `srgb`, `linear`, `oklab`, `oklch` and `rec709_rgb_prime` on `Lift`; any other model is refused when the config loads | `Lift` |

Ports never convert between models: a color of a model the port does not take is refused, and the fix is a
`Color` node before it. A sink is the exception: it converts colors to its device's model on input, so
the `Palette`'s OKLab `colors` feed a `DdpSink` or a `SacnUniverse` directly (both send sRGB). Each source is
converted on its own before the rows are merged, so colors of several models on one sink's port each arrive
right, and a plain matrix beside them is sent raw.

### A matrix into a color port

A port that takes colors of any model also takes a plain matrix of k rows of 3 values, read as sRGB: a
`Reshape`'s RGB triplets, a `Math` result or a `literal matrix` feed `Accent`, `HueHistogram`, `Crossfade` or a
sink's color input with no `Color` node between. A port that takes a union of a few models (`Lift`'s) refuses a
plain matrix, since no one model of the union reads it: put a `Color` node before it. It is one rule for every color port, not a
reading of each node: a more general type is taken where a port needs a more specific one that inherits from it
(a matrix, then a color, then a color of one model), and a port of one model reads the matrix in that model. The
width is checked: a source of a known other width (a 4-wide matrix, a 1-wide waveform, a hue table) is refused
when the config loads, also through a node that passes its input on (`Smooth`, `PadRows`, a graph type's
input), and one whose width is known only at run time is refused on its first frame. Regrouping
flat values into triplets is `Reshape`'s job. Several sources merged into one color port must agree: colors of
one model are handed on in that model, while colors of different models, or a color with a plain matrix, are
refused when the config loads (at a port that passes its type on, too, such as `Smooth`'s). A source whose model
is known only at run time (an output of the generic color type) is refused on its first frame. A port that reads
a matrix as raw numbers and passes nothing on (`Energy`) takes any mix, and a sink converts each source.

### Counts

A moment (a button pressed, a packet received) travels as a **count**: a `counter` that only grows, by one
per moment, wrapping at 65536. A node that reacts to moments reads how far the count moved since its own last
pull, so it sees each moment once however fast or slow it is pulled and however many moments fall between two
of its pulls, and several nodes can read one count. A bool is a **level** instead: true while something holds
(a `cron` schedule, a `Threshold`, a switch).

Each count frame names its **source**: one life of the count, from 0. A count that starts again at 0 (its
owner restarted) comes with a new source, and so does another thing's count. A reader takes nothing from a
reading of a new source, from its own first reading, or from a reading after a pull with no frame: it never
fires on a start, a reload, or a rewiring, and it never counts a restarted count's 0 as a wrap. So a moment
that comes before the reader's first pull of a source (the one pull after the reader starts, restarts or is
rewired) is not counted: it is in that first reading.

| Writes a count | Reads counts |
|---|---|
| `HassButton` `pressed`, `HassScene` `activated`, `SacnUniverse` `count`, `Rises` `out` | `CueStack` `go`, `back`, `halt` |

A count and a level do not mix: a bool into an input that takes a count, or a count into a bool input, is
refused when the config loads. To drive a count input from a level, put a [Rises](#rises) between. A counter
cannot be sliced, nor share an input with another connection.

`CueStack` (the Rust runtime only) moves one cue on per step of its `go` count and one cue back per step of
`back` (three presses between two of its pulls move three cues; without `wrap` it stops at the last or first
cue), and any step of `halt` halts it. `go` while halted resumes without moving, whatever its count. Within one
of its pulls it applies halt, `goto`, back, then go, and the last movement wins, each counted from the cue
before the pull.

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
| `count` | counter | Advances once per data packet accepted, identical data included. Wraps at 65536. Each frame names its source, the receiver's count of this universe, which a reload that keeps the receiver keeps ([Counts](#counts)). |
| `terminated` | bool, 1 element | 1 once the source ends its stream (and no other source is live), 0 again when data arrives. |

It makes no policy of its own: grouping channels into pixels is `Reshape`, joining universes is `connect`
ranges, and what to do when a stream stops is wiring downstream: `count` stops advancing and `terminated`
turns 1. The nodes that detect a `count` that stops are planned (bead rasl-2lg.6).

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
row, clipped to 0..1, times 255 (truncated), cut or padded to `channels` slots. A plain matrix is sent raw;
a color of any model is converted to sRGB on input, each source on its own, so the OKLab `Bands`, `Palette`
and `PaletteString` outputs feed it directly. Nothing is sent before the first frame. Nodes sending on the same `bind` and `send_port` share one socket, under one sACN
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
as a light with on/off, brightness, an effect list and, with `color_modes`, a colour (the JSON schema), and
what Home Assistant sets comes out of its outputs. It needs Home Assistant's MQTT integration and a broker both can reach, which rasl's
environment names (`MQTT_HOST` and the rest); see [Home Assistant over MQTT](#home-assistant-over-mqtt) for
the variables, the topics and the shared connection.

| Output | Type | Meaning |
|---|---|---|
| `on` | bool, 1 element | Whether the light is on. |
| `brightness` | matrix, 1 element, 1 column | The output level, 0 to 1: the level set while on, 0 while off. Multiply a look by it (`Math`) to dim it and black it out when the light is off. |
| `color` | color, 1 element | Only with `color_modes`. The colour set, in the model of the mode Home Assistant last sent it in, unconverted (table below). Its model can change with each command, so feed it to a port that takes a color of any model: a sink converts it to its device's model, a `Color` node to one model. Kept while the light is off; `brightness` blacks it out. |
| one per effect, named as the effect | bool, 1 element | True for the effect selected, false for the others, whether the light is on or off. Each can drive a `Crossfade` selector or mask a `Math`. |

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `effects` | block of names, each with an optional label | none | The effects, in the order Home Assistant lists them: `effects { movie "Movie night"; ambient; }`. Each name is an output, so each must be a port name (a letter or `_`, then letters, digits and `_`), not `on` or `brightness` (nor `color`, with `color_modes`), and not named twice. Home Assistant shows each by its label ([Labels](#labels)). |
| `color_modes` | block of names | none | The colour modes Home Assistant may set, any of `rgb`, `rgbw`, `rgbww`, `hs`, `xy`, `color_temp` and `white`, each once: `color_modes { hs; color_temp; }` is a colour wheel plus white temperature. `white` needs one of `rgb`, `rgbw`, `rgbww`, `hs` or `xy` beside it (Home Assistant refuses it alone or with `color_temp` only). Discovery offers them in this order (`supported_color_modes`), and adds the `color` output. Unset, the light has no colour: its outputs, discovery and state messages are those of a brightness-only light. |
| `min_kelvin`, `max_kelvin` | whole number | 2000, 6535 | The colour temperature range Home Assistant offers, in kelvin (Home Assistant's defaults). Only with `color_temp`; each 1500 to 9000 (what rasl's `hsbk` holds), and min below max. |
| the entity settings | | | `name`, `object_id`, `icon` and the rest: see [Home Assistant over MQTT](#home-assistant-over-mqtt). |

- **Starting.** Started with rasl, the light is on, at full brightness, in the first effect. Otherwise it
  starts as every entity Home Assistant controls does ([Entities Home Assistant
  controls](#entities-home-assistant-controls)): a live reload keeps its state, and a restart takes the
  broker's retained state.
- **Commands.** Turned off, it keeps its brightness, effect and colour for when it comes back. Turned on from
  off without an effect named, it shows the first effect; already on, it keeps its effect. A brightness of 0
  turns it off, as Home Assistant does. An effect is named by its label. A colour sets the colour whether the
  light is on or off (with `"state": "OFF"` it is checked but not taken, as a brightness is). Transitions are
  ignored, and so are colours on a light without `color_modes`. A command it cannot read (an unknown effect, a
  brightness or colour out of range, a colour in a mode the light does not offer, more than one of `color`,
  `color_temp` and `white`, or `white` with `brightness`) changes nothing and is logged as
  [Entities Home Assistant controls](#entities-home-assistant-controls) says.
- **Colours.** Home Assistant sends the colour in the mode its user picked among those offered, and the
  `color` output carries it in that mode's model, with no conversion:

  | Mode | Command | `color` output |
  |---|---|---|
  | `rgb` | `"color": {"r", "g", "b"}`, whole numbers 0 to 255 | `srgb`: each / 255 |
  | `rgbw` | `"color": {"r", "g", "b", "w"}`, whole numbers 0 to 255 | `rgbw`: each / 255 |
  | `rgbww` | `"color": {"r", "g", "b", "c", "w"}`, whole numbers 0 to 255 (`c` cold white, `w` warm white) | `rgbww`: each / 255 |
  | `hs` | `"color": {"h", "s"}`, hue 0 to 360 degrees, saturation 0 to 100 percent | `hsv`: hue / 360 (360 is 0), saturation / 100, value 1 (`brightness` is its own output) |
  | `xy` | `"color": {"x", "y"}`, 0 to 1 | `xyy`: x, y, and Y the largest luminance that chromaticity has inside sRGB, so its brightest sRGB channel is full (as Home Assistant's own xy to RGB is) and converting it keeps its hue and saturation |
  | `color_temp` | `"color_temp"`, whole kelvin, `min_kelvin` to `max_kelvin` | `hsbk` white: hue 0, saturation 0, brightness 1, kelvin on `hsbk`'s 0 to 1 scale (1500 to 9000 K) |
  | `white` | `"white"`, whole number 0 to 255: the brightness (Home Assistant sends it instead of `brightness`; 0 turns the light off) | `srgb` 1, 1, 1: full white in sRGB's own white (D65), so every model it converts to is that white |

  Before any command the colour is white in the first mode listed: 255, 255, 255 (rgbw and rgbww: every white
  0), hue 0 and saturation 0, D65's x 0.3127 and y 0.3290, 6500 K within the range, or white. The state
  message carries `color_mode` and the colour in that mode (`color` or `color_temp`; white has neither, its
  level is `brightness`), as Home Assistant reads them; x and y are echoed as Home Assistant sent them. A
  restored colour in a mode no longer offered, or a temperature outside the range now, becomes that initial
  white, as an effect no longer listed becomes the first.
- **A change of mode cuts.** Each command's colour comes out in its own mode's model (the owner chose that the
  model follows the mode), so when Home Assistant changes mode (the wheel, then the temperature slider) the
  `color` output changes model. A `CueStack` fade or a `Smooth` needs one model on both sides, so it cuts
  (a `Smooth` restarts) across that change instead of fading; a `Crossfade` with it as `input0` flips
  its output's model with the mode, unless `input1`'s model has more than three channels ([Crossfade](#crossfade)). To fade across modes, put a `Color` node first, which gives one
  model whatever arrives.
- **Echo, pushed outputs and outages** as every entity Home Assistant controls
  ([Entities Home Assistant controls](#entities-home-assistant-controls)).

```nginx
node HassLight living_room {
    name "Living Room";
    effects { movie; ambient; }
}
```

A colour light: Home Assistant shows a colour wheel and a white temperature slider, and a LIFX bulb follows
it. The `Color` node puts whichever model arrives (`hsv` from the wheel, `hsbk` from the slider) into `hsbk`, the
one model that carries a white's temperature, and `Math` dims it by multiplying its brightness column alone. So a
white stays the bulb's own white at the slider's temperature. Dimmed in sRGB instead, it would reach the bulb as
the same color at 6600 K: a tint, not a white. (Where nothing dims it, `color` can go straight to the sink.)

```nginx
node HassLight lamp {
    name "Lamp";
    color_modes { hs; color_temp; }
    min_kelvin 2200;
}
node Color lamp_hsbk hsbk { connect lamp.color; }
node Compose lamp_level {
    ports { hue; saturation; brightness; kelvin; }
    fill hue 1;
    fill saturation 1;
    fill kelvin 1;
    connect lamp.brightness brightness;
}
node Math lamp_dimmed { operation multiply; connect lamp_hsbk a; connect lamp_level b; }
node LifxSink bulb { target "192.0.2.10"; connect lamp_dimmed; }
```

### HassButton

A button in Home Assistant (MQTT discovery). Its output `pressed` is the button's press count
([Counts](#counts)): a `counter` that advances once per press, pushed from the node's start (0 before any
press) and after every press. Wire it into an input that takes a count, such as a `CueStack`'s `go`: the
reader moves once per press, however many presses come between two of its pulls and whatever its rate, and
two readers both see every press, except one that comes before a reader's first pull after the reader starts
or is rewired ([Counts](#counts)). A count is not on/off, so `pressed` cannot drive a bool input (refused when
the config loads).

The press count belongs to the button in Home Assistant, not to the node: a reload that restarts the node
keeps it (the new node writes the count the old one had, so the restart is no press, and a press during the
reload counts once). Pointing the node at another entity (`object_id`) is another count, which a reader takes
as no press. A press while rasl is not running is lost. A retained message on its command topic (a replay when
rasl reconnects) never presses, so a restart never presses it; a payload other than `PRESS` is ignored and
logged, every one (unlike a controlled entity's refused commands, which are logged once per run). It has no
state in Home Assistant.

| Output | Type | Meaning |
|---|---|---|
| `pressed` | counter (pushed) | The button's press count: it advances once per press. |

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `device_class` | `identify`, `restart` or `update` | none | Home Assistant's button device class. |
| the entity settings | | | See [Home Assistant over MQTT](#home-assistant-over-mqtt). |

```nginx
graph {
    node literal dark color:srgb [[0, 0, 0]];
    node literal warm color:srgb [[1, 0.6, 0.2]];
    node literal cool color:srgb [[0.4, 0.6, 1]];
    # Each press in Home Assistant moves the show on by one cue.
    node HassButton next_cue { name "Next cue"; icon "mdi:skip-next"; }
    node CueStack show {
        cues { name dark; }
        cues { name warm; fade 2; }
        cues { name cool; fade 2; }
        connect dark cue0;
        connect warm cue1;
        connect cool cue2;
        connect next_cue.pressed go;
    }
    node SacnUniverse lights { universe 2; channels 3; connect show; }
}
```

### HassScene

A scene in Home Assistant (MQTT discovery): `activated` is its activation count, a `counter` that advances
each time Home Assistant activates it, as [HassButton](#hassbutton)'s `pressed` is for presses (the same rules;
its command payload is `ON`). A scene has no device class and no state in Home Assistant.

| Output | Type | Meaning |
|---|---|---|
| `activated` | counter (pushed) | The scene's activation count: it advances once per activation. |

| Setting | Type | Default | Meaning |
|---|---|---|---|
| the entity settings | | | See [Home Assistant over MQTT](#home-assistant-over-mqtt). |

```nginx
graph {
    node literal dark color:srgb [[0, 0, 0]];
    node literal warm color:srgb [[1, 0.6, 0.2]];
    # Activating "Freeze lights" in Home Assistant holds the show where it is.
    node HassScene freeze { name "Freeze lights"; }
    node HassButton next_cue { name "Next cue"; }
    node CueStack show {
        cues { name dark; }
        cues { name warm; fade 30; }
        connect dark cue0;
        connect warm cue1;
        connect next_cue.pressed go;
        connect freeze.activated halt;
    }
    node SacnUniverse lights { universe 2; channels 3; connect show; }
}
```

### MqttIn

A vector of numbers that Home Assistant, or any MQTT client, sets: a JSON array of exactly `size` finite numbers
published on `<client_id>/<object_id>/set` (`rasl/<object_id>/set` with the default client id) comes out of its
`values` output (matrix, 1 x `size`, pushed). It is not a Home Assistant entity, so there is no discovery: an
automation writes it ([Float vectors](#float-vectors-with-home-assistant)). Anything else on that topic (another
length, `null`, a string, a number too large for 32 bits, not an array) is refused and changes nothing; a run of
refused messages is logged once, until one is taken. Before the first message the values are zeros. It shares
the lifecycle of every [entity Home Assistant controls](#entities-home-assistant-controls): it echoes what it
took on `<client_id>/<object_id>/state`, retained, a live reload keeps its values, and a restart takes the
broker's retained state back (one of another length is not taken).

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `size` | whole number, 1 to 1024 | required | How many numbers each message carries: the output's width. |
| `object_id` | string | the node id | Its topic level, as an entity's ([Home Assistant over MQTT](#home-assistant-over-mqtt)). It takes none of the other entity settings. |

```nginx
graph {
    # Home Assistant sets three numbers: a level and two weights.
    node MqttIn mix { size 3; }
    node Reshape weights { components 1; connect mix; }
    node SacnUniverse dimmers { universe 3; channels 3; connect weights; }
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

Converts its input to a color model, given on the node's line. A color of another model is converted; a plain
matrix is labelled with the model as it is (raw sACN levels tagged `rec709_rgb_prime`, say). Device levels
(`ColorCorrection`'s output) are refused when the config loads: they are no color in any model.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `model` | `oklch`, `oklab`, `okhsl`, `okhsv`, `hsbk`, `srgb`, `rgbw`, `rgb`, `hsl`, `linear`, `rec709`, `rec709_rgb_prime`, `hsv`, `xyy`, `rgbww` | required | Output color model. |

```nginx
node Color rgb rgb { connect hsl; }
```

### ColorCorrection

Gamma, saturation, brightness, and per-channel scale and offset. It takes colors of any model (converted to
linear RGB on input) and writes device levels (`levels`): a k x 3 matrix with no color model, at every `gamma`,
including 1. Encoding for the LED driver is this node's purpose, so it does convert its output. Its output is
meant for `SacnUniverse` and `DdpSink`, sinks that send a matrix's levels as they are. Device levels are no
color, so every color port (`LifxSink`, `GoveeLight`, `Lift`) and the `Color` node refuse them when the config
loads: a color port would read them as sRGB and apply the gamma twice, and `Color` would label them with its
model. A node that takes any matrix (`Math`, `Smooth`) takes them. A one-column matrix is refused when the
config loads.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `gamma` | float | `2.2` | Output gamma curve. |
| `saturation` | float | `1.0` | Saturation multiplier. |
| `brightness` | float | `1.0` | Brightness multiplier. |
| `r_scale`, `g_scale`, `b_scale` | float | `1.0` | Per-channel scale. |
| `r_offset`, `g_offset`, `b_offset` | float | `0.0` | Per-channel offset. |

### Bins, slots and hue tables

A **binned table** is an R x C matrix whose first rows are **bins** over positions 0 to 1 (with `bins` bins,
bin i covers positions i / bins to (i + 1) / bins) and whose last `extras` rows are **extra rows**: rows that
are picked or summed one by one, never as part of a window (like a histogram's underflow and overflow bins). A
binning is **circular** when position 1 wraps to 0, as an angle does, or linear when the ends stop. The bin count
is never a setting: it is the table's rows less `extras`. `SlotPicker` and `SlotSum` take any binned table; a
hue table is one.

**Slots** are what `SlotPicker` decides and `SlotSum` counts: k x 3, one row per slot, plain numbers
(`rasl.signal.bins.SlotCol`). A slot is a window of bins (a range), one extra row, or nothing:

| Column | Index | Meaning |
|---|---|---|
| `kind` | 0 | 0 empty, 1 range (a window of bins; on a hue table, a slice of the hue wheel), 2 extra row |
| `centre` | 1 | a range: its centre bin's centre as a fraction of the range, (bin + 0.5) / bins, 0 to under 1 (turns on a hue table); an extra row: its index, 0 for the first row after the bins; NaN when empty |
| `width` | 2 | a range: its width, a whole number of bins over all the bins (over 0 and up to 1; turns on a hue table); NaN for any other kind |

`SlotPicker` writes a range as `[1, (bin + 0.5) / bins, span / bins]`, an extra row e as `[2, e, NaN]` and an
empty row as `[0, NaN, NaN]`. A range's window is `round(width x bins)` bins (half to even) centred on the bin
its centre falls in; on a linear binning a window over an end is cut there. A row that is not one of these (a
centre outside 0 to 1, a width over 1 or under one bin, an extra row the table does not have, a NaN) counts
nothing: an old slots row in degrees, such as `[1, 29, 40]`, gives a black color and share 0.

A **hue table** is the binned table `HueHistogram` makes of a picture (`HueSmooth`, `HueStats`, `HueDistance`
and the `HueSlots` and `HueSlice` graph types read it). It is a matrix of its own type, 362 x 7: 360 bins round
the hue wheel in turns (circular), then two extra rows:

| Rows | Cells counted |
|---|---|
| 0 to 359 | the colored cells, one bin per 1/360 turn of OKLCH hue (bin i: hues i/360 to (i + 1)/360 turn) |
| 360 | the lit neutral cells (grey, white, a faint tint): extra row 0 |
| 361 | the dark cells: extra row 1 |

| Column | Index | Each a sum over the row's cells, divided by all the cells |
|---|---|---|
| `n` | 0 | the cells: the row's part of the picture (the column sums to 1) |
| `peak` | 1 | the largest sRGB channel |
| `L`, `a`, `b` | 2, 3, 4 | OKLab lightness, a and b |
| `chroma` | 5 | OKLCH chroma |
| `satw` | 6 | chroma times saturation: chroma x (chroma / L), 0 for a cell with L = 0 |

The names are `rasl.color.hue_table.Col`. Because every column is a sum divided by all the cells, any
weighted average of hue tables is the table of the pooled pictures: smoothing a table over time stays exact,
and the `n` column still sums to 1. A table port takes a hue table, or a plain 362 x 7 matrix that is checked
on each frame (a frame whose `n` column does not sum to 1 fails the reading node on that frame). Each table
port's description (`--describe`, the editor) names the rows and columns it reads.

On a hue table a slot is a hue slot `[1, (bin + 0.5) / 360, bins / 360]` or the neutral slot `[2, 0, NaN]`. A
`literal` of the slots layout is a fixed hue meter: `[[1, 0.0819, 0.111], [1, 0.3958, 0.111], [1, 0.7347,
0.111]]` (bin centres, 40 bins wide) counts the red, green and blue parts of a picture. A literal holds no NaN,
so write an extra row's unused width as any number: `[2, 0, 0]` counts the neutral cells.

### HueHistogram

Sums a picture sent as a few hundred cells (for example a TV picture as a 16x9 grid) by hue into a
[hue table](#bins-slots-and-hue-tables).

Each cell is dark, neutral or colored. Dark: largest sRGB channel under 0.11 (code 28 of 255), the same limit
for every hue (deep blue 0, 0, 0.35 is as lit as grey 0.35), which takes in the black of limited-range video
(code 16 of 255) and its noise. Neutral: lit, with OKLCH chroma under `min_saturation` times its lightness
(grey, white, snow, a faint tint), so its light at full brightness would be near white. Colored: the rest, in
the bin of its hue in turns.

The input is a color payload of any model, or a plain N x 3 matrix taken as sRGB
([a matrix into a color port](#a-matrix-into-a-color-port); clipped to 0..1, NaN read as 0). A new picture is
one with a new timestamp. `out` is written on every pull once a picture has come, stamped with that picture's
timestamp, so a re-read is not new to the nodes after it; nothing before. A config reload takes a new
`min_saturation` from the next picture on.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `min_saturation` | float, 0.02 to 0.5 | `0.07` | OKLCH chroma over lightness under which a lit cell is neutral. Snow and white measure about 0.02 to 0.04, noise just above the dark limit up to about 0.07, a pale sky (sRGB 0.75, 0.75, 1) 0.11, skin about 0.09. The floor of 0.02 sits above 8-bit noise on a grey (up to 0.015), which would otherwise make colored slots out of a grey picture. Beside an `Accent`, set both from one graph-type `param` (as `Palette` does), so the two agree on what has color. |

```nginx
node HueHistogram table { connect cells; }
```

### HueStats

A hue table's readings, one output port each: wire the ones you need, and the others cost nothing. Each is
1 x 1 unless said otherwise, and each is clipped only to its own range:

- `brightness` (0..1): the lit cells' mean largest sRGB channel; 0 when none is lit. It undoes the lift to
  full brightness: give it to `Lift`'s `level` and the colors show the screen's level (full red gives 1,
  grey 0.5 gives 0.5).
- `dark` (0..1): the part of the picture that is dark.
- `neutral` (0..1): the part that is lit and neutral.
- `coloured` (0..1): the part that is colored, so `dark + neutral + coloured` is 1.
- `dark_depth` (0..0.11): how deep the dark part is, the dark cells' mean largest sRGB channel (limited-range
  video black reads 0.063); 0 when no cell is dark.
- `saturation` (0 or more, no upper limit): the colored cells' chroma-weighted mean of chroma over lightness;
  0 when no cell is colored.
- `hues` (360 x 1, each 0..1): row i is the colored chroma's share at hues i/360 to (i + 1)/360 turn (one
  bin), scaled to sum to the colored part, so `sum(hues)` is `coloured`.

Every output is written on every pull once a table has come, stamped with the table's timestamp. No settings
of its own.

```nginx
node HueStats stats { connect table; }
```

### HueColor

Turns k summed hue-table rows into k OKLab colors, each by its slot's kind: what makes `HueSlice`'s colors.
`sums` is k x 7, each slot's hue-table rows summed (`SlotSum` over a hue table); `slots` are the same k slots, of
which only `kind` is read ([slots layout](#bins-slots-and-hue-tables)).

- A range slot (kind 1) keeps its saturation: lightness = summed `L` / summed `n`, chroma over lightness =
  summed `satw` / summed `chroma`, hue = the hue of the summed a and b. So a wide slot of two hues keeps their
  vividness, and is always a hue the picture has.
- An extra-row slot (kind 2) is the mean color, summed (`L`, `a`, `b`) / summed `n`: white or a pale tint for
  the neutral row.
- An empty slot, and one that counts no cell (summed `n` of 1e-9 or less), is black.

`out` (k x 3 OKLab) is written on every pull once both inputs have a frame, stamped with the newer of their
timestamps. Sums of another width than 7 are refused when the config loads, and so are sums and slots of
different row counts (on the `slots` connection). Its inputs are `sums` and `slots`, so name the port. No
settings.

```nginx
node SlotSum sums { extras 2; connect table table; connect meter slots; }
node HueColor colors { connect sums sums; connect meter slots; }
```

### HueDistance

How far apart two hue tables are, `a` and `b`. `out` is 1 x 1, 0 or more: the hue earth mover's distance in
turns over half a turn times the smaller colored part, plus half the change in the dark, neutral and colored parts, plus
the change in lit brightness times the smaller lit part. It is symmetric: swapping `a` and `b` gives the same
value. A cell whose hue jitters across a bin's edge costs about one bin (1/360 turn), not a whole row, and a cell crossing into the dark
costs its share, not a change of the whole picture's brightness, so for a still picture against its smoothed
self it sees only capture noise, and it does not grow with the frame rate or the cell count.

`out` is written on every pull once `a` has a frame, stamped with the newer of `a`'s and `b`'s timestamps. It
is 0 while `b` has no frame: a warm-up, since a feedback loop's `b` (as in `HueSmooth`) has none on its first
tick. Its inputs are `a` and `b`, so name the port. No settings.

```nginx
node HueDistance change { connect table a; connect held b; }
```

### Lift

Scales each color to a given brightness: the same color, lit to a level. Brightness is the largest sRGB channel
(as `Palette`'s `brightness` measures it), and the scaling is done in linear light, in the color's own model,
with no clip above 1. A color inside the sRGB gamut keeps its OKLCH hue and chroma over lightness exactly, and
an out-of-gamut color keeps its hue and its negative channels, scaled. A black row, or one holding NaN, stays
black. A color lifted to full brightness and then lifted to its old brightness is the color it was.

Inputs: `input` (the default port, so a bare `connect x;` feeds it) takes colors of `srgb`, `linear`,
`rec709_rgb_prime`, `oklab` or `oklch`, the models whose light scales exactly in their own space. The output is
in the same model, stamped with the input's timestamp; Lift never converts. Another model, or a plain matrix, is
refused when the config loads: put a `Color` node before it. `level` (1 x 1, 0 to 1) is the largest sRGB channel
each color is scaled to; with nothing connected it is 1 (full brightness). It replaces a `Math` multiply, which
scaled encoded values and so changed the color. No settings.

```nginx
node Lift full { connect slice.colors; }                                    # full brightness
node Lift dim { connect slice.colors input; connect screen.brightness level; }  # at the picture's brightness
```

### Accent

The most colorful colored cell of a picture (the cell of highest OKLCH chroma), as 1 x 3 OKLab: one of the
picture's own rows, not clipped, so the accent of an OKLab picture is exactly that cell. Black when no cell is
colored. A cell is colored by the test `HueHistogram` sorts cells by (not dark, chroma at least `min_saturation`
times its lightness), so with the same `min_saturation` the accent is black exactly when the picture's table has
no colored part: an all-grey or all-dark picture never gets a made-up grey accent. It reads the newest picture,
not smoothed, and takes its input as `HueHistogram` does; an OKLab picture is read as it is, without the clip to
the sRGB gamut that an sRGB picture gets, so an out-of-gamut cell is binned by its own hue. Written on every
pull once a picture has come, stamped with that picture's timestamp. A config reload takes a new
`min_saturation` from the next picture on.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `min_saturation` | float, 0.02 to 0.5 | `0.07` | OKLCH chroma over lightness under which a lit cell is neutral, and never the accent. Beside a `HueHistogram`, set both from one graph-type `param`, as `Palette` does. |

```nginx
node Accent sparkle { connect cells; }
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

Colors: the output is in the model of the first of `a` and `b` that is a color, so OKLab times a number is
OKLab, and a color of another model on the other input is converted to that model on input. Plain rows are
numbers. Operations work value by value, except `lerp`, which steps a hue column the short way round the
wheel. `clamp` keeps the result in the model's own range (a hue wraps, OKLab `a` and `b` keep their negative
values), and 0 to 1 for plain rows. A color beside plain rows on one input is refused when the config loads. A
bool or a hue table never sets the type.

A config reload takes every setting in place (Math holds no state).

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
`components` columns, except that an input already `components` wide keeps its type (a k x 3 OKLab matrix
reshaped to 3 stays OKLab, a mask stays a plain matrix).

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

### SelectColumns

Takes chosen columns of every row, in the order given (numpy `take(axis=1)`): `out` is R x len(`columns`), a
plain matrix. The input's type is dropped, because the columns are a new layout: a hue table's `n` column is a
plain 362 x 1 matrix. A column may be taken more than once. Each index is checked against the input's width
when the config loads where that width is known (a column past it fails on the `connect` line), else on each
frame. Written on every pull once the input has a frame, stamped with its timestamp. Changing a setting
restarts the node.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `columns` | list of ints, each 0 or more, at least one | required | Column indices to take, in output order (0 is the first). |

```nginx
node SelectColumns n { columns [0]; connect table; }   # a hue table's n column
```

### PadRows

Appends `rows` rows filled with `value` after the input's last row (numpy `pad(mode="constant")`): `out` is
(R + `rows`) x C. It keeps the input's type and width where that type takes the padded data, else the nearest
more general type that does: OKLab stays OKLab, where 0 is black; a hue table becomes a plain matrix (its `n`
column would no longer sum to 1). The row count is known when the config loads, so a `Lift` or an `Allocate`
after it is sized there. Written on every pull once the input has a frame, stamped with its timestamp. Changing
a setting restarts the node.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `rows` | int, 1 to 4096 | `1` | Rows appended. |
| `value` | float, a number | `0.0` | The value of every appended entry. |

```nginx
node PadRows colors { rows 1; connect color; }   # an off row, black
```

### SlotPicker

Picks a binned table's `count` main parts (slots), each keeping its row: the decision, not the sums. Generic: a
hue table is one binned table (the [`HueSlots`](#hueslots) graph type wires it), a brightness histogram another
(`circular false`). `cover` and `score` are R x 1 on the same rows: the first R - `extras` are bins over
positions 0 to 1, the rest extra rows ([slots layout](#bins-slots-and-hue-tables)). Negative values count as 0.

- **Windows.** A range slot is a window `width` wide (a fraction of the range, turns for hue), rounded to whole
  bins (half to even). Each window's cover and score are the sums over its bins. The first window goes where it
  holds the highest score, the next where it holds the most at least `width` from the first, and so on; among
  windows of equal score, the one whose score sits nearest its centre wins. On a linear binning
  (`circular false`) only windows that fit inside the bins are windows, and bins are `|a - b|` apart; on a
  circular one, windows wrap.
- **Extra rows.** Each extra row competes alone, with its own cover and score, never inside a window.
- **Coverage and stickiness.** A slot needs `min_coverage` of cover. A slot already shown has an edge of
  `stickiness`: its score counts that many times over, it stays down to `min_coverage / stickiness`, and its
  window stays put until one within `width` of it scores `stickiness` times higher. When nothing reaches
  `min_coverage`, the best one is taken anyway; when the cover sums to 0.000001 or less, every slot is empty.
- **Part.** `part` (optional, 1 x 1) is the part of the whole the rows stand for, when it is measured
  elsewhere: a hue table's lit part, where `cover` leaves the dark row out. Connected, it is what is held to
  0.000001 in place of the cover's sum. Either way a window or extra row needs cover over 0.000000001.
- **Rows.** A slot keeps its row while it lasts, whatever its rank. A new window takes the row a window freed
  in the same decision nearest to it; a new extra row the row that held the same extra row, else one another
  extra row freed; failing those, the lowest free row.

`slots` is `count` x 3 in the [slots layout](#bins-slots-and-hue-tables): a window as its centre bin's centre and
its width, as fractions of the range; an extra row as its index. Decisions move once per new set of input
timestamps; `slots` is written on every pull once every connected input has come (`part` only when connected),
stamped with the newest timestamp of the inputs it was decided on; nothing before. The rows of `cover` must be known when the config loads and leave a bin,
`width` must round to at least one of those bins (the default 0.061 needs 9 bins or more; on a coarser table set
a wider `width`), and `score` must have the same rows: otherwise the load fails on that connection. A decision
that fails while running (rows the load could not check) writes nothing, and the same inputs are tried again on
every pull. Its inputs are `cover`, `score` and `part`, so name the port; `part`, when connected, has one row.

A config reload takes `width`, `min_coverage` and `stickiness` in place, from the next decision on, keeping the
slots. One that changes `count`, `extras` or `circular` restarts the node (a new one is built with them, and
decides afresh). One whose `width` is under one bin of the table is refused whole (the node keeps its old
settings and logs the error).

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `count` | int, 1 to 64 | `4` | How many slots: the rows of `slots`. |
| `extras` | int, 0 or more | `0` | Rows after the bins that are extra rows (each competes alone). |
| `circular` | bool | `true` | Whether position 1 wraps to 0 (an angle, such as hue in turns), or the ends stop. |
| `width` | float, over 0 up to 1 | `0.061` (22/360) | Each window's width, a fraction of the range, rounded to whole bins; it must come to at least one bin of `cover`'s (checked at load). |
| `min_coverage` | float, 0 to 1 | `0.03` | Least cover a slot needs to be taken. |
| `stickiness` | float, 1 to 3 | `1.2` | The edge a slot already shown has over a newcomer, a nearby better window and the coverage limit: 1 follows at once (and flickers on noise), higher holds slots longer. |

```nginx
node literal level matrix [[0.0], [0.1], [0.3], [0.1], [0.0], [0.0], [0.4], [0.1]];
node SlotPicker bright { count 2; circular false; width 0.25; connect level cover; connect level score; }
```

### SlotSum

Sums a binned table's rows over k [slots](#bins-slots-and-hue-tables), column by column (a segment sum). `table` is
R x C: its first R - `extras` rows are bins over positions 0 to 1 (wrapping when `circular`), the rest extra
rows. `slots` is k x 3. `sums` is k x C: row j is the sum of the table rows slot j names (its window of bins,
or its one extra row), zeros for an empty or malformed slot. Slots may overlap: a row in two slots counts in
both. A range slot's window is `round(width x bins)` bins centred on the bin its centre falls in; a linear
window over an end is cut there. A hue table is one such table, with `extras 2` (the neutral and dark rows) and
`circular true`.

A table that leaves no bin (rows - `extras` under 1) is refused when the config loads, on the `table`
connection; slots of another width than 3 too. `sums` has the slots' row count and the table's width, known
when the config loads. Written on every pull once both inputs have a frame, stamped with the newer of their
timestamps. Its inputs are `table` and `slots`, so name the port. Changing a setting restarts the node.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `extras` | int, 0 or more | `0` | Rows after the bins that are extra rows (summed one by one). |
| `circular` | bool | `true` | Whether position 1 wraps to 0 (an angle, such as hue in turns), or the ends stop. |

```nginx
node literal meter matrix [[1, 0.0819, 0.111], [1, 0.3958, 0.111], [1, 0.7347, 0.111]];
node SlotSum sums { extras 2; connect table table; connect meter slots; }
```

### Shares

Turns k parts of a whole and its off part into k + 1 shares that sum to 1, the off row last: proportional shares
with a residual class. `parts` is k x 1 (each 0 or more), `off` 1 x 1 (0 to 1). `uncounted` (1 x 1, 0 to 1) is
the part no part counts: 1 - `off` - the parts' sum, clipped to 0 to 1. With `rest spread` the parts are scaled
to fill 1 - `off` and the off row is `off`; with `rest "off"` (or when the parts sum to 1e-9 or less) the parts
stay and the off row is `off` plus `uncounted`. Then the shares are clipped at 0 and divided by their sum, so
they sum to 1 even when a part also counts the off part. A picture 90% black and 10% one hue gives that hue 0.1
and the off row 0.9 either way.

Both outputs are written on every pull once both inputs have a frame, stamped with the newer of their
timestamps. `shares` has one row more than `parts`, known when the config loads. Its inputs are `parts` and
`off`, so name the port. Changing a setting restarts the node.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `rest` | `spread`, `"off"` | `spread` | The part no part counts: shared among the parts in proportion (`spread`), or given to the off row (`"off"`). Write `off` in quotes: bare, it reads as the boolean false. |

```nginx
node Shares shares { connect parts parts; connect n[361~362] off; }   # a hue table's dark part is off
```

### RandomMap

Scatters the input's rows over the output at random, the same way on every frame: the mapping is drawn once,
on the first frame, and kept. With at most as many output rows as input rows (the default is as many), it is a
shuffle, a permutation without replacement, so each input row lands on at most one output row (exactly one
when the counts match) and a `Bands` output fed through it keeps its proportions exactly, at random places
along the string (`Allocate` does that and keeps each light's color as the shares change). Only with more output rows than input rows is it drawn with replacement (some rows then
appear more often than others). The output keeps the input's payload type.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `channel_count` | int | input count | Number of output channels. |
| `seed` | int | unset | Seed for a repeatable mapping. |

### Smooth

Smoothing and slew limiting over time. Its inputs are `input`, `reset` and `rate`, so name the port when you
connect it. The output keeps the input's payload type (a color stays a color in its own model, a hue table a hue table).
Hue columns (HSL, OkHSL, OkHSV and HSBK column 0, OKLCH column 2) fade the short way round the wheel, so hues
0.95 and 0.05 meet at 0 instead of crossing the whole wheel. A frame of another model restarts the smoothing.

- `reset`: a boolean or mask that clears the smoothing, all of it or the values it marks, so the next frame
  passes through unchanged.
- `rate`: an extra follow rate, per second, added to `1 / smooth_period`: one value for all, or one per value
  (NaN and negative values read as 0). It is a feedback port: it reads the frame its source wrote by the end of
  the previous tick, so a node fed from this Smooth's own output can drive it without the loop being an error
  (the shipped `HueSmooth` does). With one value for all, every value moves by the same share, so a weighted
  average of past inputs stays one.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `smooth_period` | duration | `50ms` | Response time; `0ms` turns smoothing off. |
| `slew_period` | duration | `0s` | Shortest time a full-scale change (0 to 1) may take; smaller changes take proportionally less. `0ms` turns it off. |
| `bypass_epsilon` | float | `0.0` | Reuse the previous output when the change is below this. |
| `steps` | `tick`, `frame` | `tick` | When the output moves: `tick` on every pull, by the tick's time; `frame` only when the input frame is new (a new timestamp), by the tick time since the last new one, so the output holds still between frames and moves the same whatever the pull rate. With `frame`, the source must stamp each new frame with its own time: one that writes the same timestamp again leaves the output held. |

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

### Comparator

Compares its input with a reference, value by value, and says whether the two match: to recognise a known
picture, such as the test pattern a video source sends when it has no signal.

| Port | Type | Meaning |
|---|---|---|
| `input` (input) | matrix, R x C | The matrix to compare. |
| `reference` (input) | matrix, R x C | What it is compared with: a `literal`, or any other output. |
| `matches` (output) | bool, 1 element | Whether every value is within `tolerance` of the reference's. |
| `difference` (output) | matrix, 1 x 1, 0 or more | The largest difference of any one value. |

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `tolerance` | float, 0 or more | `0` | The largest difference any one value may have for `matches` to be true. `0` is an exact match. |

- `reference` must have the input's shape: another number of rows or columns is refused when the config loads.
  To compare every row with one color, repeat it: `connect one_color reference { repeat 144; }`.
- The numbers are compared as they are. Colors are not converted: two colors of different models are an error
  on each frame, fixed by a `Color` node before one of them. A hue is a plain number here, so 0.99 and 0.01 are
  far apart.
- A NaN never matches, and neither does a matrix with no values: the difference is then infinite.
- It writes once both inputs have a frame. Both outputs carry the input's timestamp, so when the source stops,
  a node after this one sees no new frames, however often the reference is written. A reference that changes
  while the input stands still changes the outputs, but not their timestamp.

`matches` answers for this tick alone. For a signal that must hold for a while before it counts, feed
`difference` to a [Threshold](#threshold), whose `level` is then the tolerance. The `Threshold` also counts a
source that stops as a match, which suits a source that shows its pattern for a while and then goes quiet:

```nginx
graph {
    node SacnUniverse capture { universe 1; channels 6; }
    node Reshape cells { components 3; connect capture; }
    node literal no_signal matrix [[1, 0.94, 0], [0, 0.9, 1]];    # the source's test pattern, cell by cell
    node Comparator pattern { connect cells input; connect no_signal reference; }
    # True a second after the pattern appears, or after the source stops
    node Threshold tv_off { level 0.05; below_for 1s; above_for 2s; connect pattern.difference; }
    node ConsoleSink show { fps 1; connect tv_off; }
}
```

If the source sends something else between its pattern and stopping (a moment of black), keep `above_for`
longer than `below_for` plus that moment, or the output turns false in between.

### Rises

Counts the off-to-on changes of a bool: its output `out` is a `counter` ([Counts](#counts)) that advances by
one at each pull whose `input` is on after a pull where it was off. It turns a level (a `cron` schedule, a
`Threshold`, a switch) into a count, for an input that takes one, such as a `CueStack`'s `go`, `back` or
`halt`; a bool wired straight into those is refused when the config loads.

- Its first frame never counts, so a start or a reload never fires; a pull with no input frame changes
  nothing.
- It samples: an off and on again between two of its pulls is not seen. A source that counts its own moments
  (a [HassButton](#hassbutton)) is exact; prefer it.
- Each start begins its count at 0 as a new count, so a reader takes nothing from its restart.

| Port | Type | Meaning |
|---|---|---|
| `input` | bool, 1 element | The level. |
| `out` (output) | counter | The count of its off-to-on changes. |

It has only the settings every node takes.

```nginx
graph {
    node literal dark color:srgb [[0, 0, 0]];
    node literal warm color:srgb [[1, 0.6, 0.2]];
    # At 22:00 the show moves on by one cue.
    node cron night 0 22;
    node Rises nightfall { connect night; }
    node CueStack show {
        cues { name dark; }
        cues { name warm; fade 30; }
        connect dark cue0;
        connect warm cue1;
        connect nightfall go;
    }
    node SacnUniverse lights { universe 2; channels 3; connect show; }
}
```

### Bands

Lays `colors` along a string as bands as wide as their `shares`. `colors` is k colors (a color payload, or a
plain matrix taken as sRGB) and `shares` is k numbers (k x 1); only their ratio matters, so 3:1 gives a band of
three quarters of the string and one of a quarter. The output is `count` rows of OKLab, the model the bands
are mixed in; a sink converts it to its device's model on input (`DdpSink` and `SacnUniverse` to sRGB). The bands follow the input order from the first light to the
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
  OKLab on every pull.
- `count` is fixed when the graph is built: a reload that changes it restarts the node with the new count. A color that is not a number reads as black.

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

### Allocate

Shares `count` lights out among the rows of `colors` by their `shares`, each light keeping its row: a `Palette`'s
`colors` and `shares` become a string whose colors sit at random places, each taking as many lights as its share.
`colors` is k rows of any type and width (colors of any model, RGBW, OKLab, single numbers), handed on as they
are: Allocate only picks rows, it never converts or regroups them. `shares` is k numbers (k x 1); a row gets its
share divided by their sum. A black row (Palette's off row) turns its lights off.

- **Sticky lights.** Each light belongs to one row and keeps it. When a row's share shrinks, only as many of
  its lights as the new count requires leave it, picked at random, and go to the rows that grew. So the
  number of lights that change per frame is the least the change of shares allows, and a row that comes or
  goes leaves the others' lights alone. When a row's color changes but its share does not, its lights just
  take the new color.
- **Rounding.** Each row gets its share x `count` rounded down or up, so it is always within one light of it,
  and the counts add up to `count`. A row keeps its count while that is still its quota rounded either way;
  only as many rows as the sum needs move by one (largest remainder up, furthest over down). So a share that
  hovers between two counts moves no light.
- **Startup.** On the first frame every light is free and is placed at random. The random picks come from one
  generator seeded with `seed` when the node is built (unset: a new draw each start). A config reload keeps
  the assignment, unless it changes `count` or `seed`: that restarts the node, which draws the lights again.
- Shares that are negative or not numbers count as 0, and a row holding a value that is not a finite number
  reads as 0 (black for a color). If the inputs differ in length the extra rows of the longer one are ignored,
  and the lights of a row that is gone are shared out again. With every share 0 every light is 0. With no frame
  on an input it writes nothing; otherwise `count` rows of `colors`' type and width on every pull, stamped with
  the newer of its inputs' timestamps (so a re-read is not a new frame to the nodes after it).

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `count` | int, 1 or more | required | Number of lights in the output. |
| `seed` | int | unset | Seed for the random picks, for the same draw on every start. |

```nginx
node Allocate lights { count 300; seed 7; connect screen.colors colors; connect screen.shares shares; }
```

### MatchDistribution

Gives `count` rows that are spread as the input rows are: a picture's cells become a string of lights that holds
the picture's own mix of colors and brightness, in the same proportions, wherever the cells were in the picture.
Where `Allocate` repeats a few rows, here every row has a value of its own. `rows` is n rows of any type and width,
and `shares` is n numbers (n x 1): how much each row counts, so a share of 0 leaves a row out.

- **It moves the least it can.** Every output row is a point that keeps moving from where it was. Each pull turns a
  set of axes at random (as many as the rows are wide), sorts the points and the input rows along each axis, and
  moves each point toward the input row of its rank (sliced optimal transport). So a picture that pans, or whose
  parts change places, moves nothing: only a change in the mix does. On a still picture the lights come to rest, except that one or two
  of some hundreds, whose place in the order lies between two distant colors, can drift between them.
- **Follow speed.** `smooth_period` is the time constant of that move and depends on time, not on the pull rate. On
  the way from one picture to the next a point passes through values between them, as any fade does. It never
  leaves the range, column by column, of the input rows and its last place.
- **Values are positions.** A distance between two rows must mean how different they are, so for colors use OKLab
  (`node Color lab { model oklab; connect cells; }`). A color whose model has a hue angle (oklch, hsl, hsv, okhsl,
  okhsv, hsbk) is refused when the config loads.
- **Startup.** The first frame places the points on the input rows outright, each row taking its share of them, in
  random order along the output. The draws come from one generator seeded with `seed` when the node is built. A
  config reload keeps the points, unless it changes `count` or `seed`: that restarts the node. Rows of another
  width or color model place the points again.
- **Cost.** Each pull sorts both sets along four sets of axes: about half a millisecond for 1296 rows and 530 lights,
  3 wide. It grows with the square of the width, so keep rows a few values wide.
- Shares that are negative or not numbers count as 0, and so does a row with a value that is not finite. If the
  inputs differ in length the extra rows of the longer one are ignored. While no row counts the points stay where
  they are (0 before any row has counted): to fade out on a black picture, multiply the output.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `count` | int, 1 or more | required | Number of rows in the output. |
| `smooth_period` | duration | `70ms` | Time constant of the move; `0ms` follows at once, and is less still on a still picture. |
| `seed` | int | unset | Seed for the random draws, for the same draw on every start. |

```nginx
node MatchDistribution lights { count 300; seed 7; connect lab rows; connect weights shares; }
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

Per-pixel twinkle over a color input. It writes the model it computes in. `brightness` mode scales each
color's light by the envelope in the color's own model where light scales there (`srgb`, `linear`,
`rec709_rgb_prime`, `oklab`, `oklch`) and writes that model, so the hue is kept; any other model, or a plain
k x 3 matrix (read as rgb), is converted to rgb on input and written as rgb. The largest sRGB channel follows the
envelope. `whiteness` mode converts to OkHSL and writes OkHSL.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `seed` | int | `42` | Seed for the per-pixel values. |
| `mode` | `brightness`, `whiteness` | `brightness` | Fade to black or to white. |
| `frequency_hz` | float | `0.3` | Base twinkle frequency in hertz. |
| `attack_ratio` | float | `0.33` | Fraction of the cycle spent rising. |
| `min_speed`, `max_speed` | float | `1.0`, `3.0` | Range of the per-pixel speed multiplier. |

### Crossfade

Fades between `input0` and `input1` when the `selector` changes: false shows `input0`, true shows `input1`.
The inputs take colors of any model, or a plain k x 3 matrix as sRGB
([a matrix into a color port](#a-matrix-into-a-color-port)). The blend is done in one model and the output is in that model: the other input is converted to it on
arrival, and nothing is converted on the way out. The model follows from what is connected, not from the selector, so a fade never changes it:

| `input0` and `input1` | Output |
|---|---|
| the same model | that model |
| one has channels beyond a color's three (`hsbk`'s kelvin, `rgbw`'s and `rgbww`'s whites), the other has not | the one with more, whichever input it is |
| two models of three channels (`rgb`, `hsv`, `oklab`) | `input0`'s; colors outside sRGB, which `oklab`, `oklch` and `xyy` hold, are clipped if it is another |
| two different models that each have more (`hsbk` and `rgbw`) | `input0`'s: neither holds the other, so `input1`'s kelvin or white is lost |

A port that takes three channels, such as `Lift`'s, refuses the output when either input is `hsbk`, `rgbw` or `rgbww`: put a
`Color` node on that input, or on the output, to choose the model yourself. An input whose model is only known when a color arrives
(`HassLight`'s `color`) counts as three channels. As `input1` it is converted, so its white or kelvin is lost unless `input0`'s
model has it. As `input0`, unless `input1` has more than three channels, the output is in the model of whatever color arrives there.
In a loop the model comes from the inputs fed from outside it; what comes back round is converted to that model, so a white or
kelvin added inside the loop can be lost.

Hue columns fade the short way round the wheel, so hues 0.95
and 0.05 meet at 0, and two sRGB inputs blend in sRGB. A gray (white and black among them)
has no hue, whatever its hue column holds: while a color fades to or from one, the color's hue holds, so a blue
pales to white and does not pass through other hues on the way.

An input that has sent nothing yet (a `SacnUniverse` whose sender is off) holds back only what needs it. The other input is
shown while the selector picks it, and a fade towards the silent one starts when its first color arrives. The exception is a
silent `input0` whose model is only known when a color arrives: nothing is shown until then.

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

### HassSwitch

A switch in Home Assistant (MQTT discovery) whose state comes out of `on`, and which the graph can set
through `current`. It is an entity Home Assistant controls ([Entities Home Assistant
controls](#entities-home-assistant-controls)); started with rasl it is off.

| Port | Type | Meaning |
|---|---|---|
| `current` (input, optional) | bool, 1 element (a matrix counts as true when any value is not 0) | While connected, the graph owns the state ([Entities Home Assistant controls](#entities-home-assistant-controls)): read `fps` times a second, its first value and each change become the switch's state, so Home Assistant shows what the graph does. |
| `on` (output) | bool, 1 element (pushed) | Whether the switch is on. |

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `device_class` | `outlet` or `switch` | none | Home Assistant's switch device class. |
| `fps` | frequency | `10hz` | How often it reads `current`, while connected. |
| the entity settings | | | See [Home Assistant over MQTT](#home-assistant-over-mqtt). |

```nginx
graph {
    # The ambient lights come on once the TV has been dark for 30 s; Home Assistant can turn them off or on.
    node literal picture matrix [[0.02], [0.01]];
    node Threshold tv_dark { level 0.05; below_for 30s; connect picture; }
    node HassSwitch ambient { name "Ambient lights"; device_class switch; connect tv_dark.below current; }
    node literal warm matrix [[1, 0.6, 0.2]];
    node Math lit { operation multiply; connect warm a; connect ambient.on b; }
    node SacnUniverse lights { universe 2; channels 3; connect lit; }
}
```

### HassState

Follows an on/off entity that Home Assistant owns (a toggle helper, a switch, a binary sensor): `on` is the last
state Home Assistant published for it. rasl only reads it: the node publishes nothing, and adds nothing to Home
Assistant. (An entity rasl should own and offer to Home Assistant is a [HassSwitch](#hassswitch).)

It reads what Home Assistant's [MQTT Statestream](https://www.home-assistant.io/integrations/mqtt_statestream/)
integration publishes, retained, on `<base_topic>/<domain>/<object_id>/state`. Turn that on in Home Assistant's
`configuration.yaml`, for the entities rasl follows, and restart it:

```yaml
mqtt_statestream:
  base_topic: homeassistant
  include:
    entities:
      - input_boolean.movie_mode
```

- **Before a state has been read**, `on` is false. Statestream publishes changes, not the states it starts with,
  so a newly included entity has to change once before rasl can follow it.
- **`unavailable`, `unknown`, or a lost connection** leave `on` as it was. A state other than `on` and `off` (a
  media player's `playing`) changes nothing either, and a run of them is logged once (`hass_state_refused`).
- **A restart of rasl, or a reconnect,** reads the state the broker retained, so a change made meanwhile arrives
  then; a live reload keeps the state of the same entity. If the entity was `unavailable` when rasl started, `on` is false until its next state.
- **A restart of Home Assistant** publishes nothing for the states entities start with. If one comes back different
  from the last state published (a crash restored an older one, a helper has `initial`, or a device changed while
  Home Assistant was down), `on` differs from it until it next changes.
- **An entity renamed, deleted or no longer included** keeps its last state on the broker, and `on` with it: change
  `entity_id` here too, and clear the old topic by publishing an empty retained message to it.
- **Broker permissions.** The user rasl signs in as needs to read `<base_topic>/+/+/state`; Home Assistant's needs to
  write it. Sharing the prefix `homeassistant` with MQTT discovery is fine: discovery reads topics that end in
  `/config`, and Statestream writes only `/state` topics unless `publish_attributes` or `publish_timestamps` is on.

| Port | Type | Meaning |
|---|---|---|
| `on` (output) | bool, 1 element (pushed) | Whether the entity is on; false until its state has been read. |

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `entity_id` | string | required | The entity, by its id in Home Assistant: `<domain>.<object_id>`. |
| `base_topic` | string | `homeassistant` | Statestream's `base_topic`. |

```nginx
graph {
    # A toggle in Home Assistant decides whether rasl drives the bulbs.
    node HassState movie_mode { entity_id input_boolean.movie_mode; }
    node literal look color:srgb [[1, 0.6, 0.2]];
    node LifxSink bulbs { target 192.0.2.10; connect look color; connect movie_mode enabled; }
}
```

### HassSelect

A select in Home Assistant (MQTT discovery): one of the options named in `options`, chosen in Home Assistant or
by the graph through `current`. It is an entity Home Assistant controls ([Entities Home Assistant
controls](#entities-home-assistant-controls)); started with rasl it shows the first option. Each option is a
name (its output) and a label (what Home Assistant lists, shows and sends: [Labels](#labels)); its state and
commands are an option's label; a retained state naming an option since removed restores the first.

| Port | Type | Meaning |
|---|---|---|
| `current` (input, optional) | matrix, 1 element | While connected, the graph owns the choice ([Entities Home Assistant controls](#entities-home-assistant-controls)): read `fps` times a second, its first value and each change select the option of that index (0-based, rounded, halves away from 0). A value outside the options (or NaN) changes nothing and is logged once until a value in range comes. |
| `index` (output) | matrix, 1 element, 1 column (pushed) | The selected option's index, from 0: it can drive a `CueStack`'s `goto`. |
| one per option, named as the option (output) | bool, 1 element (pushed) | True for the option selected, false for the others: each can drive a `Crossfade` selector or mask a `Math`. |

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `options` | block of names, each with an optional label | required | The options, in the order Home Assistant lists them: `options { movie "Movie night"; ambient; }`. At least one; each name is an output, so each must be a port name, not `index`, and not named twice; no two may show the same label ([Labels](#labels)). |
| `fps` | frequency | `10hz` | How often it reads `current`, while connected. |
| the entity settings | | | See [Home Assistant over MQTT](#home-assistant-over-mqtt). |

```nginx
graph {
    node literal dim color:srgb [[0.1, 0.05, 0]];
    node literal warm color:srgb [[1, 0.6, 0.2]];
    node literal party color:srgb [[1, 0, 0.6]];
    # Each option is a cue: choosing one in Home Assistant fades to it.
    node HassSelect mode { name "Lighting mode"; options { movie "Movie night"; ambient; party "Party!"; } }
    node CueStack show {
        cues { name movie; fade 2; }
        cues { name ambient; fade 2; }
        cues { name party; fade 1; }
        connect dim cue0;
        connect warm cue1;
        connect party cue2;
        connect mode.index goto;
    }
    node SacnUniverse lights { universe 2; channels 3; connect show; }
}
```

### HassNumber

A number in Home Assistant (MQTT discovery), `min` to `max`, set in Home Assistant or by the graph through
`current`. It is an entity Home Assistant controls ([Entities Home Assistant
controls](#entities-home-assistant-controls)); started with rasl it is `initial`. Its state and commands are
the value as decimal text (`12`, `0.25`). A command outside `min` to `max` is clamped to it and logged; a
retained state outside them (the range changed since) is clamped to it. Home Assistant's `payload_reset` is
left out: it is a payload Home Assistant reads on the state topic to show the number as unknown, and never
sends, so it could not reset the value; rasl always has a value to show.

| Port | Type | Meaning |
|---|---|---|
| `current` (input, optional) | matrix, 1 element | While connected, the graph owns the value ([Entities Home Assistant controls](#entities-home-assistant-controls)): read `fps` times a second, its first value and each change set it, clamped to `min` to `max` (NaN changes nothing and is logged once until a number comes). |
| `value` (output) | matrix, 1 element, 1 column (pushed) | The value. |

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `min`, `max` | number | required | The range; `max` is `min` or more. |
| `step` | number, 0.001 or more | 1 | The step between the values Home Assistant offers. |
| `mode` | `auto`, `box` or `slider` | `auto` | How Home Assistant shows it. |
| `unit_of_measurement` | string | none | The unit Home Assistant shows. |
| `device_class` | lowercase word | none | Home Assistant's number device class, which Home Assistant checks (with the unit). |
| `initial` | number, `min` to `max` | `min` | The value before Home Assistant, a retained state or the graph sets one. |
| `fps` | frequency | `10hz` | How often it reads `current`, while connected. |
| the entity settings | | | See [Home Assistant over MQTT](#home-assistant-over-mqtt). |

```nginx
graph {
    # A brightness Home Assistant sets with a slider, 0 to 1.
    node HassNumber level { name "Show brightness"; min 0; max 1; step 0.01; mode slider; initial 1; }
    node literal warm matrix [[1, 0.6, 0.2]];
    node Math dimmed { operation multiply; connect warm a; connect level.value b; }
    node SacnUniverse lights { universe 2; channels 3; connect dimmed; }
}
```

## Graph types shipped with rasl

rasl ships some [node types written as graphs](../README.md#node-types-written-as-graphs) in files of its own.
`@include "rasl:<name>";` at the top level of a config reads one (no `.conf`: rasl adds it; the name is in lower
case, with no folder or glob, and any other spelling fails the load). rasl never writes
these files, and the editor locks their lines. `rasl:palette` holds five types, for a picture's main colors:

```nginx
@include "rasl:palette";
```

A node of a graph type takes only the type's settings (below), and its inner nodes run under path ids
(`tv/palette/slots/pick`), which the log, `--describe` and the editor show. A reload that changes a setting
hands it to the inner node (or nodes) it goes to, which takes it in place and keeps its state (the slots, the
smoothed table), as it would written directly.

A value that is both a setting and an input has one name for both: the setting is the default, and a signal
connected to the input wins while it has a frame. `response` is the one such value here: a 1 x 1 signal
(`Energy`'s `energy` scaled by a `Math`, or a hand control) can make the palette steadier or quicker as the
scene goes.

### HueSmooth

Smooths a stream of hue tables (`HueHistogram`'s `out`) over time: it rests while the picture is still and
follows faster as it moves. Inside, a `Smooth` (`steps frame`, so it moves once per new picture) follows the
tables with a time constant of `rest_period`; a `HueDistance` measures how far each new table is from the one
shown; a second `Smooth` averages that over `drift_period` into `drift`; and `Math` multiplies the drift by
`response` into the first Smooth's `rate`, so the follow rate is `1 / rest_period + response x drift` per
second. The rate is read from the previous tick (a feedback port), so a new picture's share uses only the drift
of earlier pictures: a single odd picture barely shows, while a scene cut speeds the smoothing up within a few
pictures. Every value moves by one share, so the output is still a hue table.

`drift` is a control signal, not a reading of the picture: it measures each new picture against the lagging
table shown. On a still picture with capture noise it is about 0.003; a slow pan of about 0.028 turn
(10 degrees) a second reads about 0.03.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `rest_period` | duration | `1s` | Time constant of the smoothing while the picture is still. |
| `response` | float | `40` | Extra follow rate per unit of drift, per second. The `response` input, when connected, wins. |
| `drift_period` | duration | `160ms` | Time constant of the average that makes `drift`. |

Inputs `tables` (the default) and `response` (1 x 1, optional: while it has a frame it stands in for the
setting); outputs `out` (the smoothed hue table, the default) and `drift` (1 x 1).

```nginx
node HueSmooth held { connect table tables; }
```

### HueSlots

Decides a hue table's `count` main colors (slots), each keeping its row: the decision, not the colors.
The [`HueSlice`](#hueslice) graph type turns a table and the slots into colors and shares. A plain average of a
picture turns grey; the slots keep its strong colors. Inside, two `SelectColumns` take the table's `n` and
`chroma` columns, three `Math` score each row `n + vividness x chroma / 0.2`, and a
[`SlotPicker`](#slotpicker) (`extras 1`) picks the slots from rows 0 to 360 of both: the hue bins and the
neutral row, which competes as one more candidate. The dark row is left out of the slots; a fourth `Math`
turns it into the lit part (1 - its `n`), which SlotPicker's `part` holds to 0.000001: a picture lit that
little shows no slot.

- **Slices.** A hue slot is a slice of the hue wheel `slice_width` turns wide (rounded to whole bins of 1/360
  turn), centred on one of the table's top hues. The first slice goes where it holds the highest score, the next
  where it holds the most without overlapping the first, and so on (centres at least `slice_width` apart). So
  hues closer than `slice_width` share one slice: with the default 0.061 turn (22 degrees), pure blue and a pale
  tint of it (0.056 turn, about 20 degrees, apart) are one slot, while red and orange (0.067 turn, about 24
  degrees, apart) are two. A slice counts only when it covers at least `min_coverage` of the whole picture.
  The best `count` candidates become the slots.
- **Stickiness.** A slot already shown has an edge of `stickiness`: its score counts that many times over, it
  stays down to `min_coverage / stickiness`, and its slice stays put until one within `slice_width` of it
  scores `stickiness` times higher, so slots do not flash in and out and noise on a gradient does not move
  them. If nothing reaches `min_coverage` but part of the picture is lit, the best one is taken anyway: a lit
  picture is never all off.
- **Rows.** A slot keeps its row while it lasts, whatever its rank; a new slot takes a row its own kind freed
  in the same table (the nearest hue, or the neutral slot's row), or else the lowest free row. Decisions move
  once per new table: re-reads change nothing.

Input `table`; output `slots`, `count` x 3 in the [slots layout](#bins-slots-and-hue-tables), in turns (a hue slot
`[1, (bin + 0.5) / 360, bins / 360]`, the neutral slot `[2, 0, NaN]`), written on every pull once a table has
come, stamped with that table's timestamp. A config reload that changes `count` restarts its `SlotPicker` with
the new count; one that changes any other setting is taken in place, keeping the slots, from the next table on.

| Setting | Goes to | Default |
|---|---|---|
| `count` | `SlotPicker` `count` | `4` |
| `slice_width` | `SlotPicker` `width`: turns of hue each slot's slice covers. Named sRGB hues sit 0.067 turn (24 degrees: red, orange) to 0.092 turn (33 degrees: yellow, green) apart, while a pale tint of pure blue drifts 0.056 turn (20 degrees). Checked only against `SlotPicker`'s range (over 0 up to 1 turn, at least one bin of 1/360): a graph-type setting carries no range of its own. | `0.061` (22/360) |
| `min_coverage` | `SlotPicker` `min_coverage`: about 4 cells of 144 by default | `0.03` |
| `vividness` | `Math` `constant_b`: how much chroma raises a candidate's score; 0 ranks by coverage alone. No range is checked (a graph-type setting carries none); a negative score counts as 0. | `1.0` |
| `stickiness` | `SlotPicker` `stickiness` | `1.2` |

```nginx
@include "rasl:palette";
graph {
    node SacnUniverse capture { universe 1; channels 432; }
    node Reshape cells { components 3; connect capture; }
    node HueHistogram table { connect cells; }
    node HueSlots slots { count 4; vividness 1.5; connect table; }
    node HueSlice colors { connect table table; connect slots slots; }
    node ConsoleSink show { fps 1; connect colors.shares; }
}
```

### HueSlice

Counts a hue table over k slots: each slot's color and share, then an off row. It holds no state, so any slots
will do: `HueSlots`' or a `literal` hue meter ([slots layout](#bins-slots-and-hue-tables)), k rows of 3. Inside,
`SlotSum` (`extras 2`) sums each slot's table rows, `HueColor` turns the sums into colors by slot kind, `PadRows`
appends the off row (black), and `Shares` turns the slots' cells (`SelectColumns` of the sums' `n` column) and
the dark part (the table's `n` at row 361) into shares. A range slot counts the bins of its window, an extra-row
slot `[2, 0, ...]` the neutral row; any other row is empty. Slots may overlap: a cell in two slots counts in
both. Slots of another width than 3 are never counted (each frame is refused; the config still loads).

Inputs `table` (the default) and `slots`. Outputs have k + 1 rows, the slot rows in order and then the off row:

| Output | From | Meaning |
|---|---|---|
| `colors` (default) | `PadRows` on `HueColor` | OKLab: a range slot's color at its own lightness, keeping its saturation (always a hue the picture has); the neutral slot's mean color (white or a pale tint); an empty row, a slot that counts no cell, and the off row black. Feed it to `Lift` for full brightness. |
| `shares` | `Shares` | (k + 1) x 1, summing to 1: each row's fraction of the picture. The dark part goes to the off row. Lit cells counted to no slot (colored cells outside every slot, and neutral cells with no neutral slot) are uncounted: with `uncounted spread` they are left out, so the slots share the whole lit part in proportion to what they count; with `uncounted "off"` their part goes to the off row, like black. A picture 90% black and 10% one hue gives that hue 0.1 and the off row 0.9 either way. |
| `uncounted` | `Shares` | 1 x 1, 0 to 1: the lit part counted to no slot. |

Every output is written on every pull once both inputs have a frame, stamped with the newer of their
timestamps. A config reload that changes `uncounted` restarts the inner `Shares` node (it holds no state).

| Setting | Goes to | Default |
|---|---|---|
| `uncounted` | `Shares` `rest` | `spread` |

```nginx
@include "rasl:palette";
graph {
    node SacnUniverse capture { universe 1; channels 432; }
    node Reshape cells { components 3; connect capture; }
    node HueHistogram table { connect cells; }
    node literal meter matrix [[1, 0.0819, 0.111], [1, 0.3958, 0.111], [1, 0.7347, 0.111]];
    node HueSlice rgb { connect table table; connect meter slots; }
    node ConsoleSink show { fps 1; connect rgb.shares; }
}
```

### Palette

The vivid main colors of a picture sent as cells, and how much of the picture each one lights:
`HueHistogram` into `HueSmooth`, read by `HueSlots` and `HueSlice`, with `Lift` on the slot colors, `HueStats`
for the brightness, and `Accent` on the cells with its own `Lift`. Inputs `cells` (the default; N x 3, as
`HueHistogram` takes it) and `response` (handed to `HueSmooth`). Outputs:

| Output | From | Meaning |
|---|---|---|
| `colors` (default) | `Lift` on `HueSlice` | `count + 1` rows of OKLab: the slot colors at full brightness, then the off row (black). The output is OKLab; a sink converts it to its device's model on input. |
| `shares` | `HueSlice` | `count + 1` x 1, each row's fraction of the picture. Feed `colors` and `shares` to `Allocate`. |
| `brightness` | `HueStats` | 1 x 1, the lit cells' mean largest sRGB channel, smoothed. |
| `accent` | `Lift` on `Accent` | 1 x 3 OKLab, the most colorful colored cell of the newest picture at full brightness; black when none is colored. |
| `table` | `HueSmooth` | The smoothed [hue table](#bins-slots-and-hue-tables), for readers. |
| `slots` | `HueSlots` | The slots (`count` x 3, [slots layout](#bins-slots-and-hue-tables), in turns), for readers. |

Any other reading is a node attached to `table` outside the Palette: a `HueStats` for the dark, neutral or
colored part, the dark depth, the saturation or the hues; a `HueSlice` over other slots for another count.
Unwired outputs cost nothing.

```nginx
node HueStats readings { connect screen.table; }
node ConsoleSink dark { fps 1; connect readings.dark; }
```

| Setting | Goes to | Default |
|---|---|---|
| `count` | `HueSlots` `count` | `4` |
| `slice_width` | `HueSlots` `slice_width`, in turns | `0.061` |
| `min_coverage`, `vividness`, `stickiness` | `HueSlots` | `0.03`, `1.0`, `1.2` |
| `uncounted` | `HueSlice` (its `Shares` `rest`) | `spread` |
| `min_saturation` | `HueHistogram` and `Accent` (one value, so they agree on what has color) | `0.07` |
| `smoothing` | `HueSmooth` `rest_period` | `1s` |
| `response`, `drift_period` | `HueSmooth` | `40`, `160ms` |

When pictures stop, the last result holds; to turn the lights off when the picture goes away, gate them on a
`Threshold` of the cells (see `Crossfade`). A reload that changes `count` restarts the `SlotPicker` inside (as on `HueSlots`).

```nginx
node Palette screen { count 4; vividness 1.5; connect cells; }
```

### PaletteString

A string of lights showing a picture's main colors: the `Palette`'s colors brought to the picture's
brightness (`Lift`, so each color's largest sRGB channel is the `Palette`'s `brightness`, scaled in linear
light), then `Allocate`, each color taking as many lights as its share at places drawn at random once, and
every light eased to its color (`Smooth`). Everything is OKLab, as the `Palette`'s colors are, with no
conversion inside. Inputs `cells` (the default) and `response`, both handed to the `Palette`; output `out`,
`lights` rows of OKLab. A sink converts them to its device's model on input (a `DdpSink` to rgb).

Each light fades to a new color instead of jumping to it, whether the color of its slot changed or `Allocate`
moved it to another color: on every pull the light covers the share `1 - exp(-dt / easing)` of what is left
(`dt` the time since the last pull), so after one `easing` period it has gone about 63% of the way, after
three about 95%, at any pull rate. The fade is a straight line in OKLab: it keeps the lightness even, and
between near hues it passes through the colors between them, but between opposite hues (red and cyan, blue and
yellow) its middle is a pale grey. `easing 0ms` turns it off: each light shows its new color on the pull it
arrives. A reload that changes `count` restarts the `SlotPicker` inside, and one that changes
`lights` or `seed` restarts the `Allocate`, which draws the lights again. The fade adds to the time a scene cut takes. With the default, 90% of the lights are
visibly on their way (a hue more than 40 degrees from the old one, about half way) 0.20 to 0.23 s after the cut,
and have arrived (within 0.05 of their color in OKLab) 0.38 to 0.42 s after it; with `0ms` both take 0.15 to
0.18 s.

| Setting | Goes to | Default |
|---|---|---|
| `count`, `slice_width`, `min_coverage`, `vividness`, `stickiness`, `uncounted`, `min_saturation`, `smoothing`, `response`, `drift_period` | `Palette` (every one of its settings) | as on `Palette` |
| `lights` | `Allocate` `count` | required |
| `seed` | `Allocate` `seed` | unset |
| `easing` | `Smooth` `smooth_period`: how long a light takes to fade to a new color (duration; `0ms` is off) | `100ms` |

```nginx
@include "rasl:palette";
graph {
    node SacnUniverse capture { universe 1; channels 432; }
    node Reshape cells { components 3; connect capture; }
    node PaletteString tv { count 4; lights 300; seed 7; connect cells; }
    node DdpSink string { target "192.0.2.20"; connect tv; }
}
```

### Example: a screen-reactive string

The nodes above together, for a picture sent as a 16x9 grid of RGB cells (`PaletteString` is the short form of
its first half, `screen` to `ease`). Each of the picture's main colors
takes as many lights as its share, at places drawn at random once, at startup, and each light keeps its color
until the shares change; the dark part of the picture turns its share of the lights off, the lit lights
follow the picture's brightness, and each light fades to a new color over 100 ms. A sparkle in the most colorful cell brightens with the picture's motion.

```nginx
@include "rasl:palette";
graph {
    node SacnUniverse capture { universe 1; channels 432; }
    node Reshape cells { components 3; connect capture; }

    # The picture's four main colors at full brightness, an off row for its dark part, and its brightness.
    node Palette screen { count 4; vividness 1.5; connect cells; }
    node Energy motion { gain 4; connect cells; }

    # Palette into Allocate: each color takes as many lights as its share of the picture, scattered over
    # the string; a light changes color only when the shares need it to. Even a tiny share keeps its lights.
    node Allocate lights {
        count 300; seed 7;
        connect screen.colors colors;
        connect screen.shares shares;
    }
    # All lights follow the picture's brightness (Lift keeps them OKLab), and fade to a new color in OKLab.
    node Lift lit { connect lights input; connect screen.brightness level; }
    node Smooth ease { smooth_period 100ms; connect lit input; }

    # Energy sets the accent's brightness: a still picture dims the sparkle, motion brightens it.
    node Lift sparkle { connect screen.accent input; connect motion.energy level; }
}
```

`ease` is the string's color (OKLab), ready for a sink such as `DdpSink`, which converts it to rgb; `sparkle` is
the accent at the brightness `Energy` gives, as a color, ready to feed a
`TwinkleEffect`, a `Crossfade` or a second string. `motion.cut` is true for a moment at a scene cut, so it can
drive a `Crossfade` selector to flash to the new colors. When the picture stops, Palette holds its last
colors: to turn the string off with the TV, crossfade `ease` to black on a `Threshold` of `cells`.

## Sinks

Each sink declares a pull rate, `fps`. rasl runs a sink, and the nodes it reads from, at that rate. A node
that no sink reads from never runs. The exception is the [Recorder](#recorder), which only listens. A `SacnUniverse` with its `dmx` input connected is a sink too: see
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

It sends one format, DDP type 0x00 (8-bit RGB), each value as clip(0..1) x 255. Its input takes any matrix: a
color of any model is converted to rgb on input (an rgb color is sent as it is), each source on its own
before the rows are merged, so the OKLab `Palette` and `PaletteString` outputs feed it directly, also beside
colors of other models on one port. A plain matrix, with no color model, is sent raw at any width (a
flat channel array, or rows of 4).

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
    node DdpSink leds {
        target "192.168.1.50";
        fps 30;
        connect hsl;
    }
}
```

### LifxSink

Sets LIFX bulbs over the LAN. Each row of the color input goes to one target when the counts match; a
single row goes to every target; a single target gets the first row. Any other combination drops the
frame.

Its input takes colors of any model, because the bulb's format (HSBK) is its own and the sink manages the
conversion: it converts each frame to HSBK itself (`hsbk` input is sent as it is). A plain k x 3 matrix is read
as sRGB. A converted color keeps its own hue, saturation and brightness (its HSV), at a white temperature of
6600 K, the neutral at which HSBK is plain HSV. No other model carries a white's temperature, so to have the bulb
make a white at another one, send it `hsbk`.

| Port | Type | Meaning |
|---|---|---|
| `color` (input, the default) | color or matrix | The colors to send. |
| `enabled` (input, optional) | bool, 1 element (a matrix counts as true when any value is not 0) | Whether to send. Not connected, the sink always sends. Connected, it sends nothing while the value is false or before its first frame: the bulbs keep the color they have, and another controller can set them ([below](#handing-the-bulbs-to-another-controller)). |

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

#### Handing the bulbs to another controller

The sink sends every frame, so nothing else can hold a color on its bulbs. `enabled` lets it stop: here a
Home Assistant switch decides whether the bulbs follow the picture.

```nginx
graph {
    node literal picture color:srgb [[0.1, 0.2, 0.9]];
    node HassSwitch follow_tv { name "Lights follow the TV"; }
    node LifxSink bulbs {
        target "192.168.1.60,192.168.1.61";
        fps 10;
        connect picture;
        connect follow_tv.on enabled;
    }
    node HassBinarySensor following { name "Lights following the TV"; connect follow_tv.on state; }
}
```

- **Off sends no colors.** A LIFX bulb keeps the last color it was sent, often a dark one, so the other
  controller sets the color it wants once the sink has stopped.
- **When it has stopped.** The switch echoes `OFF` to Home Assistant as the command arrives, up to a pull before
  the sink sees it, so a color set on the switch's own change can be overwritten once. `following` reads the
  same value inside the graph's ticks: after it reports off, no later pull sends. An automation that sets the
  bulbs should trigger on it. (A config reload that itself changes the value, under a `runtime` `transition`, is
  the exception: each reader fades to it on its own, so the sink can stop after `following` reports off.)
- **Restarts.** A switch starts off and takes its last setting from the broker, so a restarted rasl sends
  nothing until it has it. Home Assistant can see the switch and the sensor go unavailable, off, then on.
- **Power.** The sink never switches bulbs on or off, whatever `enabled` is.

### GoveeLight

Sets a Govee light over its LAN API. At start it asks the device for its segments and channel count. Each
frame sends one color per segment; a frame whose row count differs from the segment count is dropped.

Its input takes colors of any model, because the format depends on the device: it converts each frame itself, to
rgb for 3-channel segments and to rgbw for 4-channel ones (input already in that model is sent as it is). A
plain matrix is read as sRGB.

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
It shares its connection and topics with every Home Assistant node; the settings below are its own and the
[entity settings](#home-assistant-over-mqtt).

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `device_class` | one of Home Assistant's binary sensor device classes | none | `battery`, `battery_charging`, `carbon_monoxide`, `cold`, `connectivity`, `door`, `garage_door`, `gas`, `glass_break`, `heat`, `light`, `lock`, `moisture`, `motion`, `moving`, `occupancy`, `opening`, `plug`, `power`, `presence`, `problem`, `running`, `safety`, `smoke`, `sound`, `tamper`, `update`, `vibration` or `window`: how Home Assistant names and draws the two states. |
| `expire_after` | duration, whole seconds, 1s or more | none | Home Assistant shows the sensor unavailable once this long passes with no state published. rasl publishes on change and on every connect only, so set it only for a value that changes more often than this. |
| `off_delay` | duration, whole seconds, 1s or more | none | Home Assistant shows `OFF` by itself this long after an `ON`, for a sensor that reports only its rising edges (motion). rasl publishes on change only, so while the input stays true Home Assistant keeps showing `OFF`, until the input falls and rises again. |
| `fps` | frequency | `10hz` | How often it reads its input. |
| the entity settings | | | See [Home Assistant over MQTT](#home-assistant-over-mqtt); `entity_category` may only be `diagnostic`. |

`device_class`, `expire_after` and `off_delay` are Home Assistant's own: rasl passes them on in discovery and
Home Assistant applies them.

```nginx
graph {
    node literal picture matrix [[0.02], [0.01]];
    node Threshold tv_dark { level 0.05; below_for 30s; connect picture; }
    node HassBinarySensor tv_dark_sensor { name "TV dark"; device_class light; connect tv_dark.below state; }
}
```

### HassSensor

Shows a number from the graph in Home Assistant as a sensor (MQTT discovery). `fps` times a second it reads
its `value` input (1 element). When the value differs from the one last published it publishes it, retained,
as the shortest decimal text that reads back as the same 32-bit value (`0.25`, `3`); NaN or infinity is
published as `None`, which Home Assistant shows as unknown. Before its first frame it publishes nothing. On
every connect it publishes its discovery config and then its current value, as
[HassBinarySensor](#hassbinarysensor) does.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `unit_of_measurement` | string | none | The unit Home Assistant shows. |
| `device_class` | one of Home Assistant's sensor device classes | none | Home Assistant's sensor device class (`illuminance`, `temperature`, `duration` ..., [its list](https://www.home-assistant.io/integrations/sensor/#device-class)), which Home Assistant checks with the unit. A name not on the list is refused, and so are `date`, `timestamp` and `uptime`, whose state is a date or a time, which a number from the graph cannot be. `enum` takes `options`. |
| `options` | block of names, each with an optional label | none | Only with `device_class enum`, and needed by it: the states, in order, `options { idle; playing "Playing"; }`. The input, rounded (halves away from 0), is the index of the state shown, by its label ([Labels](#labels)); a value outside them (or NaN) is unknown. An `enum` sensor takes no `unit_of_measurement` or `state_class` (Home Assistant refuses both). |
| `state_class` | `measurement`, `measurement_angle`, `total` or `total_increasing` | none | How Home Assistant keeps statistics of it. |
| `suggested_display_precision` | whole number, 0 or more | none | How many decimals Home Assistant shows. |
| `expire_after` | duration, whole seconds, 1s or more | none | Home Assistant shows the sensor unavailable once this long passes with no state published (rasl publishes on change and on every connect only). |
| `force_update` | bool | false | Home Assistant records every state rasl publishes, even one equal to the last; rasl itself publishes only changes and on every connect. |
| `fps` | frequency | `2hz` | How often it reads its input. |
| the entity settings | | | See [Home Assistant over MQTT](#home-assistant-over-mqtt); `entity_category` may only be `diagnostic`. |

Home Assistant's `last_reset` is left out: it belongs to a `total` sensor that restarts its count, and Home
Assistant reads it from the state message as a date and time, which a number from the graph does not carry
(a `total_increasing` sensor that drops back to 0 is the way to show a count that restarts).

```nginx
graph {
    node literal level matrix [[0.42]];
    node Math percent { operation multiply; constant_b 100; connect level a; }
    node HassSensor show_level {
        name "Show level";
        unit_of_measurement "%";
        state_class measurement;
        suggested_display_precision 1;
        connect percent value;
    }
}
```

### HassEvent

Bools from the graph as an event entity in Home Assistant (MQTT discovery): each name in `event_types` is an
event type and an input (bool, 1 element; a matrix counts as true when any value is not 0). `fps` times a
second it reads every input; one that was false at the pull before and is true now fires its event, published
as `{"event_type": "<label>"}` on the state topic, not retained (Home Assistant discards a replayed retained
event). It sees only what its pulls see: a pulse that rises and falls between two pulls is missed, so feed it
signals that stay true for longer than a pull's period, or raise `fps`. An input's first frame never fires, so
a start or a live reload fires nothing. Events are published in the order the pulls saw them; events that rise
in the same pull have no order of their own, and are published in the order of `event_types`. Every edge a
pull sees is published, however far the publishing task falls behind (past 256 waiting edges, the ones that
wait longer are published type by type, in the order of `event_types`); events fired while the broker is
unreachable are dropped.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `event_types` | block of names, each with an optional label | required | The event types, in the order Home Assistant lists them: `event_types { cue_changed "Cue changed"; night; }`. At least one; each name is an input, so each must be a port name and not named twice; Home Assistant sees each by its label ([Labels](#labels)). |
| `device_class` | `button`, `doorbell` or `motion` | none | Home Assistant's event device class. |
| `fps` | frequency | `10hz` | How often it reads its inputs. |
| the entity settings | | | See [Home Assistant over MQTT](#home-assistant-over-mqtt). |

```nginx
graph {
    node literal picture matrix [[0.02], [0.01]];
    node Threshold tv_dark { level 0.05; below_for 30s; above_for 2s; connect picture; }
    node Math tv_on { operation subtract; constant_a 1; connect tv_dark.below b; }
    node HassEvent tv {
        name "TV";
        event_types { turned_off; turned_on; }
        connect tv_dark.below turned_off;
        connect tv_on turned_on;
    }
}
```

### MqttOut

Publishes the numbers of its `values` input (any matrix, flattened row by row) as a JSON array on
`<client_id>/<object_id>/state`, for Home Assistant or any MQTT client to read. `fps` times a second it reads
its input; when the numbers differ from the ones last published it publishes them, as the shortest decimal
text that reads back as the same 32-bit value (`[0.25,3]`), with NaN and infinities as `null`. Before its first
frame it publishes nothing; on every connect it publishes its current numbers again. It is not a Home Assistant
entity, so there is no discovery: an MQTT sensor reads it ([Float vectors](#float-vectors-with-home-assistant)).

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `retain` | bool | true | Publish retained, so a client that subscribes later gets the last numbers at once. |
| `fps` | frequency | `10hz` | How often it reads its input. |
| `object_id` | string | the node id | Its topic level, as an entity's. It takes none of the other entity settings. |

```nginx
graph {
    node literal levels matrix [[0.2, 0.4], [0.6, 0.8]];
    # Publishes [0.2,0.4,0.6,0.8] on rasl/levels/state.
    node MqttOut levels_out { object_id levels; connect levels; }
}
```

### Recorder

Saves what other nodes publish to disk, beside the connections that drive the show. Any output can be
connected to it, of any type, and is saved as it was published, unconverted: colors, plain matrices, bools and
[counts](#counts), with their topic, metadata and times. For looking at later, in another program.

It is a tap. It has no `fps` and runs nothing: it saves each frame that a source publishes because some other
node reads it, and adding, removing or changing one changes nothing about when other nodes run or what they compute. The one
exception is a device node whose outputs nothing read before, such as a `SacnUniverse` that only sent: recording them makes it
receive, and for that it restarts. A node that only a
Recorder reads never runs, and `rasl --validate` and the log warn about it; a device's input that arrives by
itself, such as a `SacnUniverse`'s, is saved whenever the graph ticks. A source that publishes faster than the
graph ticks is saved once per tick, its latest.

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `ports` | block of names | required | Its inputs, by name: `ports { picture; palette; }`. Each is saved under its name. Each must be a port name (a letter or `_`, then letters, digits and `_`), not `on`, and not named twice. |
| `max_size` | size | required | The most disk space its recordings may take together; the oldest are deleted to stay within it. At least `1MB`. |
| `keep` | duration | as long as they fit | Delete a recording this long after it was made. |

| Port | Type | Meaning |
|---|---|---|
| one per name in `ports` | anything | Saved under that name. |
| `on` | bool, 1 element | Record while it is true. Not connected, it always records. Connected but without a value yet, it does not. Something else must read or drive its source too. |

```nginx
graph {
    node Waveform hue { shape sawtooth; frequency_hz 0.1; output_channels 48; }
    node Smooth calm { smooth_period 300ms; connect hue input; }
    node ConsoleSink look { fps 20; connect calm; }

    # What went into the smoothing and what came out, side by side
    node Recorder takes {
        ports { before; after; }
        max_size 2GB;
        keep 7d;
        connect hue before;
        connect calm after;
    }
}
```

**Where they go.** The environment variable `RASL_RECORDINGS_DIR` names the folder; while it is unset nothing
is recorded, and the log says so once. Each Recorder keeps its files in a folder of its own there, named after its id.
rasl does not make the folder itself, since a missing one usually is a disk that is not mounted, and it
refuses to start when it is the config file's folder or inside it. Recordings of a picture show what was on the screen:
choose a place only the people who may see that can read.

**The files** are [MCAP](https://mcap.dev). A new one starts every minute, sooner when one reaches an eighth of `max_size`, and each time
`on` turns true. They are named by the UTC time they were started (`20270101T201500.000Z.mcap`). Each one opens with the latest frame of every input, so it
can be read by itself. A message is a `rasl.recording.Frame` in Protocol Buffers, whose description is
in the file, so any MCAP reader with protobuf support reads it, such as Foxglove or Python's
`mcap-protobuf-support`:

```python
from mcap.reader import make_reader
from mcap_protobuf.decoder import DecoderFactory

with open("20270101T201500.000Z.mcap", "rb") as f:
    reader = make_reader(f, decoder_factories=[DecoderFactory()])
    for schema, channel, message, frame in reader.iter_decoded_messages():
        print(channel.topic, frame.tick_time, frame.rows, frame.columns, frame.values[:3])
```

- The channel is the input's name. `values` holds `rows` x `columns` numbers, row by row; `payload_type`,
  `color_model` and `color_encoding` say what they are. A count has `count` instead.
- `tick_time` is when the tick ran and `timestamp` the frame's own time, both in seconds on rasl's clock.
  The message's log time and publish time are the same two as Unix time. The frame's own time shows
  how far apart two inputs of one tick really were.
- `carried_over` marks the frames a file opens with that were published before it was started.

**When the disk is slow or full** the show goes on. Frames wait in memory, 4 MiB of them or half of
`max_size` if that is less; those that do not fit are not saved, and count as skipped
(`rasl_node_frames_skipped_total`, [metrics](metrics.md)). A frame of more than a sixteenth of `max_size`
(4 bytes a value), or of more than 1,048,576 values, is never saved. Choose a `max_size` of which the frames of
all the inputs together are a small part: each file opens with them. After an error the disk is left alone for two seconds, and then a new file is started;
what came in between counts as skipped too.

A crash or a power cut loses about the last two seconds, and leaves a file without its end, which most readers
refuse: `mcap recover <file> -o <new file>` (the [MCAP command line tool](https://mcap.dev/guides/cli)) makes it whole.

Recordings of a Recorder that is removed or renamed stay until you delete them: each Recorder only deletes its own.

### Home Assistant over MQTT

The Home Assistant nodes (the Rust runtime only) are entities in Home Assistant through its
[MQTT discovery](https://www.home-assistant.io/integrations/mqtt/#mqtt-discovery), one node each:

| Node | Home Assistant entity | Direction |
|---|---|---|
| [HassLight](#hasslight) | light | Home Assistant sets on/off, brightness, effect and colour; the graph reads them |
| [HassSwitch](#hassswitch) | switch | Home Assistant or the graph (`current`) sets it; the graph reads it |
| [HassSelect](#hassselect) | select | Home Assistant or the graph (`current`) chooses an option; the graph reads it |
| [HassNumber](#hassnumber) | number | Home Assistant or the graph (`current`) sets it; the graph reads it |
| [HassButton](#hassbutton) | button | Home Assistant presses it; the graph counts the presses |
| [HassScene](#hassscene) | scene | Home Assistant activates it; the graph counts the activations |
| [HassBinarySensor](#hassbinarysensor) | binary sensor | The graph reports a bool |
| [HassSensor](#hasssensor) | sensor | The graph reports a number |
| [HassEvent](#hassevent) | event | The graph's rising edges are events |

[HassState](#hassstate) goes the other way on the same connection: it follows an on/off entity Home Assistant
already has, and adds none (no discovery, and none of the settings or topics below).

Two more nodes exchange plain vectors of numbers on the same topics and connection, and are not entities (no
discovery, and only the `object_id` setting): [MqttIn](#mqttin) (Home Assistant sets numbers; the graph reads
them) and [MqttOut](#mqttout) (the graph publishes numbers); see
[Float vectors with Home Assistant](#float-vectors-with-home-assistant).

Home Assistant groups them under one device named after rasl's client id. Each entity uses these topics
(`<client_id>` is `MQTT_CLIENT_ID`, `<object_id>` the node's setting, `<component>` the entity's kind as
Home Assistant names it: `light`, `switch`, `binary_sensor` ...):

| Topic | Retained | What |
|---|---|---|
| `<discovery_prefix>/<component>/<client_id>/<object_id>/config` | yes | The discovery config, published on every connect. |
| `<client_id>/<object_id>/state` | yes (an event's: no) | The entity's state; a button and a scene have none. |
| `<client_id>/<object_id>/set` | no | Home Assistant's commands (light, switch, select, number, button, scene; `MqttIn`'s numbers). |
| `<client_id>/status` | yes | `online` while rasl is connected, `offline` once it is not (MQTT's last will covers a crash). |

Every node that is an entity takes these entity settings, beside its own:

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `name` | string | the node id | The name Home Assistant shows. |
| `object_id` | string | the node id | The entity's id within this rasl, and its topic level: letters, digits, `_` and `-`. A node whose id is not one (a quoted id, or a node inside a graph type, whose id holds `/`) must set it. |
| `discovery_prefix` | string | `homeassistant` | Home Assistant's MQTT discovery prefix. |
| `icon` | string | the entity kind's own | The icon Home Assistant shows, as `<set>:<name>` (`mdi:television`). |
| `entity_category` | `config` or `diagnostic` | none | Files the entity among the device's configuration or diagnostic entities instead of its main ones. Sensors and binary sensors may only be `diagnostic` (Home Assistant refuses `config`). |
| `enabled_by_default` | bool | true | `false` adds the entity to Home Assistant disabled. |

#### Labels

A light's effects, a select's options, an event's types and an `enum` sensor's states are each a name and a
label: `options { movie "Movie night"; ambient; }`. Each line is a bare name, or a name followed by one string,
its label; a bare name is its own label. The name is the port (and must be a port name); the label is what
Home Assistant lists and shows, and what commands and state messages carry (`Movie night` here, never
`movie`). No two in one list may show the same label (`a "b"; b;` is refused, as both show `b`).

#### Entities Home Assistant controls

`HassLight`, `HassSwitch`, `HassSelect` and `HassNumber` share one lifecycle:

- **Starting.** A node that a live reload restarts takes the state the node it replaces last had, from the
  shared connection, before its outputs show anything: a reload never changes what it shows. Started with
  rasl, it shows its initial state until it takes the first retained state the broker sends, if one comes
  before any command: its last setting, from before the restart. With `current` connected, neither is
  restored (below).
- **Never unknown.** On every connect it publishes the state it has, the initial one included, so Home
  Assistant never shows the entity as unknown while rasl applies a state. It subscribes to its state topic
  first, so the broker sends a setting it holds before it takes the initial state, and that setting then
  replaces it, published again: the broker keeps the setting, and Home Assistant shows the initial state for a
  moment on a restart.
- **Commands.** A command it cannot read changes nothing. It is logged (`hass_command_refused`, with the
  reason) once per run of refused commands: the first refused after a command it took is logged, the rest
  until it takes one again are not. A command it adjusts to fit (a number clamped to its range) is logged
  each time (`hass_command_adjusted`).
- **`current`** (switch, select, number). While `current` is connected, the graph is the source of truth: the
  node restores nothing (neither the broker's retained state on a restart nor the connection's memory on a live
  reload), and the first value it reads becomes the state, published to Home Assistant and on the outputs.
  It reads `current` `fps` times a second, and each change in it becomes the state, so Home Assistant shows
  what the graph does. A command from Home Assistant still sets the state, until the graph's next change.
  Without `current` connected, the state starts as above. A select whose `index` drives a `CueStack`'s `goto`
  and whose `current` is that stack's `cue` is a loop the config loads with a cycle warning; it settles: a
  choice in Home Assistant moves the stack, whose cue comes back as the choice already made, and on a restart
  the stack's first cue is the choice.
- **Echo.** Every change goes back to Home Assistant on the state topic, retained, and is published again
  on every reconnect.
- **Outputs are pushed.** They are written as commands arrive and published at the start of the next tick.
- **Outages.** It never waits for the broker. While the broker is unreachable the outputs stay as they were
  and Home Assistant shows the entity unavailable.

#### Every entity

- **One connection, set by the environment.** rasl has one broker connection, shared by every
  Home Assistant node, so many entities cost one client. No config file names a broker or a
  password: the deployment sets these environment variables, which rasl reads when a config with one of
  these nodes loads. A variable set to the empty string counts as unset.

  | Variable | Default | Meaning |
  |---|---|---|
  | `MQTT_HOST` | required | The broker's host name or IP address. A config with a Home Assistant node fails to load while it is unset, naming it. |
  | `MQTT_PORT` | `8883` with TLS, else `1883` | The broker's TCP port, 1 to 65535. |
  | `MQTT_TLS` | `false` | `true` or `false`: connect over TLS, checking the broker's certificate against the public web roots built into rasl (Mozilla's, as `webpki-roots` ships them). |
  | `MQTT_TLS_CA` | unset | A CA certificate file (PEM) to check the broker against instead, for a private CA. Needs `MQTT_TLS=true`. |
  | `MQTT_USERNAME`, `MQTT_PASSWORD` | unset | The user to sign in as and its password: both or neither; neither signs in anonymously. A password without TLS loads with a warning (`rasl/mqtt-cleartext-password`), as it would cross the network in the clear. |
  | `MQTT_CLIENT_ID` | `rasl` | The MQTT client id, and the first level of every topic this rasl publishes: letters, digits, `_` and `-`. Give each rasl on one broker its own. |

  A live reload keeps the connection; a changed variable takes a restart of rasl. Two entities (or
  `MqttIn` and `MqttOut` nodes) with one `object_id` would share topics, and load with a warning
  (`rasl/ha-object-id`).
- **Outages.** The connection is kept up by its own task: the graph never waits for the broker, and a lost
  connection is logged and tried again after 1 s, then 2, 4 ... up to 60 s. The wait starts again at 1 s
  only after a connection has stayed up 10 s, so a broker that accepts and then drops at once is retried
  ever more slowly too, and so is one that does not acknowledge rasl's status and subscriptions within
  10 s of accepting it. A subscription the broker refuses is logged (`mqtt_subscribe_failed`) and asked for
  again on the same connection with the same growing wait, until the broker grants it (`mqtt_subscribe_recovered`);
  the node then gets the topic's retained value, and the others are not disturbed. What is published while it is down is dropped; each entity publishes its state
  again when it is back.
- **Availability.** If an `offline` reaches `<client_id>/status` while rasl is connected (a last will the
  broker publishes late, after a reconnect took the old connection over), rasl sets `online` again.
- **A reload that restarts an entity Home Assistant controls** keeps its state: the connection remembers the
  last state each one published, and the new node takes it at start, in the same process, without asking the
  broker. Across a restart of rasl, the broker's retained state is its memory.
- **Message size.** A message larger than 64 KiB on a topic rasl reads is dropped and logged, never parsed:
  commands and states are a few hundred bytes. One larger than 1 MiB ends the connection, which is then made
  again.

### Float vectors with Home Assistant

[MqttIn](#mqttin) and [MqttOut](#mqttout) carry any vector of numbers between the graph and Home Assistant as
a JSON array, on rasl's topics (`rasl/<object_id>/set` in, `rasl/<object_id>/state` out, with the default client
id) and its one connection. The broker user Home Assistant signs in as needs to read `rasl/+/state` and write
`rasl/+/set`, as for the entities.

An automation or script in Home Assistant writes an `MqttIn` with `mqtt.publish` and a JSON list of exactly
`size` numbers (here `node MqttIn mix { size 3; }`):

```yaml
action: mqtt.publish
data:
  topic: rasl/mix/set
  payload: "{{ [states('input_number.level') | float(0), 0.5, 1] | to_json }}"
```

An MQTT sensor reads an `MqttOut` (here `object_id levels`): one number through a `value_template`, and the
whole vector as an attribute:

```yaml
mqtt:
  sensor:
    - name: "rasl level 1"
      state_topic: rasl/levels/state
      availability_topic: rasl/status
      value_template: "{{ value_json[0] }}"
      json_attributes_topic: rasl/levels/state
      json_attributes_template: "{{ {'values': value_json} | to_json }}"
```

### Example: Home Assistant controls the lights and sees the TV

`HassLight` picks the look and dims it before an sACN output; `Threshold` decides whether the TV is showing a
picture, and `HassBinarySensor` reports it.

```nginx
graph {
    # The light Home Assistant shows as "Living Room": on/off, brightness, and two effects.
    node HassLight living_room {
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
        name "TV";
        connect tv_on state;
    }
}
```

Both nodes share rasl's one connection (`MQTT_HOST` and the rest). With more effects, each effect's
output can drive its own `Crossfade` or mask (`Math multiply`) its own look.
