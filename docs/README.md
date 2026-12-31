# rasl documentation

rasl is a real-time lighting engine. You describe a graph of nodes (sources, effects, color conversions and
outputs) in a config file, and the `rasl` command runs it, reloading when the file changes. This page says where each topic is documented.

## Where each topic is documented

Most of the user documentation is in the repository's [README](../README.md):

| Topic | Where |
|---|---|
| Installing from source, and the container image and its settings | [README: Installation](../README.md#installation), [Container](../README.md#container) |
| A first config, validated and run | [README: Quick start](../README.md#quick-start) |
| The config file: the `graph` block, `node`, `connect`, slices, the `ui` block | [README: Configuration](../README.md#configuration) |
| The config syntax itself (knobly: `@set`, `@snippet`, `@use`, `@include`) | [knobly language reference](https://mcurcio.github.io/knobly/language/) |
| The built-in node types | [README: Node types](../README.md#node-types) |
| Every node type's settings, with types, defaults and sink examples | [nodes.md](nodes.md) |
| Units: fractions 0 to 1, hue in turns; binned tables, slots and the hue table | [nodes.md: Units](nodes.md#units), [Bins, slots and hue tables](nodes.md#bins-slots-and-hue-tables) |
| Writing a node type of your own, and registering it | [writing-nodes.md](writing-nodes.md) |
| The shape a node should take: the design rules | [writing-nodes.md: Designing a node](writing-nodes.md#designing-a-node) |
| Generic nodes, and a domain's meaning as a shipped graph type | [writing-nodes.md: Generic nodes and domain graphs](writing-nodes.md#generic-nodes-and-domain-graphs) |
| Adding a payload type: its invariant, coercion and layout | [writing-nodes.md: Designing a payload type](writing-nodes.md#designing-a-payload-type) |
| Testing a node, a payload type and a graph type | [writing-nodes.md: Testing a node and a graph type](writing-nodes.md#testing-a-node-and-a-graph-type) |
| The `rasl` command and its flags | [README: Command line](../README.md#command-line) |
| The dashboard, GraphQL at `/graphql` and `GET /health` | [README: Web UI and API](../README.md#web-ui-and-api), and the full reference in [web-api.md](web-api.md) |
| What each node costs, its errors, and the frames a sink skips: the Prometheus metrics at `GET /metrics` | [metrics.md](metrics.md) |
| What a config change does to a running graph | [README: Live reload](../README.md#live-reload) |
| The repository layout, the checks, building the image, branches and releases | [CONTRIBUTING.md](../CONTRIBUTING.md) |
| The crates and the contracts between them | [architecture.md](architecture.md) |
| The golden traces the engine is held to | [parity/README.md](../parity/README.md) |
| Reporting a vulnerability, and what to know before exposing rasl on a network | [SECURITY.md](../SECURITY.md) |

The doc comments in `crates/` are the detailed reference for the code: every public item has one
(`cargo doc --workspace --no-deps --open`). For writing a config, use [nodes.md](nodes.md). The web UI has
its own README: [web/README.md](../web/README.md).
