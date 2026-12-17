# Parity: checking the Rust port against Python

The Python runtime defines correct behaviour while rasl is ported to Rust. This folder holds
what it recorded, and `v2/rasl-parity` checks Rust output against it.

| Path | What | Written by |
|---|---|---|
| `golden/*.jsonl.gz` | Traces of the shipped configs (`family_room`, `hyperhdr`, `virtual`), 300 ticks each | `python -m tools.parity.goldens` |
| `golden/graphs/*.jsonl.gz` | Traces of one small graph per node type, 300 ticks each | the same |
| `graphs/*.conf` | Those graphs. `ddp`, `sacn_send`, `lifx` and `govee` are the device-packet goldens | by hand |
| `fixtures/rng.json` | numpy's `SeedSequence`, `PCG64` and `Generator` draws, for `rasl-signal::rng` | `python -m tools.parity.rng_fixture` |
| `plans/*.json`, `plans/graphs/*.json` | The execution plan Python builds for each config and graph (node order, edges, routes, counts); `ExecutionPlan::plan_dump` in Rust gives the same JSON (from S4, PR #38) | `python -m tools.parity.plans` |
| `schema.graphql` | The GraphQL schema the Python server serves (Strawberry's SDL) | `python -m tools.parity.sdl` |
| `test-exemptions.txt` | Python tests with no Rust counterpart, each with a reason | each stream, by hand |
| `test-renames.txt` | Python tests ported under other Rust names (a split test, say) | each stream, by hand |

Every generated file is regenerated only by its script, from the repository root with
`uv run`, and each script has `--check`, which exits 1 when the committed file is stale. A
golden changes only when Python's behaviour changes; regenerate it in the same commit.

## Trace format (version 1)

JSON Lines. The first row is the header; then, per tick, a `tick` row followed by the rows the
tick produced, in the order they happened. Rows after the last tick (`tick` equal to the tick
count) are what stopping the graph produced, such as an sACN stream's termination packets.

| `kind` | Fields |
|---|---|
| `header` | `format` (1), `config`, `ticks`, `t0` (0.0), `rates` (sink id to Hz), `order` (the plan's topological order), `cron_epoch`, `sacn_cid`, `lifx_source`, `stimulus`, `numpy`, `numpy_kernels`, `libc` |
| `tick` | `tick`, `t` (seconds since `t0`), `sinks` (the rate drivers due) |
| `frame` | `tick`, `t`, `node`, `port`, `type` (Python payload class), `domain`, `layout` (attributes other than the array: a colour's `model` and `encoding`, a counter's `value` and `modulus`), `dtype`, `shape`, `data` |
| `packet` | `tick`, `t`, `proto` (`udp` or `tcp`), `dest` (`host:port`), `data` |
| `error` | `tick`, `t`, `node`, `error` (`Type: message`, Python's text) |

`data` is base64 of the bytes, little-endian, in the array's own dtype: `float32` stays
`float32`. A payload with no array (a counter) has `dtype`, `shape` and `data` null.

## How a trace is run

`tools/parity/trace.py` runs Python's own node host, executor and resources, with no wall
time and no network. A Rust candidate trace must be run the same way:

- **Clock.** Ticks come from the due times of the rate drivers with `t0 = 0`: a sink at `hz`
  is due at `n / hz`, sinks due at the same instant share a tick, and no tick is late or
  dropped. Each node's last-run time starts at `t0`, so its first `dt` is the tick's `t`.
  A `cron` node's clock reads `cron_epoch + t` (naive local time).
- **Network.** Every socket a device opens records what it would send. sACN's CID and LIFX's
  source id are fixed (`sacn_cid`, `lifx_source` in the header). A Govee lamp's status query
  gets no answer.
- **Stimulus.** Before each tick, every universe a `SacnUniverse` receives gets one E1.31
  data packet from the header's stimulus source: CID `a0a1...af`, name `rasl-parity`,
  priority 100, sequence `tick % 256`, and 512 slots where slot `i` is
  `(i * 7 + tick * 3 + universe * 11) % 256`. It goes through the receiver as a real packet
  does, so arbitration and counters run.
- **Kernels.** The tracer re-runs itself with numpy on its baseline float kernels
  (`NPY_DISABLE_CPU_FEATURES` set to every dispatched feature; `tools/parity/baseline.py`), so
  numpy calls the C library's maths, as Rust does, and a golden does not depend on the CPU it
  was made on. The header's `numpy_kernels` says `baseline`. On AVX-512 the dispatched kernels
  move results by many ULP where a formula is ill-conditioned, and change DDP bytes in
  `hyperhdr`.
- **glibc.** Goldens are generated on glibc 2.39 (Ubuntu 24.04); the header's `libc` says
  which. glibc 2.41 and later round `cbrtf`, `powf` and `atan2f` differently, by up to 5e-4 in
  colour maths (rasl-c3m), so regenerate, and run any parity CI job, on ubuntu-24.04.
  A Rust stream calling `cbrt`/`cbrtf` must use glibc's (see `rasl-color`).
- **Not traced:** frame topics, timestamps and metadata; console output; logs.
  `SineSource` has no golden: it runs on its own wall-clock task.

## Recording a Rust trace

`rasl_parity::tracer` runs a config on the Rust runtime by the rules above, through seams
that change nothing until set: `rasl_devices::net::set_offline` (packets recorded, fixed
ids, sACN receivers without a socket), `rasl_nodes::effects::cron::set_wall_clock`, and the
executor's `TickObserver`. Its header says `"engine": "rust"`.

```bash
cd v2
cargo run -p rasl-parity -- trace ../family_room.conf -o /tmp/family_room.jsonl
cargo test -p rasl-parity --test rust_parity -- --ignored   # every golden, end to end
```

The Govee golden was recorded before mcurcio/rasl PR 32, which the port follows, so its
test compares the colours sent rather than the bytes (rasl-p9g: regenerate it once PR 32
merges).

## Comparing

```bash
cd v2
cargo run -p rasl-parity -- parity/golden/family_room.jsonl.gz /tmp/family_room.jsonl
```

Within a tick, frames are matched by `(node, port)` and packets by destination, in order.
`float32` values match within 4 ULP or 1e-6 absolute, whichever is looser; `float64` within
1e-12 absolute or relative; integers, bools, packet bytes, layouts, shapes and error text
exactly. The first divergence is printed with its tick, node, port, index and both values;
the exit code is 0 for a match, 1 for a divergence. In Rust tests, use
`rasl_parity::compare(&golden, &candidate, &Tolerance::default(), limit)`.

## Test coverage

`uv run python -m tools.parity.coverage` lists, per domain, how many Python tests have a Rust
test of the same name (with or without the `test_` prefix, or as `test-renames.txt` lists) in the domain's crate; `--missing <domain>` lists the rest.
