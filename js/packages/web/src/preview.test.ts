import { describe as group, expect, it } from "vitest";

import type { ConfigGraph, ConfigNode, PreviewOutcome, PreviewOutput } from "./api";
import { type ViewNode } from "./model";
import { outcomeReason, previewOutputs, previewTargets, stripFrames, unavailableReason } from "./preview";

const port = (name: string, isDefault = true) => ({
  name,
  types: ["matrix"],
  minCount: null,
  maxCount: null,
  components: null,
  default: isDefault,
  refuses: [],
  requiredComponents: null,
});

const configNode = (id: string, over: Partial<ConfigNode> = {}): ConfigNode => ({
  id,
  type: "Waveform",
  place: { path: "rasl.conf", line: 1 },
  locked: null,
  values: "",
  use: null,
  settings: [],
  inputs: [],
  outputs: [port("out")],
  error: null,
  planNodes: [id],
  frame: null,
  within: null,
  inner: null,
  ...over,
});

const view = (id: string, over: Partial<ViewNode> = {}): ViewNode => ({
  id,
  type: "Waveform",
  status: "saved",
  renamedFrom: null,
  inputs: [],
  outputs: [port("out")],
  values: "",
  use: null,
  settings: [],
  locked: null,
  error: null,
  place: null,
  planNodes: [id],
  frame: null,
  within: null,
  expandable: false,
  ...over,
});

const fade = configNode("fade_a", {
  type: "Fade",
  outputs: [port("out")],
  inner: {
    nodes: [configNode("fade_a/smooth", { type: "Smooth", outputs: [port("output")], within: "fade_a" })],
    edges: [],
    ports: [{ within: "fade_a", kind: "OUTPUT", name: "out", node: "fade_a/smooth", port: null }],
  },
});

const GRAPH: ConfigGraph = {
  path: "rasl.conf",
  version: "v1",
  editable: true,
  nodes: [configNode("wave"), fade],
  edges: [],
  error: null,
  frames: [],
  graphTypes: [
    {
      name: "Fade",
      place: { path: "rasl.conf", line: 1 },
      locked: null,
      params: [],
      inputs: [],
      outputs: [],
      nodes: [],
      edges: [],
      usedBy: ["fade_a"],
      error: null,
    },
  ],
  clockSources: [],
};

group("previewTargets", () => {
  it("asks for a node's own outputs, by its id as the queue now names it", () => {
    expect(previewTargets(view("wave"), GRAPH)).toEqual([{ name: "out", output: "wave.out" }]);
    expect(previewTargets(view("glow", { renamedFrom: "wave", status: "renamed" }), GRAPH)).toEqual([
      { name: "out", output: "glow.out" },
    ]);
    expect(previewTargets(view("new", { status: "added" }), GRAPH)).toEqual([{ name: "out", output: "new.out" }]);
  });

  it("asks for a node of a graph type's outputs through its inner node's default output", () => {
    expect(previewTargets(view("fade_a", { type: "Fade", expandable: true }), GRAPH)).toEqual([
      { name: "out", output: "fade_a/smooth.output" },
    ]);
  });

  it("asks once for a plan output two of a node's outputs go through, and draws it under both names", () => {
    const twice = configNode("fade_a", {
      ...fade,
      outputs: [port("out"), port("also", false)],
      inner: {
        nodes: fade.inner?.nodes ?? [],
        edges: [],
        ports: [
          { within: "fade_a", kind: "OUTPUT", name: "out", node: "fade_a/smooth", port: "output" },
          { within: "fade_a", kind: "OUTPUT", name: "also", node: "fade_a/smooth", port: "output" },
        ],
      },
    });
    const graph = { ...GRAPH, nodes: [configNode("wave"), twice] };
    const targets = previewTargets(
      view("fade_a", { type: "Fade", expandable: true, outputs: [port("out"), port("also", false)] }),
      graph,
    );
    expect(targets).toEqual([
      { name: "out", output: "fade_a/smooth.output" },
      { name: "also", output: "fade_a/smooth.output" },
    ]);
    expect(previewOutputs("reason" in targets ? [] : targets)).toEqual(["fade_a/smooth.output"]);
  });

  it("says why a removed node, or a new node of a graph type, is not previewed", () => {
    expect(previewTargets(view("wave", { status: "removed" }), GRAPH)).toHaveProperty("reason");
    expect(previewTargets(view("fade_b", { type: "Fade", status: "added" }), GRAPH)).toHaveProperty("reason");
  });
});

const output = (over: Partial<PreviewOutput> = {}): PreviewOutput => ({
  output: "wave.out",
  seekability: "SEEKABLE",
  payloadType: "matrix",
  frames: [[[0.5, 0.1]], null, [[2]]],
  ...over,
});

group("stripFrames", () => {
  it("draws a number output's first value, a missing frame as no value, its range widened to fit", () => {
    expect(stripFrames(output())).toEqual({ frames: [0.5, null, 2], min: 0, max: 2, shows: "the first value" });
  });

  it("draws an sRGB colour output's first light as its colour", () => {
    const strip = stripFrames(output({ payloadType: "color:srgb", frames: [[[1, 0, 0.5]], null] }));
    expect(strip.frames).toEqual(["rgb(100.0% 0.0% 50.0%)", null]);
  });
});

group("reasons", () => {
  it("says why an output cannot be previewed", () => {
    expect(unavailableReason(output())).toBeNull();
    expect(unavailableReason(output({ seekability: "FORWARD_ONLY", frames: null }))).toContain("what came before");
    expect(unavailableReason(output({ seekability: "LIVE", frames: null }))).toContain("outside world");
    expect(unavailableReason(output({ seekability: "UNKNOWN_OUTPUT", frames: null }))).toContain("no such output");
  });

  it("says why a whole preview has no frames", () => {
    const base: PreviewOutcome = {
      outcome: { ok: false, version: "v1", conflict: null, refused: null, error: null },
      stopped: null,
      reason: null,
      times: [],
      outputs: [],
    };
    expect(outcomeReason({ ...base, outcome: { ...base.outcome, ok: true } })).toBeNull();
    expect(outcomeReason({ ...base, outcome: { ...base.outcome, error: { message: "no such node" } } })).toContain(
      "does not build: no such node",
    );
    expect(outcomeReason({ ...base, stopped: "TOO_LARGE", reason: "x" })).toContain("too large");
    expect(outcomeReason({ ...base, stopped: "CANCELLED" })).toBeNull();
  });
});
