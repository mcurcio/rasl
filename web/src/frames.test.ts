import { describe as group, expect, it } from "vitest";

import type { Frame } from "./api";
import { frameAt, frameGroups, frameOfNode, loadFoldState, nodeCount, saveFoldState, shownGroups, visible } from "./frames";
import { layout } from "./layout";
import { type StagedGraph, Statuses, type ViewEdge, type ViewNode } from "./model";

const port = (name: string) => ({
  name,
  types: ["matrix"],
  minCount: null,
  maxCount: null,
  components: null,
  default: true,
  refuses: [],
  requiredComponents: null,
});

const node = (id: string, frame: string | null): ViewNode => ({
  id,
  type: "Smooth",
  status: Statuses.Saved,
  renamedFrom: null,
  inputs: [port("in")],
  outputs: [port("out")],
  values: "",
  use: null,
  settings: [],
  locked: null,
  error: null,
  place: null,
  planNodes: [id],
  frame,
  within: null,
  expandable: false,
});

const edge = (source: string, target: string): ViewEdge => ({
  key: `${target}|${source}|`,
  target,
  source,
  port: null,
  sourceNode: source,
  sourcePort: "out",
  targetPort: "in",
  repeat: null,
  repeatUntil: null,
  status: Statuses.Saved,
  locked: null,
  place: null,
});

// house.conf includes kitchen.conf; the root file holds `wave` and `sink`
const HOUSE = "/c/house.conf";
const KITCHEN = "/c/house.conf|/c/kitchen.conf";
const FRAMES: readonly Frame[] = [
  { id: HOUSE, label: "house.conf", path: "/c/house.conf", parent: null },
  { id: KITCHEN, label: "kitchen.conf", path: "/c/kitchen.conf", parent: HOUSE },
];
const GRAPH: StagedGraph = {
  nodes: [node("wave", null), node("hall", HOUSE), node("lamp", KITCHEN), node("fan", KITCHEN), node("sink", null)],
  edges: [edge("wave", "lamp"), edge("wave", "fan"), edge("lamp", "fan"), edge("fan", "hall"), edge("hall", "sink")],
};

const storage = (): Storage => {
  const kept = new Map<string, string>();
  return {
    getItem: (key: string) => kept.get(key) ?? null,
    setItem: (key: string, value: string) => void kept.set(key, value),
  } as Storage;
};

group("fold state", () => {
  it("starts with no frame folded, and keeps the folded ones per config file", () => {
    const kept = storage();
    expect([...loadFoldState("/c/root.conf", kept)]).toEqual([]);
    saveFoldState("/c/root.conf", new Set([HOUSE]), kept);
    expect([...loadFoldState("/c/root.conf", kept)]).toEqual([HOUSE]);
    expect(kept.getItem(`rasl.frames.folded:/c/root.conf`)).toBe(JSON.stringify([HOUSE]));
    expect([...loadFoldState("/c/other.conf", kept)]).toEqual([]);
  });

  it("reads anything else kept under its key as nothing folded", () => {
    const kept = storage();
    kept.setItem("rasl.frames.folded:/c/root.conf", "{not json");
    expect([...loadFoldState("/c/root.conf", kept)]).toEqual([]);
    kept.setItem("rasl.frames.folded:/c/root.conf", JSON.stringify({ folded: [HOUSE] }));
    expect([...loadFoldState("/c/root.conf", kept)]).toEqual([]);
  });
});

group("frameGroups", () => {
  it("gives each frame the nodes read directly in its file, open unless folded", () => {
    expect(frameGroups(GRAPH, FRAMES, new Set([HOUSE]))).toEqual([
      { id: HOUSE, label: "house.conf", parent: null, folded: true, members: ["hall"] },
      { id: KITCHEN, label: "kitchen.conf", parent: HOUSE, folded: false, members: ["lamp", "fan"] },
    ]);
    expect(nodeCount(frameGroups(GRAPH, FRAMES, new Set()), HOUSE)).toBe(3);
  });

  it("leaves out a frame with no node in it or in the frames inside it", () => {
    expect(frameGroups({ nodes: [node("wave", null)], edges: [] }, FRAMES, new Set())).toEqual([]);
  });
});

