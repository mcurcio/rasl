// The inspector's preview strip, pure: which plan outputs a selected node's outputs are (a node of a graph type's go
// through its inner nodes), what the request asks, the strip's frames from the server's answer (`previewFrames`), and
// why an output has none, in words. The hook in use-preview.ts asks; components/preview-strip.tsx draws.
import type { ConfigGraph, PreviewOutcome, PreviewOutput } from "./api";
import { PATH_SEPARATOR, type ViewNode } from "./model";

/** The show time a strip covers, in seconds from a fresh start, and how many frames it shows over it. */
export const PREVIEW_SPAN = { from: 0, to: 10, samples: 60 } as const;

/** The most outputs one preview asks for (the server's limit). */
export const MAX_PREVIEW_OUTPUTS = 16;

/** One of a node's outputs: its name on the node, and the plan output (`node.port`) the preview asks for. */
export type PreviewTarget = { readonly name: string; readonly output: string };

/** Why a node's outputs are not asked for at all. */
export type PreviewSkip = { readonly reason: string };

/**
 * The plan outputs `node`'s outputs are: its own (`id.port`), or for a saved node of a graph type, each through the
 * inner node and port its type names (`fade_a/smooth.output`). A node queued for removal, or a new node of a graph type
 * (whose inner nodes are not known until it is saved), has none to preview.
 */
export function previewTargets(node: ViewNode, saved: ConfigGraph): readonly PreviewTarget[] | PreviewSkip {
  if (node.status === "removed") return { reason: "No preview: this node is queued for removal." };
  const written = saved.nodes.find((n) => n.id === (node.renamedFrom ?? node.id));
  const inner = node.status === "added" ? null : (written?.inner ?? null);
  const own = node.outputs.slice(0, MAX_PREVIEW_OUTPUTS);
  if (inner === null) {
    // A node of a graph type runs as its inner nodes, which the page knows only of a saved node of the running graph
    if (saved.graphTypes.some((t) => t.name === node.type))
      return { reason: "No preview yet: save this node of a graph type, then select it in the graph, to preview it." };
    return own.map((p) => ({ name: p.name, output: `${node.id}.${p.name}` }));
  }
  const prefix = `${written?.id ?? node.id}${PATH_SEPARATOR}`;
  const renamed = (path: string): string =>
    path.startsWith(prefix) ? `${node.id}${PATH_SEPARATOR}${path.slice(prefix.length)}` : path;
  return own.flatMap((p) => {
    const through = inner.ports.find((q) => q.kind === "OUTPUT" && q.name === p.name && q.within === written?.id);
    if (!through) return [];
    const innerNode = inner.nodes.find((n) => n.id === through.node);
    const port = through.port ?? innerNode?.outputs.find((o) => o.default)?.name ?? innerNode?.outputs[0]?.name;
    return port === undefined ? [] : [{ name: p.name, output: `${renamed(through.node)}.${port}` }];
  });
}

/**
 * The plan outputs a preview asks for, each once, in the targets' order: two outputs of a node of a graph type can go
 * through the same inner port, and the server refuses an output asked twice.
 */
export function previewOutputs(targets: readonly PreviewTarget[]): readonly string[] {
  return [...new Set(targets.map((t) => t.output))];
}

/** A strip's frames: a colour for an sRGB colour output (its first light), else its first value. */
export type StripFrames = {
  readonly frames: readonly (string | number | null)[];
  readonly min: number;
  readonly max: number;
  /** What a frame shows, in words. */
  readonly shows: string;
};

const SRGB = new Set(["color:srgb", "color:rgb"]);

/** sRGB components in 0..1 as a CSS colour. */
function srgb(row: readonly number[]): string | null {
  const [r, g, b] = row;
  if (r === undefined || g === undefined || b === undefined) return null;
  const pct = (v: number): string => `${(Math.min(1, Math.max(0, v)) * 100).toFixed(1)}%`;
  return `rgb(${pct(r)} ${pct(g)} ${pct(b)})`;
}

/** What the strip draws of one previewed output. */
export function stripFrames(output: PreviewOutput): StripFrames {
  const frames = output.frames ?? [];
  if (output.payloadType !== null && SRGB.has(output.payloadType)) {
    return {
      frames: frames.map((f) => (f?.[0] ? srgb(f[0]) : null)),
      min: 0,
      max: 1,
      shows: "the first light's colour",
    };
  }
  const values = frames.map((f) => f?.[0]?.[0] ?? null);
  const finite = values.filter((v): v is number => v !== null && Number.isFinite(v));
  return {
    frames: values,
    min: Math.min(0, ...finite),
    max: Math.max(1, ...finite),
    shows: "the first value",
  };
}

/** Why `output` has no frames, in words; null when it has them. */
export function unavailableReason(output: PreviewOutput): string | null {
  switch (output.seekability) {
    case "SEEKABLE":
      return null;
    case "FORWARD_ONLY":
      return "No preview: this output depends on what came before (a smoothing, a cue), so it cannot be worked out at a time on its own.";
    case "LIVE":
      return "No preview: this output follows the outside world (live input, a device); the running show shows it.";
    case "UNKNOWN_OUTPUT":
      return "No preview: the files, with your changes, have no such output.";
  }
}

/** Why this page's preview has none: the server keeps one preview waiting for every page, and another page's took it. */
export const DISPLACED_REASON = "No preview: another page's preview took its place.";

/**
 * Why a whole preview has no frames, in words; null when it ran. A cancelled one is never drawn (use-preview.ts: an
 * older request's answer is dropped, and the latest one's is DISPLACED_REASON), so it says nothing here.
 */
export function outcomeReason(answer: PreviewOutcome): string | null {
  if (answer.outcome.ok) return null;
  if (answer.outcome.conflict) return "No preview: the files changed on disk. It follows once the page reads them.";
  if (answer.outcome.refused)
    return `No preview: change ${answer.outcome.refused.index + 1} cannot be made: ${answer.outcome.refused.message}`;
  if (answer.outcome.error) return `No preview: the config does not build: ${answer.outcome.error.message}`;
  if (answer.stopped === "TOO_LARGE") return "No preview: its frames are too large to show.";
  if (answer.stopped === "FAILED") return `No preview: it failed inside rasl: ${answer.reason ?? "no reason given"}`;
  return null;
}
