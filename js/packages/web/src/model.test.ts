import { describe as group, expect, it } from "vitest";

import type { ConfigEdge, ConfigGraph, ConfigNode, Edit, InnerGraph, NodeMetrics, PayloadType, Port } from "./api";
import {
  accepts,
  changeOf,
  connectEdit,
  expandInPlace,
  graphTypeSchema,
  nextId,
  parseRef,
  queue,
  requiredSettings,
  rollUp,
  stage,
  Statuses,
} from "./model";

const port = (name: string, isDefault = true): Port => ({
  name,
  types: ["matrix"],
  minCount: null,
  maxCount: null,
  components: null,
  default: isDefault,
  refuses: [],
  requiredComponents: null,
});

const BASE: ConfigGraph = {
  path: "rasl.conf",
  version: "v1",
  editable: true,
  error: null,
  nodes: [
    {
      id: "wave",
      type: "Waveform",
      place: { path: "rasl.conf", line: 2 },
      locked: null,
      values: "",
      use: null,
      settings: [],
      inputs: [],
      outputs: [port("out")],
      error: null,
      planNodes: ["wave"],
      frame: null,
      within: null,
      inner: null,
    },
    {
      id: "sink",
      type: "ConsoleSink",
      place: { path: "rasl.conf", line: 3 },
      locked: null,
      values: "",
      use: null,
      settings: [],
      inputs: [port("dmx")],
      outputs: [],
      error: null,
      planNodes: ["sink"],
      frame: null,
      within: null,
      inner: null,
    },
  ],
  edges: [
    {
      target: "sink",
      source: "wave",
      port: null,
      sourceNode: "wave",
      sourcePort: "out",
      targetPort: "dmx",
      repeat: null,
      repeatUntil: null,
      place: { path: "rasl.conf", line: 4 },
      locked: null,
    },
  ],
  frames: [],
  graphTypes: [],
  clockSources: [],
};

group("parseRef", () => {
  it("reads node, port and either slice position", () => {
    expect(parseRef("hue.out[0~3]")).toEqual({ node: "hue", port: "out", sliceStart: 0, sliceEnd: 3 });
    expect(parseRef("hue[2~]")).toEqual({ node: "hue", port: null, sliceStart: 2, sliceEnd: null });
    expect(parseRef("not a ref")).toBeUndefined();
  });
});

group("stage", () => {
  it("shows an added node with its previewed ports and its connection", () => {
    const edits: Edit[] = [
      { addNode: { type: "ConsoleSink", id: "debug", values: "", settings: [] } },
      { connect: { source: "wave", target: "debug", port: null, repeat: null, repeatUntil: null } },
    ];
    const previews = new Map([["debug", { ...BASE.nodes[1]!, id: "debug" }]]);
    const staged = stage(BASE, edits, previews);
    expect(staged.nodes.find((n) => n.id === "debug")?.status).toBe(Statuses.Added);
    const edge = staged.edges.find((e) => e.target === "debug");
    expect(edge).toMatchObject({ status: Statuses.Added, sourcePort: "out", targetPort: "dmx" });
  });

  it("draws an added node in the frame it is added in", () => {
    const edits: Edit[] = [
      { addNode: { type: "Waveform", id: "extra", values: "", settings: [], frame: "/c/a.conf" } },
      { addNode: { type: "Waveform", id: "more", values: "", settings: [] } },
    ];
    const staged = stage(BASE, edits, new Map());
    expect(staged.nodes.map((n) => [n.id, n.frame])).toEqual([
      ["wave", null],
      ["sink", null],
      ["extra", "/c/a.conf"],
      ["more", null],
    ]);
  });

  it("marks a removed node and its connections removed", () => {
    const staged = stage(BASE, [{ removeNode: { id: "wave" } }], new Map());
    expect(staged.nodes.find((n) => n.id === "wave")?.status).toBe(Statuses.Removed);
    expect(staged.edges[0]?.status).toBe(Statuses.Removed);
  });

  it("follows a rename into the connections that read the node", () => {
    const staged = stage(BASE, [{ renameNode: { id: "wave", newId: "hue" } }], new Map());
    expect(staged.nodes[0]).toMatchObject({ id: "hue", renamedFrom: "wave", status: Statuses.Renamed });
    expect(staged.edges[0]).toMatchObject({ source: "hue", sourceNode: "hue", key: "sink|hue|" });
  });
});

