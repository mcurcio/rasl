// Automatic layout (owner, 2026-11-16: positions are not stored): ELK's layered algorithm,
// left to right, with each node's ports in a fixed order so wires do not cross needlessly.
// Each node is sized by patchbay's NodeBox geometry, the same formula the card is drawn to. Groups (frames.ts) are laid
// out hierarchically: an open group is a box around its nodes and groups, a folded one a single box of its own. A node of
// a graph type expanded in place is such a group too (model.ts expandInPlace), around its inner cards.
import { type NodeBoxShape, nodeBoxSize } from "@mcurcio/patchbay/graph";

import type { Group } from "./frames";
import type { StagedGraph, ViewNode } from "./model";

/**
 * A node card's ports: NodeBox's default, the inputs' rows and then the outputs', each row the card's full width. Side
 * by side, each column is half of it, and NodeBox keeps a port's whole type and cuts its name, which rasl's long types
 * ("matrix|color") cut to a letter.
 */
export const NODE_PORTS = "stacked";

/**
 * What decides a node card's size: its ports, and whether it has an error line and a footer (a locked node's badge, a
 * node of a graph type's Expand control).
 */
export function nodeShape(node: ViewNode): NodeBoxShape {
  return {
    inputs: node.inputs.length,
    outputs: node.outputs.length,
    ports: NODE_PORTS,
    line: node.error !== null,
    footer: node.locked !== null || node.expandable,
  };
}

/** Where each node and shown group is drawn, from the canvas's origin; a group's box also has its size. */
export type Positions = ReadonlyMap<
  string,
  { readonly x: number; readonly y: number; readonly width?: number; readonly height?: number }
>;

/** A folded group's box: room for its file name, its node count and the fold toggle (components/frame-box.tsx). */
export const FOLDED_SIZE = { width: 200, height: 64 } as const;

/** Room inside an open group's box around what it holds; the top for its title row. */
const GROUP_PADDING = "[top=44,left=20,bottom=20,right=20]";

type ElkNode = {
  id: string;
  width?: number;
  height?: number;
  x?: number;
  y?: number;
  children?: ElkNode[];
  layoutOptions?: Record<string, string>;
  ports?: object[];
};

type Elk = { layout: (graph: object) => Promise<ElkNode> };
let elk: Promise<Elk> | undefined;

/** ELK is large: loaded on first use, in its own chunk. */
function getElk(): Promise<Elk> {
  elk ??= import("elkjs/lib/elk.bundled.js").then(({ default: ELK }) => new ELK() as Elk);
  return elk;
}

function card(node: ViewNode): ElkNode {
  return {
    id: node.id,
    ...nodeBoxSize(nodeShape(node)),
    ports: [
      ...node.inputs.map((p, i) => ({
        id: `${node.id}:in:${p.name}`,
        layoutOptions: { "elk.port.side": "WEST", "elk.port.index": String(i) },
      })),
      ...node.outputs.map((p, i) => ({
        id: `${node.id}:out:${p.name}`,
        layoutOptions: { "elk.port.side": "EAST", "elk.port.index": String(i) },
      })),
    ],
  };
}

/**
 * Lay out `graph` (the graph as shown: frames.ts visible()) with `groups` drawn around their members: each shown group
 * a compound node, a folded one a single box, nested as the groups are. Groups inside a folded group are not drawn.
 * The shared compound primitive: whatever is drawn as a box around nodes is laid out by this.
 */
export async function layout(graph: StagedGraph, groups: readonly Group[]): Promise<Positions> {
  const engine = await getElk();
  const ids = new Set(graph.nodes.map((n) => n.id));
  const shownIds = new Set(groups.map((g) => g.id));
  // A group is shown when its parent is shown and open, or it has none
  const shown = groups.filter((g) => {
    for (let parent = g.parent; parent !== null; ) {
      const above = groups.find((p) => p.id === parent);
      if (above === undefined) break;
      if (above.folded) return false;
      parent = above.parent;
    }
    return true;
  });
  const elkNodes = new Map<string, ElkNode>();
  for (const group of shown)
    elkNodes.set(
      group.id,
      group.folded
        ? { id: group.id, ...FOLDED_SIZE }
        : { id: group.id, layoutOptions: { "elk.padding": GROUP_PADDING }, children: [] },
    );
  const root: ElkNode[] = [];
  const place = (child: ElkNode, parent: string | null): void => {
    const box = parent === null ? undefined : elkNodes.get(parent);
    (box?.children ?? root).push(child);
  };
  for (const group of shown) place(elkNodes.get(group.id) as ElkNode, group.parent);
  const frameOf = new Map(groups.flatMap((g) => g.members.map((m) => [m, g.id] as const)));
  for (const node of graph.nodes) place(card(node), frameOf.get(node.id) ?? null);
  const ends = new Set([...ids, ...shown.map((g) => g.id)]);
  const result = await engine.layout({
    id: "root",
    layoutOptions: {
      "elk.algorithm": "layered",
      "elk.direction": "RIGHT",
      "elk.layered.spacing.nodeNodeBetweenLayers": "90",
      "elk.spacing.nodeNode": "40",
      "elk.portConstraints": "FIXED_ORDER",
      "elk.hierarchyHandling": "INCLUDE_CHILDREN",
    },
    children: root,
    edges: graph.edges
      .filter((e) => e.sourceNode !== null && ends.has(e.sourceNode) && ends.has(e.target))
      .map((e) => ({
        id: e.key,
        sources: [e.sourcePort ? `${e.sourceNode}:out:${e.sourcePort}` : (e.sourceNode as string)],
        targets: [e.targetPort ? `${e.target}:in:${e.targetPort}` : e.target],
      })),
  });
  // ELK places each child from its parent's corner: positions are kept from the canvas's origin
  const positions = new Map<string, { x: number; y: number; width?: number; height?: number }>();
  const visit = (children: readonly ElkNode[], dx: number, dy: number): void => {
    for (const child of children) {
      const x = dx + (child.x ?? 0);
      const y = dy + (child.y ?? 0);
      positions.set(
        child.id,
        shownIds.has(child.id) ? { x, y, width: child.width ?? 0, height: child.height ?? 0 } : { x, y },
      );
      visit(child.children ?? [], x, y);
    }
  };
  visit(result.children ?? [], 0, 0);
  return positions;
}