group("visible", () => {
  const ends = (graph: StagedGraph) => graph.edges.map((e) => [e.sourceNode, e.sourcePort, e.target, e.targetPort]);

  it("hides a folded frame's nodes, and their wires end on its box once per pair of ends", () => {
    const groups = frameGroups(GRAPH, FRAMES, new Set([KITCHEN]));
    const shown = visible(GRAPH, groups);
    expect(shown.nodes.map((n) => n.id)).toEqual(["wave", "hall", "sink"]);
    expect(ends(shown)).toEqual([
      ["wave", "out", KITCHEN, null],
      [KITCHEN, null, "hall", "in"],
      ["hall", "out", "sink", "in"],
    ]);
    expect(shownGroups(GRAPH, groups).map((g) => g.id)).toEqual([HOUSE, KITCHEN]);
  });

  it("stands the outermost folded frame in for everything inside it, open frames included", () => {
    const groups = frameGroups(GRAPH, FRAMES, new Set([HOUSE]));
    const shown = visible(GRAPH, groups);
    expect(shown.nodes.map((n) => n.id)).toEqual(["wave", "sink"]);
    expect(ends(shown)).toEqual([
      ["wave", "out", HOUSE, null],
      [HOUSE, null, "sink", "in"],
    ]);
    expect(shownGroups(GRAPH, groups).map((g) => g.id)).toEqual([HOUSE]);
  });

  it("shows everything when no frame is folded", () => {
    expect(visible(GRAPH, frameGroups(GRAPH, FRAMES, new Set()))).toEqual(GRAPH);
  });
});

group("layout", () => {
  it("draws an open frame around its nodes and a folded one as one box", async () => {
    const groups = frameGroups(GRAPH, FRAMES, new Set([KITCHEN]));
    const at = await layout(visible(GRAPH, groups), groups);
    const house = at.get(HOUSE);
    const kitchen = at.get(KITCHEN);
    const hall = at.get("hall");
    expect(house?.width).toBeGreaterThan(0);
    expect(kitchen).toMatchObject({ width: 200, height: 64 });
    for (const inside of [kitchen, hall]) {
      expect(inside!.x).toBeGreaterThan(house!.x);
      expect(inside!.y).toBeGreaterThan(house!.y);
      expect(inside!.x).toBeLessThan(house!.x + house!.width!);
    }
    expect(at.has("lamp")).toBe(false);
    expect(at.get("wave")?.width).toBeUndefined();
  });
});

group("frameAt", () => {
  it("is the innermost open frame drawn around a point, or null outside every open frame", async () => {
    const open = frameGroups(GRAPH, FRAMES, new Set());
    const at = await layout(visible(GRAPH, open), open);
    const house = at.get(HOUSE)!;
    const kitchen = at.get(KITCHEN)!;
    const middle = (box: typeof house) => ({ x: box.x + box.width! / 2, y: box.y + box.height! / 2 });
    expect(frameAt(GRAPH, open, at, middle(kitchen))).toBe(KITCHEN);
    expect(frameAt(GRAPH, open, at, { x: house.x + 1, y: house.y + 1 })).toBe(HOUSE);
    expect(frameAt(GRAPH, open, at, { x: house.x - 1, y: house.y - 1 })).toBeNull();
  });

  it("passes over a folded frame to the open one around it", async () => {
    const groups = frameGroups(GRAPH, FRAMES, new Set([KITCHEN]));
    const at = await layout(visible(GRAPH, groups), groups);
    const kitchen = at.get(KITCHEN)!;
    expect(frameAt(GRAPH, groups, at, { x: kitchen.x + 1, y: kitchen.y + 1 })).toBe(HOUSE);
  });
});

group("frameOfNode", () => {
  it("is a node's frame, and for an inner node's path id the frame of the node it belongs to", () => {
    expect(frameOfNode(GRAPH, "lamp")).toBe(KITCHEN);
    expect(frameOfNode(GRAPH, "lamp/smooth")).toBe(KITCHEN);
    expect(frameOfNode(GRAPH, "hall")).toBe(HOUSE);
  });

  it("is null in the root file, for no id, and for an id no node has", () => {
    expect(frameOfNode(GRAPH, "wave")).toBeNull();
    expect(frameOfNode(GRAPH, undefined)).toBeNull();
    expect(frameOfNode(GRAPH, "gone")).toBeNull();
  });
});