group("queue", () => {
  it("cancels a queued connect instead of disconnecting it", () => {
    const connect: Edit = { connect: { source: "wave", target: "sink", port: "dmx", repeat: null, repeatUntil: null } };
    expect(queue([connect], { disconnect: { source: "wave", target: "sink", port: "dmx" } })).toEqual([]);
  });

  it("drops a queued node and its queued connections when it is removed", () => {
    const edits: Edit[] = [
      { addNode: { type: "ConsoleSink", id: "debug", values: "", settings: [] } },
      { connect: { source: "wave", target: "debug", port: null, repeat: null, repeatUntil: null } },
    ];
    expect(queue(edits, { removeNode: { id: "debug" } })).toEqual([]);
  });

  it("folds a change to a node added in the batch into the add", () => {
    const add: Edit = {
      addNode: { type: "ConsoleSink", id: "debug", values: "", settings: [{ key: "fps", values: "1" }] },
    };
    let edits = queue([add], { setSetting: { node: "debug", key: "fps", values: "4", index: 0, scope: "line" } }, BASE);
    edits = queue(edits, { setSetting: { node: "debug", key: "max_channels", values: "3", index: 0, scope: "line" } });
    edits = queue(edits, { setNodeValues: { node: "debug", values: "x" } });
    expect(edits).toEqual([
      {
        addNode: {
          type: "ConsoleSink",
          id: "debug",
          values: "x",
          settings: [
            { key: "fps", values: "4" },
            { key: "max_channels", values: "3" },
          ],
        },
      },
    ]);
    expect(queue(edits, { removeSetting: { node: "debug", key: "fps", index: 0 } })).toEqual([
      { addNode: { type: "ConsoleSink", id: "debug", values: "x", settings: [{ key: "max_channels", values: "3" }] } },
    ]);
  });

  it("drops a queued disconnect when the saved connection is made again", () => {
    const disconnect: Edit = { disconnect: { source: "wave", target: "sink", port: null } };
    const connect: Edit = { connect: { source: "wave", target: "sink", port: null, repeat: null, repeatUntil: null } };
    expect(queue([disconnect], connect, BASE)).toEqual([]);
    // With another repeat it is a change of its own
    expect(queue([disconnect], { connect: { ...connect.connect, repeat: 2 } }, BASE)).toHaveLength(2);
  });

  it("drops the renames when a node is renamed back, naming it by its saved name again", () => {
    const edits: Edit[] = [
      { renameNode: { id: "wave", newId: "hue" } },
      { setSetting: { node: "hue", key: "fps", values: "4", index: 0, scope: "line" } },
      { renameNode: { id: "hue", newId: "tone" } },
      { connect: { source: "tone.out", target: "sink", port: null, repeat: null, repeatUntil: null } },
    ];
    expect(queue(edits, { renameNode: { id: "tone", newId: "wave" } }, BASE)).toEqual([
      { setSetting: { node: "wave", key: "fps", values: "4", index: 0, scope: "line" } },
      { connect: { source: "wave.out", target: "sink", port: null, repeat: null, repeatUntil: null } },
    ]);
    // Renamed onward, the renames stay
    expect(queue(edits, { renameNode: { id: "tone", newId: "other" } }, BASE)).toHaveLength(5);
  });
});

group("connectEdit", () => {
  it("leaves default ports out of the text", () => {
    const [wave, sink] = stage(BASE, [], new Map()).nodes;
    expect(connectEdit(wave!, "out", sink!, "dmx")).toEqual({
      connect: { source: "wave", target: "sink", port: null, repeat: null, repeatUntil: null },
    });
  });
});

