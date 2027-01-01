# Contributing to rasl

Thanks for helping. This page explains how the repository is laid out, how to set up a checkout, which checks
must pass, and how a change lands. If you are an AI coding agent, read [AGENTS.md](AGENTS.md) first; it adds the
rules agents follow on top of this page.

## Reporting a bug or asking for something

Open an [issue](https://github.com/mcurcio/rasl/issues). For a bug, include:

- the version (`rasl --version`) or the container image tag;
- how you run rasl (a binary built from a checkout, or the container);
- the smallest config that shows the problem;
- the full error, including the `file:line:col` location when there is one;
- what you expected, and what happened instead.

Report a security problem privately, not in an issue: see [SECURITY.md](SECURITY.md).

## Layout

rasl is a Cargo workspace. Its web UI is a separate TypeScript package.

| Path | What it is |
|---|---|
| `Cargo.toml`, `Cargo.lock` | The workspace: its members, shared dependencies, lints and profiles |
| `rust-toolchain.toml` | The Rust release everyone builds with; rustup installs it on first use |
| `crates/` | The crates, one per domain (below) |
| `xtask/` | The repository's own tasks, run as `cargo xtask <task>` (`cargo xtask --help`) |
| `web/` | The web UI (React, TypeScript, Vite), which the server serves at `/` |
| `docker/`, `Dockerfile` | The container image: entrypoint, smoke test, and the starter config it seeds |
| `docs/` | Reference documentation ([docs/README.md](docs/README.md)) |
| `examples/` | Example configs. `virtual.conf` is the one the image smoke test uses; `picture_palette.conf` carries out the main colors of the `color-theory` skill. Tests keep them all loading |
| `parity/` | Golden traces recorded from the retired Python runtime, which the engine is held to ([parity/README.md](parity/README.md)) |
| `.beads/` | The issue tracker the maintainers' agents use (`bd`); `issues.jsonl` is its shared copy |

### The crates

| Crate | What it owns |
|---|---|
| `rasl-units` | `Duration` and `Frequency`, the typed quantities in node settings |
| `rasl-signal` | What flows between nodes: frames, matrix, bool and counter payloads, the payload registry, random numbers |
| `rasl-color` | Color models, conversions and color payloads |
| `rasl-graph` | The node contract (`Node`, `NodeType`, ports), the plan builder and `ExecutionPlan` |
| `rasl-runtime` | Running a plan: the show thread, clocks, plan updates, node events |
| `rasl-nodes` | The built-in nodes: effects, color, debug, literal |
| `rasl-devices` | One module per protocol: `sacn`, `ddp`, `lifx`, `govee`, and MQTT with Home Assistant |
| `rasl-config` | The config language on top of [knobly](https://github.com/mcurcio/knobly): node and connect directives, building the graph, the shipped graph types (`shipped/`), the watch, reload and the editor |
| `rasl-preview` | The editor's preview: a headless run of a draft at chosen show times |
| `rasl-app` | The `rasl` and `rasl-healthcheck` binaries, the engine that puts the crates together, the web server (GraphQL and `GET /health`) |
| `rasl-parity` | The golden-trace tracer and comparer |

They depend on each other in one direction only. A crate may depend only on the crates on the lines below its
own, and crates on the same line may not depend on each other:

```text
app
preview
config
runtime | nodes | devices
graph | color
signal
units
```

`crates/rasl-app/tests/layers.rs` checks it (`rasl-parity` sits above `app`, and `xtask` uses no crate). A
dependency that breaks it fails the tests: move the code instead of adding an exception. The config language
reaches nodes only through the node registry: `rasl-config` does not depend on `rasl-nodes` or `rasl-devices`
(only its tests do). Only `crates/rasl-config/src/load.rs` names knobly.
[docs/architecture.md](docs/architecture.md) describes the contracts between the crates.

## Setting up

rasl needs [rustup](https://rustup.rs/), which installs the toolchain `rust-toolchain.toml` pins, and `python3`,
which knobly's build script runs. From the repository root:

```bash
cargo build
```

The web UI needs the Node version in `web/.nvmrc` (24) and pnpm 8.12.0, the version in `packageManager` in
`web/package.json`, through corepack:

```bash
cd web && corepack enable && pnpm install
```

You only need it if you change something in `web/`, or want a binary built from the checkout to serve the page
(`pnpm build` writes it to `web/dist`).

## Checks

CI ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)) runs on every pull request and on pushes to `alpha`,
`beta` and `main`. It runs these steps, and all of them must pass. Run the ones for the parts you changed before
you open a pull request.

Rust, from the repository root:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings   # missing docs included
cargo test --workspace --locked
cargo test --release --locked -p rasl-parity --test rust_parity -- --ignored   # the golden traces
cargo xtask cost   # what nesting graphs costs, counted by Valgrind (needs valgrind)
```

The web UI, in `web/`:

```bash
pnpm install --frozen-lockfile
pnpm typecheck
pnpm test
pnpm build
pnpm e2e   # the editor in Chromium against target/release/rasl (cargo build --release first)
```

The image workflow ([`.github/workflows/image.yml`](.github/workflows/image.yml)) also runs on a pull request that
changes the `Dockerfile`, `.dockerignore`, `docker/`, the workspace, `web/` or the workflow itself. It builds the
image and smoke-tests it (see [The container image](#the-container-image)).

## Doc comments

Every public item has a doc comment: the workspace lints warn on a missing one (`missing_docs`), and CI's clippy
step turns warnings into errors. Tests are exempt: a test's name says what it checks.

Say what the code does, in which units and shapes, what it returns and what errors it gives. Do not restate the
name. The built-in nodes are good examples: see `crates/rasl-nodes/src/effects/smooth.rs`.

## Writing a node

[docs/writing-nodes.md](docs/writing-nodes.md) explains how to write a node type: its settings and ports, what
it does on each tick, its lifecycle, and how it registers. A node added to this repository goes in the crate that
owns its domain (see [The crates](#the-crates)), follows the doc comment rule above, and gets tests beside it.

## The container image

The image is built from the `Dockerfile` on Ubuntu 24.04 (glibc 2.39, the golden traces' C library): the `rasl`
and `rasl-healthcheck` binaries and the built web UI. The image workflow pushes it to `ghcr.io/mcurcio/rasl`,
tagged `sha-<commit>`, on every push to `alpha`, and CI's release job pushes it with version and channel tags
(see [Branches and releases](#branches-and-releases)). It is the only release package: rasl is not on crates.io.

To build it and run a short version of the workflow's smoke test locally:

```bash
docker build -t rasl:smoke .
docker run -d --name smoke -p 8080:8080 -v "$PWD/examples/virtual.conf:/config/rasl.conf:ro" \
    rasl:smoke /config/rasl.conf --api-host 0.0.0.0 --api-port 8080
curl -fsS http://127.0.0.1:8080/health
curl -fsS -H 'content-type: application/json' -d '{"query":"{health{status}}"}' \
    http://127.0.0.1:8080/graphql
docker rm -f smoke
```

`/health` should answer with `"status":"ok"`. The full smoke test, `docker/smoke-test.sh rasl:smoke` (which
`image.yml` and the release job run), also checks that rasl runs as
the default user 1000 and not as root, that an empty volume is seeded with a starter config owned by `PUID` and
`PGID`, and that the image runs as another user with a read-only root and no capabilities.

The container's settings (`PUID`, `PGID`, `UMASK`, `TZ`, `RASL_PORT` and the MQTT variables) are described in
[README.md](README.md#container).

## Branches and releases

The three long-lived branches are release channels. Changes flow in one direction:
`alpha` → `beta` → `main`.

| Branch | Role | Releases |
|---|---|---|
| `alpha` | The default branch. All development happens here | Alpha prereleases |
| `beta` | Takes merges from `alpha` when it is ready to stabilise | Beta prereleases |
| `main` | Takes merges from `beta` | Stable releases |

Fork your branch from `alpha`, and open your pull request against `alpha`. The owner reviews and merges it, and
promotes `alpha` to `beta` and `beta` to `main`. Never base work on `beta` or `main`, and never open a pull
request against them.

Releases are automatic. On every push to `alpha`, `beta` or `main`, once CI's checks pass for that commit,
the `release` job of `.github/workflows/ci.yml` runs [semantic-release](https://semantic-release.gitbook.io/):
it computes the next [Semantic Versioning](https://semver.org/)
version from the Conventional Commits below since that channel's last release, tags the commit, writes a GitHub
Release with notes, and publishes the container image:

| Branch | Version | Image tags |
|---|---|---|
| `alpha` | `X.Y.Z-alpha.N` | `X.Y.Z-alpha.N`, `alpha` |
| `beta` | `X.Y.Z-beta.N` | `X.Y.Z-beta.N`, `beta` |
| `main` | `X.Y.Z` | `X.Y.Z`, `X.Y`, `X`, `latest` |

A `fix:` makes a patch release and a `feat:` a minor one. While rasl is 0.x, a breaking change (`!` or
`BREAKING CHANGE:`) also makes a minor release; going to 1.0.0 is a deliberate change to `.releaserc.json`.
Commits like `docs:`, `chore:` and `ci:` release nothing. Every push to `alpha` also publishes
`sha-<commit>`, which deployments can pin.

## Commits and pull requests

- Commit messages follow [Conventional Commits](https://www.conventionalcommits.org/): `feat:`, `fix:`, `docs:`,
  `ci:`, `chore:`, with an optional scope (`fix(color): ...`) and `!` for a breaking change (`feat(color)!: ...`).
- Keep a pull request to one change. File an issue for anything else you notice.
- Say in the pull request if the change alters how a node, a config directive, the runtime or an API behaves,
  even when the tests still pass. Renames and changes of behaviour are agreed with the owner first, in an issue:
  rasl does not keep old names or compatibility paths.
- The [pull request template](.github/pull_request_template.md) asks what changed, why, the impact on behaviour,
  and how to check it.

## License

rasl is released under the [MIT License](LICENSE). By contributing, you agree that your contributions are licensed under it.
