// Frames (rasl-e1a.3): the included files that hold nodes, drawn as boxes around their nodes. A frame starts open,
// around its nodes; a person can fold one into a single box that stands for them, and which frames are folded is kept
// per browser and config file. Frames are only
// drawn: they change no node id and nothing that runs.
import type { Frame } from "./api";
import type { Positions } from "./layout";
import { PATH_SEPARATOR, type StagedGraph, type ViewEdge } from "./model";

/** The ids of the frames that are folded; a frame not in it is open, so every frame starts open. */
export type FoldState = ReadonlySet<string>;

const FOLD_KEY = "rasl.frames.folded:";

/** The frames folded in this browser for the config file at `configPath`; none when nothing (readable) is kept. */
export function loadFoldState(configPath: string, storage: Pick<Storage, "getItem">): FoldState {
  try {
    const kept: unknown = JSON.parse(storage.getItem(FOLD_KEY + configPath) ?? "[]");
    return new Set(Array.isArray(kept) ? kept.filter((id): id is string => typeof id === "string") : []);
  } catch {
    return new Set();
  }
}

/** Keep the frames folded for the config file at `configPath` in this browser. */
export function saveFoldState(configPath: string, folded: FoldState, storage: Pick<Storage, "setItem">): void {
  storage.setItem(FOLD_KEY + configPath, JSON.stringify([...folded]));
}

/** A frame as the canvas draws it: `members` are the ids of the nodes read directly in its file. */
export type Group = {
  readonly id: string;
  readonly label: string;
  readonly parent: string | null;
  readonly folded: boolean;
  readonly members: readonly string[];
};

/**
 * One group per frame, in the API's order (each after its parent), open unless `folded` holds it. A frame with no node
 * of `graph` in it, nor in the frames inside it, is left out: there is nothing to draw it around.
 */
export function frameGroups(graph: StagedGraph, frames: readonly Frame[], folded: FoldState): readonly Group[] {
  const groups = frames.map((frame) => ({
    id: frame.id,
    label: frame.label,
    parent: frame.parent,
    folded: folded.has(frame.id),
    members: graph.nodes.filter((n) => n.frame === frame.id).map((n) => n.id),
  }));
  return groups.filter((g) => nodeCount(groups, g.id) > 0);
}

/** The groups a group sits in, innermost first. */
function ancestry(groups: ReadonlyMap<string, Group>, id: string | null): Group[] {
  const chain: Group[] = [];
  for (let group = id === null ? undefined : groups.get(id); group; group = groups.get(group.parent ?? "")) {
    chain.push(group);
  }
  return chain;
}

/** What stands for a node or a group on the canvas: the outermost folded group it sits in, or itself. */
function standIns(graph: StagedGraph, groups: readonly Group[]): ReadonlyMap<string, string> {
  const byId = new Map(groups.map((g) => [g.id, g]));
  const outermostFolded = (from: string | null): string | undefined =>
    ancestry(byId, from)
      .filter((g) => g.folded)
      .at(-1)?.id;
  const stand = new Map<string, string>();
  for (const group of groups) stand.set(group.id, outermostFolded(group.parent) ?? group.id);
  for (const group of groups) {
    for (const member of group.members) stand.set(member, outermostFolded(group.id) ?? member);
  }
  for (const node of graph.nodes) if (!stand.has(node.id)) stand.set(node.id, node.id);
  return stand;
}

/** The groups the canvas draws: those not inside a folded group. */
export function shownGroups(graph: StagedGraph, groups: readonly Group[]): readonly Group[] {
  const stand = standIns(graph, groups);
  return groups.filter((g) => stand.get(g.id) === g.id);
}

/**
 * The frame a point of the canvas (flow coordinates) is in: the innermost open frame drawn around it, as `at` lays the
 * shown groups out; null outside every open frame (the root file). A folded frame's box is one node, not room to add in.
 */
export function frameAt(
  graph: StagedGraph,
  groups: readonly Group[],
  at: Positions,
  point: { readonly x: number; readonly y: number },
): string | null {
  const around = shownGroups(graph, groups).filter((g) => {
    const box = at.get(g.id);
    return (
      !g.folded &&
      box?.width !== undefined &&
      box.height !== undefined &&
      point.x >= box.x &&
      point.x <= box.x + box.width &&
      point.y >= box.y &&
      point.y <= box.y + box.height
    );
  });
  // Each group comes after the group it sits in, so the last one around the point is the innermost
  return around.at(-1)?.id ?? null;
}

/**
 * The frame a node is drawn in, by its id, or by the path id of an inner node (the frame of the node it belongs to); null
 * for the root file, no id, or an id no node of `graph` has.
 */
export function frameOfNode(graph: StagedGraph, id: string | undefined): string | null {
  if (id === undefined) return null;
  const owner = id.split(PATH_SEPARATOR)[0];
  return graph.nodes.find((n) => n.id === owner)?.frame ?? null;
}

/** How many nodes a group holds, in its own file and in the files it includes. */
export function nodeCount(groups: readonly Group[], id: string): number {
  const byId = new Map(groups.map((g) => [g.id, g]));
  return groups
    .filter((g) => ancestry(byId, g.id).some((a) => a.id === id))
    .reduce((sum, g) => sum + g.members.length, 0);
}

/**
 * The graph as the canvas shows it: nodes inside a folded group are hidden, and a connection with an end on one ends
 * on the outermost folded group's box instead (no port), once per pair of ends; one inside a folded group is hidden.
 */
export function visible(graph: StagedGraph, groups: readonly Group[]): StagedGraph {
  const stand = standIns(graph, groups);
  const nodes = graph.nodes.filter((n) => stand.get(n.id) === n.id);
  const edges: ViewEdge[] = [];
  const seen = new Set<string>();
  for (const edge of graph.edges) {
    const source = edge.sourceNode === null ? null : (stand.get(edge.sourceNode) ?? edge.sourceNode);
    const target = stand.get(edge.target) ?? edge.target;
    if (source === edge.sourceNode && target === edge.target) {
      edges.push(edge);
      continue;
    }
    if (source === target) continue;
    const sourcePort = source === edge.sourceNode ? edge.sourcePort : null;
    const targetPort = target === edge.target ? edge.targetPort : null;
    const key = `frame:${source ?? ""}.${sourcePort ?? ""}>${target}.${targetPort ?? ""}`;
    if (seen.has(key)) continue;
    seen.add(key);
    edges.push({ ...edge, key, sourceNode: source, sourcePort, target, targetPort });
  }
  return { nodes, edges };
}