group("nextId", () => {
  it("numbers the snake-cased type past taken ids", () => {
    expect(nextId("ConsoleSink", new Set(["console_sink_1"]))).toBe("console_sink_2");
  });
});

group("settings", () => {
  it("stages a queued value on its line and marks the node changed", () => {
    const base: ConfigGraph = {
      ...BASE,
      nodes: [
        {
          ...BASE.nodes[0]!,
          settings: [
            { key: "fps", index: 0, values: "30", written: "$rate", locked: null, definition: null, hasBlock: false },
          ],
        },
        BASE.nodes[1]!,
      ],
    };
    const staged = stage(
      base,
      [{ setSetting: { node: "wave", key: "fps", values: "60", index: 0, scope: "definition" } }],
      new Map(),
    );
    const wave = staged.nodes[0]!;
    expect(wave.status).toBe(Statuses.Changed);
    expect(wave.settings[0]?.queued).toEqual({ values: "60", scope: "definition" });
  });

  it("keeps only the last queued value for a line", () => {
    const first: Edit = { setSetting: { node: "wave", key: "fps", values: "1", index: 0, scope: "line" } };
    const second: Edit = { setSetting: { node: "wave", key: "fps", values: "2", index: 0, scope: "line" } };
    expect(queue([first], second)).toEqual([second]);
  });

  it("drops a queued value set back to the saved one, for a line and for a node's values", () => {
    const base: ConfigGraph = {
      ...BASE,
      nodes: [
        {
          ...BASE.nodes[0]!,
          values: "a",
          settings: [
            { key: "fps", index: 0, values: "30", written: "30", locked: null, definition: null, hasBlock: false },
          ],
        },
        BASE.nodes[1]!,
      ],
    };
    const set: Edit = { setSetting: { node: "wave", key: "fps", values: "60", index: 0, scope: "line" } };
    expect(queue([set], { setSetting: { ...set.setSetting, values: "30" } }, base)).toEqual([]);
    const values: Edit = { setNodeValues: { node: "wave", values: "b" } };
    expect(queue([values], { setNodeValues: { node: "wave", values: "c" } }, base)).toEqual([
      { setNodeValues: { node: "wave", values: "c" } },
    ]);
    expect(queue([values], { setNodeValues: { node: "wave", values: "a" } }, base)).toEqual([]);
  });
});

group("changeOf", () => {
  it("words each edit by its change kind", () => {
    expect(
      changeOf({ addNode: { type: "ConsoleSink", id: "debug", values: "", settings: [{ key: "fps", values: "1" }] } }),
    ).toEqual({ change: "added", label: "debug", detail: "node ConsoleSink · fps 1" });
    expect(changeOf({ disconnect: { source: "wave", target: "sink", port: "dmx" } })).toEqual({
      change: "removed",
      label: "wave → sink.dmx",
      detail: "connection",
    });
    expect(changeOf({ renameNode: { id: "a", newId: "b" } }).change).toBe("renamed");
    expect(changeOf({ setSetting: { node: "wave", key: "fps", values: "4", index: 1, scope: "definition" } })).toEqual({
      change: "changed",
      label: "wave.fps[1]",
      detail: "4 (at its definition)",
    });
  });
});

