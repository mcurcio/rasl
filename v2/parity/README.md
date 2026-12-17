# Parity: checking the Rust port against Python

The Python runtime defines correct behaviour while rasl is ported to Rust. This folder holds
what it recorded, and `v2/rasl-parity` checks Rust output against it.

| Path | What | Written by |
|---|---|---|
| `golden/*.jsonl.gz` | Traces of the shipped configs (`family_room`, `hyperhdr`, `virtual`), 300 ticks each | `python -m tools.parity.goldens` |
| `golden/graphs/*.jsonl.gz` | Traces of one small graph per node type, 300 ticks each, plus `errors` (a node that fails every tick, under `max_consecutive_errors`) | the same |
| `golden/long/*.jsonl.gz` | The shipped configs run 12,000 ticks with every 40th tick recorded (`record_every`), for drift, cron minutes and stimulus phases | the same |
| `graphs/*.conf` | Those graphs. `ddp`, `sacn_send`, `lifx` and `govee` are the device-packet goldens | by hand |
| `run-rules.json` | The fixed values every trace uses: `t0`, the cron epoch, the sACN CID, the LIFX source id, the sACN stimulus. The Python tracer and the Rust writer both read it | by hand |
| `fixtures/stimulus.json` | Every packet the stimulus delivers over 610 ticks, decoded, for `rasl_parity::SacnStimulus` | `python -m tools.parity.stimulus_fixture` |
| `fixtures/rng.json` | numpy's `SeedSequence`, `PCG64` and `Generator` draws, for `rasl-signal::rng` | `python -m tools.parity.rng_fixture` |
| `schema.graphql` | The GraphQL schema the Python server serves (Strawberry's SDL) | `python -m tools.parity.sdl` |
| `test-exemptions.txt` | Python tests with no Rust counterpart, each with a reason, or moved to another crate (`deferred rasl-<crate>: ...`) | each stream, by hand |
| `test-map/<stream>.exemptions.txt`, `.renames.txt` | The same, kept by one stream so its lines are reviewed in its own PR | that stream |
| `test-renames.txt` | Python tests ported under other Rust names (a split test, a test in another crate, one of two tests sharing a name) | each stream, by hand |

Every generated file is regenerated only by its script, from the repository root with
`uv run`, and each script has `--check`, which exits 1 when the committed file is stale. A
golden changes only when Python's behaviour changes; regenerate it in the same commit.

## Trace format (version 1)

JSON Lines. The first row is the header. Then come the startup rows (`tick` -1: what starting
the graph produced), then per tick a `tick` row followed by the rows the tick produced, in the
order they happened, then the shutdown rows (`tick` equal to the tick count: what stopping the
graph produced, such as an sACN stream's termination packets). With `record_every` N > 1, only
ticks whose number is a multiple of N are written; the run itself is whole.

| `kind` | Fields |
|---|---|
| `header` | `format` (1), `config`, `ticks`, `record_every`, `t0`, `rates` (sink id to Hz), `order` (the plan's topological order), `cron_epoch`, `sacn_cid`, `lifx_source`, `stimulus`, `numpy`, `numpy_kernels`, `libc`, `machine`; a Rust trace adds `runtime: rust` |
| `tick` | `tick`, `t` (seconds since `t0`), `sinks` (the rate drivers due) |
| `frame` | `tick`, `t`, `node`, `io` (`out`: a frame the port published; `in`: a frame the input read), `port`, `topic`, `metadata`, `type` (Python payload class), `domain`, `layout` (attributes other than the array: a colour's `model` and `encoding`, a counter's `value` and `modulus`), `dtype`, `shape`, `data` |
| `packet` | `tick`, `t`, `proto` (`udp` or `tcp`), `dest` (`host:port`), `data` |
| `error` | `tick`, `t`, `node`, `error` (`Type: message`, Python's text) |

`data` is base64 of the bytes, little-endian, in the array's own dtype: `float32` stays
`float32`. A payload with no array (a counter) has `dtype`, `shape` and `data` null.
`rasl_parity::TraceWriter` writes this format from Rust; use it rather than writing rows by
hand, so a candidate's header carries the same run rules.

## How a trace is run

`tools/parity/trace.py` runs Python's own node host, executor and resources, with no wall
time and no network. A Rust candidate trace must be run the same way, with the values in
`run-rules.json`:

- **Clock.** Ticks come from the due times of the rate drivers from `t0`: a sink at `hz` is
  due at `n / hz`, sinks due at the same instant share a tick, and no tick is late or dropped.
  A node's last-run time is set to the current tick's time whenever it starts or restarts
  (after `max_consecutive_errors`), so its first `dt` is measured from then. A `cron` node's
  clock reads `cron_epoch + t` (naive local time); the epoch sits 5 seconds before a minute so
  the long runs cross many minutes.
- **Network.** Every socket a device opens records what it would send. sACN's CID and LIFX's
  source id are fixed (`sacn_cid`, `lifx_source`): Python's tracer patches `uuid4` and
  `secrets.randbits`; in Rust, call `rasl_devices::sacn::transport::fix_cid(Some(cid))` and
  `rasl_devices::lifx::fix_source(Some(n))` (process-wide) before the runtime starts. A Govee
  lamp's status query gets no answer.
- **Stimulus.** Before each tick, every universe a `SacnUniverse` receives gets the E1.31 data
  packets `rasl_parity::SacnStimulus` (Python: `SacnStimulus` in `trace.py`) makes for that
  tick, delivered through the receiver as real packets are. Two sources, A and B, each with
  its own CID, name, sequence counter and slot rule `(i * a + tick * b + universe * c) % 256`.
  The phases repeat every 300 ticks: 0-59 A at priority 100; 60-99 A at 100 and B at 150
  (B wins); 100-102 A goes on while B sends terminated packets; 103-119 A alone; 120-139 B is
  back; 140-279 A alone while B is silent without terminating, so the receiver drops B after
  its 2.5 s loss timeout (lazily, on A's next packet: tick 190 at 20 Hz); 280-299 nothing.
- **Kernels.** The tracer re-runs itself with numpy on its baseline float kernels
  (`NPY_DISABLE_CPU_FEATURES` set to every dispatched feature, `PYTHONHASHSEED=0`;
  `tools/parity/baseline.py`), so numpy calls the C library's maths, as Rust does, and a golden
  does not depend on the CPU it was made on. The header's `numpy_kernels` must say `baseline`;
  the comparer refuses a golden that does not.
  Matrix products go to OpenBLAS, which picks its own kernel by CPU (SkylakeX on AVX-512,
  Haswell on an AMD EPYC runner) and rounds differently with each, so the re-run also pins
  `OPENBLAS_CORETYPE=Prescott` (plain SSE3, no FMA) and `OPENBLAS_NUM_THREADS=1`; the header's
  `blas` records them (rasl-p8f).
- **glibc.** Goldens are generated on x86_64 glibc 2.39 (Ubuntu 24.04); the header's `libc`
  and `machine` say which, and the tracer refuses to run elsewhere without `--force`. glibc
  2.41 and later round `cbrtf`, `powf` and `atan2f` differently, by up to 5e-4 in colour maths
  (rasl-c3m), so regenerate, and run any parity CI job, on ubuntu-24.04. A Rust stream
  calling `cbrt`/`cbrtf` must use glibc's (see `rasl-color`).
- **Not traced:** frame timestamps; console output; logs other than a node's error.
  `SineSource` has no golden: it runs on its own wall-clock task.

## Recording a Rust trace

What a Rust trace covers: the tick body (push-slot intake, the pulls, the double-buffered
outputs, end-of-tick hooks) run inline, with the devices offline sending inside their pull or
end of tick. It does not cover the show thread's loop (its command queue, lateness, stats, the
bell relay) or the device I/O tasks and their mailboxes; that is rasl-s9t.
`rasl-app/tests/run.rs` checks that a config ticks on time on the show thread.

`rasl_parity::tracer` runs a config on the Rust runtime by the run rules: the show inline
(`ShowMode::Inline`) on a `SimClock`, with tokio's clock paused and moved to each tick (so a
node task's timer, such as a cron node's minute, wakes on the synthetic clock), and the
readers each tick's pulls marked woken before the next tick. Its seams change nothing until
set: `rasl_devices::net::set_offline` (packets recorded, fixed ids, devices send in the pull
or end of tick, sACN receivers without a socket), `rasl_nodes::effects::cron::set_wall_clock`
(the tracer adds `MINUTE_WAKE_MARGIN`, the cron task's wake after each minute, so it wakes on
the tick at the minute as Python's pull reads it), and the executor's `observer`. Its header
says `"runtime": "rust"`. Give the config as Python's tracer was given it, from the repository
root: the header names it as given.

```bash
v2/target/release/rasl-parity trace family_room.conf -o /tmp/family_room.jsonl
v2/target/release/rasl-parity trace family_room.conf --ticks 12000 --record-every 40 -o /tmp/long.jsonl
(cd v2 && cargo test --release -p rasl-parity --test rust_parity -- --ignored)   # every golden
```

A Rust error has no Python class name, so the test compares error rows without the golden's
`Type: ` prefix (rasl-v22d may give `NodeError` a kind). The Govee golden was recorded before
mcurcio/rasl PR 32, which the port follows, so its test compares the frames and the colours
sent rather than the packet bytes (rasl-p9g: regenerate it once PR 32 merges).

## Comparing

```bash
cd v2
cargo run -p rasl-parity -- parity/golden/family_room.jsonl.gz /tmp/family_room.jsonl
```

The headers must agree on `format`, `config`, `order`, `rates`, `ticks`, `t0`,
`record_every` and `stimulus`. Within a tick (and the startup and shutdown blocks), frames are
matched by `(node, io, port)` and packets by destination, in order. `float32` values match
within 4 ULP or 1e-6 absolute, whichever is looser; `float64` within 1e-12 absolute. A NaN
matches any NaN and an infinity only the same infinity, never a finite value. Integers, bools,
packet bytes, topics, metadata, layouts, shapes, error text, and whether a frame has data at
all, match exactly. The first divergence is printed with its tick, node, port, index and both
values; the exit code is 0 for a match, 1 for a divergence, 2 for an unreadable trace. In Rust
tests, use `rasl_parity::compare(&golden, &candidate, &Tolerance::default(), limit)`.

CI's `parity` job (`.github/workflows/ci.yml`, ubuntu-24.04) runs every `--check` above and
prints the coverage table. It is non-blocking until the Rust port is the real target (owner,
2026-12-17); a stream adding a parity check adds its step there.

## Test coverage

`uv run python -m tools.parity.coverage` lists, per domain, how many Python tests have a Rust
test of the same name (with or without the `test_` prefix) in the domain's crate, how many are
exempt, deferred to another crate, or missing; `--missing <domain>` lists the rest and
`--fail` exits 1 while any is missing or deferred. A `#[ignore]`d Rust test does not count.
When two Python tests of a domain share a name, neither counts by name: give each a
`test-renames.txt` line naming its Rust test, with its inline module if needed
(`duration::test_anything_else_is_refused`). A rename may name another crate
(`rasl-config::test_x`), and an exemption whose reason starts `deferred rasl-<crate>:` counts
once that crate has the same-named test.