group("accepts", () => {
  // Shaped as the server serves them (`payloadTypes`, `previewNode`): tests/app/server/test_editor_api.py pins the facts
  // these rest on (a colour model takes a plain matrix only retyped, levels are no colour, Lift's union, Color's refuses)
  const LIGHT = ["color:srgb", "color:linear", "color:rec709_rgb_prime", "color:oklab", "color:oklch"];
  const COLORS = [...LIGHT, "color:hsbk"];
  const model = (name: string, components = 3): PayloadType => ({
    name,
    components,
    takes: [name],
    coercesFrom: ["array", "matrix", "color"],
  });
  const types = new Map<string, PayloadType>([
    [
      "matrix",
      {
        name: "matrix",
        components: null,
        takes: ["matrix", "bool", "levels", "color", ...COLORS],
        coercesFrom: ["array"],
      },
    ],
    ["bool", { name: "bool", components: null, takes: ["bool"], coercesFrom: ["array", "matrix"] }],
    ["levels", { name: "levels", components: null, takes: ["levels"], coercesFrom: ["array", "matrix"] }],
    ["color", { name: "color", components: 3, takes: ["color", ...COLORS], coercesFrom: ["array", "matrix"] }],
    ...LIGHT.map((name) => [name, model(name)] as const),
    ["color:hsbk", model("color:hsbk", 4)],
  ]);
  const out = (type: string, components: number | null = null): Port => ({ ...port("out"), types: [type], components });
  const input = (portTypes: readonly string[], more: Partial<Port> = {}): Port => ({
    ...port("in"),
    types: portTypes,
    ...more,
  });
  const lift = input(LIGHT, { components: 3 });
  const color = input(["matrix"], { refuses: ["levels"] });
  const lifxSink = input(["color"], { components: 3 });
  const matrixPorts = { DdpSink: input(["matrix"]), SacnUniverse: input(["matrix"]), Math: input(["matrix"]) };

  it("takes a more general type retyped, and a known width only when it matches", () => {
    expect(accepts(out("matrix"), input(["bool"]), types)).toBe(true);
    expect(accepts(out("matrix", 4), input(["color:hsbk"]), types)).toBe(true);
    expect(accepts(out("matrix", 1), input(["color:hsbk"]), types)).toBe(false);
  });

  it("refuses a type outside the chain", () => {
    expect(accepts(out("color:hsbk"), input(["bool"]), types)).toBe(false);
  });

  it("refuses a plain matrix at Lift, whose colour types cannot all be its model", () => {
    expect(accepts(out("matrix"), lift, types)).toBe(false);
    expect(accepts(out("matrix", 3), lift, types)).toBe(false);
  });

  it("takes each of Lift's models as it is", () => {
    expect(accepts(out("color:oklab", 3), lift, types)).toBe(true);
    for (const name of LIGHT) expect(accepts(out(name, 3), lift, types)).toBe(true);
    expect(accepts(out("color:hsbk", 4), lift, types)).toBe(false);
  });

  it("refuses ColorCorrection's levels at Color, which would label them with its model, and at every colour port", () => {
    expect(accepts(out("levels"), color, types)).toBe(false);
    expect(accepts(out("levels"), lift, types)).toBe(false);
    expect(accepts(out("levels"), lifxSink, types)).toBe(false);
  });

  it("takes levels at a port of plain matrices (DdpSink, SacnUniverse, Math)", () => {
    for (const port of Object.values(matrixPorts)) expect(accepts(out("levels"), port, types)).toBe(true);
  });

  it("takes a plain matrix at Color, which labels raw numbers with its model", () => {
    expect(accepts(out("matrix"), color, types)).toBe(true);
    expect(accepts(out("matrix", 4), color, types)).toBe(true);
  });

  it("takes a colour of any model at LifxSink, whatever its width", () => {
    for (const name of COLORS) expect(accepts(out(name, name === "color:hsbk" ? 4 : 3), lifxSink, types)).toBe(true);
    expect(accepts(out("color", 3), lifxSink, types)).toBe(true);
    expect(accepts(out("matrix", 3), lifxSink, types)).toBe(true);
    expect(accepts(out("matrix", 4), lifxSink, types)).toBe(false);
  });

  it("refuses a source of a known width other than the port's own", () => {
    const parts = input(["matrix"], { requiredComponents: 1 });
    expect(accepts(out("matrix", 1), parts, types)).toBe(true);
    expect(accepts(out("matrix", 3), parts, types)).toBe(false);
    expect(accepts(out("matrix"), parts, types)).toBe(true);
  });
});

group("rollUp", () => {
  const metrics = (nodeId: string, lastError: string | null, successRate = 1): NodeMetrics => ({
    nodeId,
    successRate,
    avgExecutionTimeMs: 2,
    lastError,
    handleCount: nodeId.length,
  });

  it("marks a node of a graph type failing when one inner node has an error", () => {
    const live = new Map([
      ["left/receive", metrics("left/receive", null)],
      ["left/smooth", metrics("left/smooth", "boom", 0.5)],
    ]);
    expect(rollUp(live, ["left/receive", "left/smooth"])).toEqual({
      nodeId: "left",
      successRate: 0.5,
      avgExecutionTimeMs: 4,
      lastError: "boom",
      handleCount: "left/receive".length,
    });
  });

  it("is a plain node's own metrics, and undefined before any arrive", () => {
    const wave = metrics("wave", null);
    expect(rollUp(new Map([["wave", wave]]), ["wave"])).toBe(wave);
    expect(rollUp(new Map(), ["left/receive", "left/smooth"])).toBeUndefined();
  });

  it("keeps the saved node's plan ids on its card, and gives an added node its own id", () => {
    const staged = stage(BASE, [{ addNode: { type: "Waveform", id: "extra", values: "", settings: [] } }], new Map());
    expect(staged.nodes.map((n) => n.planNodes)).toEqual([["wave"], ["sink"], ["extra"]]);
  });
});

/** A saved node as the API gives it. */
const configNode = (id: string, type: string, extra: Partial<ConfigNode> = {}): ConfigNode => ({
  id,
  type,
  place: { path: "rasl.conf", line: 1 },
  locked: null,
  values: "",
  use: null,
  settings: [],
  inputs: [port("in")],
  outputs: [port("out")],
  error: null,
  planNodes: [id],
  frame: null,
  within: null,
  inner: null,
  ...extra,
});

const configEdge = (source: string, sourcePort: string, target: string, targetPort: string): ConfigEdge => ({
  target,
  source,
  port: null,
  sourceNode: source,
  sourcePort,
  targetPort,
  repeat: null,
  repeatUntil: null,
  place: { path: "rasl.conf", line: 1 },
  locked: null,
});

/** The inner graph of a node `id` of a type `Fade { input level; node Smooth smooth; output out smooth.output; }`. */
const fadeInner = (id: string): InnerGraph => ({
  nodes: [
    configNode(`${id}/level`, "input", { within: id }),
    configNode(`${id}/smooth`, "Smooth", {
      within: id,
      inputs: [port("input")],
      outputs: [port("output")],
      locked: `is inside ${id} (graph type Fade): edit the type's graph`,
    }),
  ],
  edges: [configEdge(`${id}/level`, "out", `${id}/smooth`, "input")],
  ports: [
    { within: id, kind: "INPUT", name: "level", node: `${id}/level`, port: "in" },
    { within: id, kind: "OUTPUT", name: "out", node: `${id}/smooth`, port: "output" },
  ],
});

const TYPED: ConfigGraph = {
  ...BASE,
  nodes: [
    configNode("wave", "Waveform"),
    configNode("near", "Fade", {
      inputs: [port("level")],
      planNodes: ["near/level", "near/smooth"],
      frame: "room",
      inner: fadeInner("near"),
    }),
    configNode("far", "Fade", { inputs: [port("level")], inner: fadeInner("far") }),
    configNode("sink", "ConsoleSink"),
  ],
  edges: [
    configEdge("wave", "out", "near", "level"),
    configEdge("wave", "out", "far", "level"),
    configEdge("near", "out", "sink", "in"),
  ],
};

group("expandInPlace", () => {
  it("re-ends an outer edge read through output out on the inner node out goes through", () => {
    const staged = stage(TYPED, [], new Map());
    const { graph, groups } = expandInPlace(staged, TYPED, new Set(["near"]));
    const intoSink = graph.edges.find((e) => e.target === "sink");
    expect(intoSink).toMatchObject({ sourceNode: "near/smooth", sourcePort: "output", target: "sink" });
    // And one into it, on the inner node its input goes through
    const intoNear = graph.edges.find((e) => e.target.startsWith("near"));
    expect(intoNear).toMatchObject({ sourceNode: "wave", target: "near/level", targetPort: "in" });
    expect(graph.edges.find((e) => e.target === "near/smooth")).toMatchObject({
      sourceNode: "near/level",
      sourcePort: "out",
      targetPort: "input",
    });
    // The node's card becomes a group, in its frame, around its own inner cards
    expect(groups).toEqual([
      { id: "near", label: "near", parent: "room", folded: false, members: ["near/level", "near/smooth"] },
    ]);
    expect(graph.nodes.map((n) => n.id)).toEqual(["wave", "near/level", "near/smooth", "far", "sink"]);
    expect(graph.nodes.find((n) => n.id === "near/smooth")).toMatchObject({ within: "near", planNodes: ["near/smooth"] });
  });

  it("expands one node, not every node of its type", () => {
    const { graph } = expandInPlace(stage(TYPED, [], new Map()), TYPED, new Set(["far"]));
    expect(graph.nodes.map((n) => n.id)).toEqual(["wave", "near", "far/level", "far/smooth", "sink"]);
    expect(graph.edges.find((e) => e.target === "sink")?.sourceNode).toBe("near");
    expect(graph.nodes.find((n) => n.id === "near")?.expandable).toBe(true);
  });

  it("expands an inner node of a graph type by the same set, following a port further in", () => {
    const pair: InnerGraph = {
      nodes: [
        configNode("pair/first", "Fade", { within: "pair", inputs: [port("level")] }),
        ...fadeInner("pair/first").nodes,
      ],
      edges: fadeInner("pair/first").edges,
      ports: [
        ...fadeInner("pair/first").ports,
        { within: "pair", kind: "OUTPUT", name: "out", node: "pair/first", port: "out" },
      ],
    };
    const base: ConfigGraph = {
      ...BASE,
      nodes: [configNode("pair", "Pair", { inner: pair }), configNode("sink", "ConsoleSink")],
      edges: [configEdge("pair", "out", "sink", "in")],
    };
    const staged = stage(base, [], new Map());
    const folded = expandInPlace(staged, base, new Set(["pair"]));
    expect(folded.graph.nodes.map((n) => [n.id, n.expandable])).toEqual([
      ["pair/first", true],
      ["sink", false],
    ]);
    expect(folded.graph.edges).toHaveLength(1);
    expect(folded.graph.edges[0]).toMatchObject({ sourceNode: "pair/first", sourcePort: "out" });

    const open = expandInPlace(staged, base, new Set(["pair", "pair/first"]));
    expect(open.groups.map((g) => [g.id, g.parent, g.members])).toEqual([
      ["pair", null, []],
      ["pair/first", "pair", ["pair/first/level", "pair/first/smooth"]],
    ]);
    expect(open.graph.edges.find((e) => e.target === "sink")).toMatchObject({
      sourceNode: "pair/first/smooth",
      sourcePort: "output",
    });
  });
});

group("required settings (rasl-e1a.13)", () => {
  it("reads a built-in type's schema and a graph type's params by one rule", () => {
    expect([...requiredSettings({ properties: { level: {}, measure: {} }, required: ["id", "level"] })]).toEqual([
      "id",
      "level",
    ]);
    expect(requiredSettings(null).size).toBe(0);
    const place = { path: "rasl.conf", line: 2 };
    const gate = graphTypeSchema({
      name: "Gate",
      place,
      locked: null,
      params: [
        { name: "lvl", targets: [{ node: "th", key: "level" }], place, locked: null, required: true },
        { name: "how", targets: [{ node: "th", key: "measure" }], place, locked: null, required: false },
        {
          name: "ms",
          targets: [
            { node: "a", key: "min_saturation" },
            { node: "b", key: "min_saturation" },
          ],
          place,
          locked: null,
          required: false,
        },
      ],
      inputs: [],
      outputs: [],
      nodes: [],
      edges: [],
      usedBy: [],
      error: null,
    });
    expect(Object.keys(gate.properties ?? {})).toEqual(["lvl", "how", "ms"]);
    expect(gate.properties?.lvl?.description).toBe("Gives its value to th.level");
    expect(gate.properties?.ms?.description).toBe("Gives its value to a.min_saturation, b.min_saturation");
    expect([...requiredSettings(gate)]).toEqual(["lvl"]);
  });
});
