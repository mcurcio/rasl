// The graph the editor shows: the config as written with the queued edits laid over it.
// Pure functions only; the components render what these return.
import type {
  ConfigEdge,
  ConfigGraph,
  ConfigNode,
  Edit,
  GraphType,
  InnerGraph,
  JsonSchema,
  NodeMetrics,
  PayloadType,
  Port,
  Setting,
  SettingLine,
} from "./api";
import type { Group } from "./frames";

/** How a node or connection differs from the saved files. */
export const Statuses = {
  Saved: "saved",
  Added: "added",
  Removed: "removed",
  Renamed: "renamed",
  Changed: "changed",
} as const;
export type Status = (typeof Statuses)[keyof typeof Statuses];

export type ViewNode = {
  readonly id: string;
  readonly type: string;
  readonly status: Status;
  readonly renamedFrom: string | null;
  readonly inputs: readonly Port[];
  readonly outputs: readonly Port[];
  readonly values: string;
  readonly use: string | null;
  readonly settings: readonly ViewSetting[];
  readonly locked: string | null;
  readonly error: string | null;
  readonly place: ConfigNode["place"] | null;
  /** The plan ids its live values roll up from (`rollUp`): the saved node's, or `[id]` for a node being added. */
  readonly planNodes: readonly string[];
  /** The frame (`Frame.id`) it is drawn in, for a node being added the one it is added in; null outside every frame. */
  readonly frame: string | null;
  /** An inner node's: the path id of the node of a graph type it sits in directly (`ConfigNode.within`); else null. */
  readonly within: string | null;
  /** Whether it is a saved node of a graph type, whose inner nodes expanding it in place shows (`expandInPlace`). */
  readonly expandable: boolean;
};

/** A node's setting line, with any queued change to it. */
export type ViewSetting = SettingLine & {
  /** Set when a queued edit changes it: the values queued, and where they are written. */
  readonly queued: { readonly values: string; readonly scope: "line" | "definition" } | null;
  readonly removed: boolean;
};

export type ViewEdge = {
  /** Stable while staged: the line's target, source and port as written. */
  readonly key: string;
  readonly target: string;
  readonly source: string;
  readonly port: string | null;
  readonly sourceNode: string | null;
  readonly sourcePort: string | null;
  readonly targetPort: string | null;
  readonly repeat: number | null;
  readonly repeatUntil: number | null;
  readonly status: Status;
  readonly locked: string | null;
  readonly place: ConfigEdge["place"] | null;
};

export type StagedGraph = { readonly nodes: readonly ViewNode[]; readonly edges: readonly ViewEdge[] };

export type SourceRef = {
  readonly node: string;
  readonly port: string | null;
  readonly sliceStart: number | null;
  readonly sliceEnd: number | null;
};

const REF = /^([A-Za-z_][A-Za-z0-9_]*)(?:\[(\d*)~(\d*)\])?(?:\.([A-Za-z_][A-Za-z0-9_]*))?(?:\[(\d*)~(\d*)\])?$/;

function bound(text: string | undefined): number | null {
  return text === undefined || text === "" ? null : Number(text);
}

/** A port reference in config notation (`hue.out[0~3]`), or undefined when it is not one. */
export function parseRef(text: string): SourceRef | undefined {
  const match = REF.exec(text);
  if (!match) return undefined;
  const [, node = "", s1, e1, port, s2, e2] = match;
  const sliced = s2 !== undefined || e2 !== undefined;
  return {
    node,
    port: port ?? null,
    sliceStart: bound(sliced ? s2 : s1),
    sliceEnd: bound(sliced ? e2 : e1),
  };
}

export function edgeKey(target: string, source: string, port: string | null): string {
  return `${target}|${source}|${port ?? ""}`;
}

function defaultPort(ports: readonly Port[]): string | null {
  return ports.find((p) => p.default)?.name ?? null;
}

function renameRef(text: string, from: string, to: string): string {
  return text.replace(new RegExp(`^${from}(?=$|[.[])`), to);
}

/** What joins a node's id and an inner node's id in a path id (`rasl.config.structure.PATH_SEPARATOR`). */
export const PATH_SEPARATOR = "/";

/**
 * A card's live values, rolled up from the plan nodes it runs as (a node of a graph type runs as several): the first
 * inner `lastError` in `planNodes` order, the lowest success rate, the most handles, and the summed time. Undefined
 * when none of them has metrics yet.
 */
export function rollUp(
  metrics: ReadonlyMap<string, NodeMetrics>,
  planNodes: readonly string[],
): NodeMetrics | undefined {
  const found = planNodes.flatMap((id) => metrics.get(id) ?? []);
  const [first] = found;
  if (first === undefined) return undefined;
  if (planNodes.length === 1) return first;
  return {
    // The card's id: the part of a path id before its separator (the node the inner nodes belong to)
    nodeId: first.nodeId.split(PATH_SEPARATOR)[0] ?? first.nodeId,
    lastError: found.find((m) => m.lastError !== null)?.lastError ?? null,
    successRate: Math.min(...found.map((m) => m.successRate)),
    handleCount: Math.max(...found.map((m) => m.handleCount)),
    avgExecutionTimeMs: found.reduce((sum, m) => sum + m.avgExecutionTimeMs, 0),
  };
}

/** A saved node as the canvas shows it, with no queued change. */
function savedNode(n: ConfigNode, expandable: boolean): ViewNode {
  return {
    id: n.id,
    type: n.type,
    status: Statuses.Saved,
    renamedFrom: null,
    inputs: n.inputs,
    outputs: n.outputs,
    values: n.values,
    use: n.use,
    settings: n.settings.map((setting) => ({ ...setting, queued: null, removed: false })),
    locked: n.locked,
    error: n.error,
    place: n.place,
    planNodes: n.planNodes,
    frame: n.frame,
    within: n.within,
    expandable,
  };
}

/** A saved connection as the canvas shows it, with no queued change. */
function savedEdge(e: ConfigEdge): ViewEdge {
  return {
    key: edgeKey(e.target, e.source, e.port),
    target: e.target,
    source: e.source,
    port: e.port,
    sourceNode: e.sourceNode,
    sourcePort: e.sourcePort,
    targetPort: e.targetPort,
    repeat: e.repeat,
    repeatUntil: e.repeatUntil,
    status: Statuses.Saved,
    locked: e.locked,
    place: e.place,
  };
}

/** The saved graph with ``edits`` laid over it. ``previews`` gives added nodes their ports. */
export function stage(
  base: ConfigGraph,
  edits: readonly Edit[],
  previews: ReadonlyMap<string, ConfigNode>,
): StagedGraph {
  let nodes: ViewNode[] = base.nodes.map((n) => savedNode(n, n.inner !== null));
  let edges: ViewEdge[] = base.edges.map(savedEdge);

  for (const edit of edits) {
    if ("addNode" in edit) {
      const { type, id, settings } = edit.addNode;
      const preview = previews.get(id);
      nodes.push({
        id,
        type,
        status: Statuses.Added,
        renamedFrom: null,
        inputs: preview?.inputs ?? [],
        outputs: preview?.outputs ?? [],
        values: edit.addNode.values,
        use: null,
        settings: settings.map((setting, i) => ({
          key: setting.key,
          index: settings.slice(0, i).filter((s) => s.key === setting.key).length,
          values: setting.values,
          written: setting.values,
          locked: null,
          definition: null,
          hasBlock: false,
          queued: null,
          removed: false,
        })),
        locked: null,
        error: preview?.error ?? null,
        place: null,
        planNodes: [id],
        frame: edit.addNode.frame ?? null,
        within: null,
        expandable: false,
      });
    } else if ("removeNode" in edit) {
      const { id } = edit.removeNode;
      nodes = nodes.map((n) => (n.id === id ? { ...n, status: Statuses.Removed } : n));
      edges = edges.map((e) => (e.target === id || e.sourceNode === id ? { ...e, status: Statuses.Removed } : e));
    } else if ("renameNode" in edit) {
      const { id, newId } = edit.renameNode;
      nodes = nodes.map((n) =>
        n.id === id
          ? {
              ...n,
              id: newId,
              renamedFrom: n.renamedFrom ?? id,
              status: n.status === Statuses.Saved ? Statuses.Renamed : n.status,
            }
          : n,
      );
      edges = edges.map((e) => {
        if (e.target !== id && e.sourceNode !== id) return e;
        const target = e.target === id ? newId : e.target;
        const source = e.sourceNode === id ? renameRef(e.source, id, newId) : e.source;
        return {
          ...e,
          target,
          source,
          sourceNode: e.sourceNode === id ? newId : e.sourceNode,
          key: edgeKey(target, source, e.port),
        };
      });
    } else if ("connect" in edit) {
      const { source, target, port, repeat, repeatUntil } = edit.connect;
      const ref = parseRef(source);
      const from = nodes.find((n) => n.id === ref?.node);
      const to = nodes.find((n) => n.id === target);
      edges.push({
        key: edgeKey(target, source, port),
        target,
        source,
        port,
        sourceNode: ref?.node ?? null,
        sourcePort: ref?.port ?? (from ? defaultPort(from.outputs) : null),
        targetPort: port !== null ? (parseRef(port)?.node ?? null) : to ? defaultPort(to.inputs) : null,
        repeat,
        repeatUntil,
        status: Statuses.Added,
        locked: null,
        place: null,
      });
    } else if ("disconnect" in edit) {
      const { source, target, port } = edit.disconnect;
      const key = edgeKey(target, source, port);
      edges = edges.map((e) => (e.key === key ? { ...e, status: Statuses.Removed } : e));
    } else if ("setSetting" in edit) {
      const { node, key, values, index, scope } = edit.setSetting;
      nodes = nodes.map((n) => {
        if (n.id !== node) return n;
        const exists = n.settings.some((s) => s.key === key && s.index === index);
        const settings: ViewSetting[] = exists
          ? n.settings.map((s) => (s.key === key && s.index === index ? { ...s, queued: { values, scope } } : s))
          : [
              ...n.settings,
              {
                key,
                index,
                values,
                written: values,
                locked: null,
                definition: null,
                hasBlock: false,
                queued: { values, scope },
                removed: false,
              },
            ];
        return { ...n, settings, status: changed(n.status) };
      });
    } else if ("removeSetting" in edit) {
      const { node, key, index } = edit.removeSetting;
      nodes = nodes.map((n) =>
        n.id === node
          ? {
              ...n,
              settings: n.settings.map((s) => (s.key === key && s.index === index ? { ...s, removed: true } : s)),
              status: changed(n.status),
            }
          : n,
      );
    } else if ("setNodeValues" in edit) {
      const { node, values } = edit.setNodeValues;
      nodes = nodes.map((n) => (n.id === node ? { ...n, values, status: changed(n.status) } : n));
    } else if ("detach" in edit) {
      const { id } = edit.detach;
      nodes = nodes.map((n) => (n.id === id ? { ...n, use: null, locked: null, status: changed(n.status) } : n));
    }
    // A graph type's own edits (ports, settings, its name) show in the preview's diff, not on the cards
  }
  return { nodes, edges };
}

/**
 * The graph the canvas shows with the nodes of graph types in `expanded` (by id: one node, never its whole type) each
 * expanded in place: its card becomes a group (frames.ts Group, drawn as a box) holding its own inner cards, with their
 * live values by path id, and its inner wires. A wire into or out of it re-ends on the inner node its port goes
 * through (`InnerPort`), followed further in while that node is itself expanded. Its inner nodes of graph types expand
 * by the same set. A group sits in the frame its node is drawn in, or in the group it is inside.
 */
export function expandInPlace(
  graph: StagedGraph,
  base: ConfigGraph,
  expanded: ReadonlySet<string>,
): { readonly graph: StagedGraph; readonly groups: readonly Group[] } {
  const nodes: ViewNode[] = [];
  const groups: Group[] = [];
  const innerEdges: ViewEdge[] = [];
  // Where an end on a group goes: `<group id>|<INPUT|OUTPUT>|<port>` to the inner node and its port
  const through = new Map<string, { readonly node: string; readonly port: string | null }>();
  const saved = new Map(base.nodes.map((n) => [n.id, n]));

  const open = (id: string, pathId: string, inner: InnerGraph, parent: string | null): void => {
    const members: string[] = [];
    groups.push({ id, label: id, parent, folded: false, members });
    for (const n of inner.nodes.filter((m) => m.within === pathId)) {
      const holds = inner.nodes.some((m) => m.within === n.id);
      if (holds && expanded.has(n.id)) open(n.id, n.id, inner, id);
      else {
        nodes.push(savedNode(n, holds));
        members.push(n.id);
      }
    }
    for (const p of inner.ports.filter((q) => q.within === pathId))
      through.set(`${id}|${p.kind}|${p.name}`, { node: p.node, port: p.port });
  };

  for (const node of graph.nodes) {
    const inner = saved.get(node.renamedFrom ?? node.id)?.inner ?? null;
    if (inner === null || !expanded.has(node.id) || node.status === Statuses.Removed) {
      nodes.push(node);
      continue;
    }
    open(node.id, node.renamedFrom ?? node.id, inner, node.frame);
    innerEdges.push(...inner.edges.map(savedEdge));
  }

  const follow = (
    node: string,
    port: string | null,
    kind: "INPUT" | "OUTPUT",
  ): { readonly node: string; readonly port: string | null } => {
    let end = { node, port };
    for (let next = through.get(`${end.node}|${kind}|${end.port ?? ""}`); next; ) {
      end = next;
      next = through.get(`${end.node}|${kind}|${end.port ?? ""}`);
    }
    return end;
  };
  const shown = new Set(nodes.map((n) => n.id));
  const innerSet = new Set(innerEdges);
  const edges: ViewEdge[] = [];
  for (const edge of [...graph.edges, ...innerEdges]) {
    const source = edge.sourceNode === null ? null : follow(edge.sourceNode, edge.sourcePort, "OUTPUT");
    const target = follow(edge.target, edge.targetPort, "INPUT");
    const inner = innerSet.has(edge);
    // An inner wire inside a node that stays folded is not drawn
    if (inner && (!shown.has(target.node) || (source !== null && !shown.has(source.node)))) continue;
    edges.push({
      ...edge,
      sourceNode: source?.node ?? null,
      sourcePort: source?.port ?? null,
      target: target.node,
      targetPort: target.port,
    });
  }
  return { graph: { nodes, edges }, groups };
}

/**
 * The graph of the graph type `type`, as the editor edits it (its nodes and connections by local id), shaped like the
 * running graph's so the same canvas, queue and inspector work on it. Each of the type's inputs is drawn as a card of
 * its own, named as the input, whose one output `out` is what the type's lines read; it is the type's port, not a node.
 */
export function typeGraph(base: ConfigGraph, type: GraphType): ConfigGraph {
  const inputs = new Set(type.inputs.map((p) => p.name));
  const locked = `is an input of graph type ${type.name}`;
  return {
    path: base.path,
    version: base.version,
    editable: base.editable,
    error: null,
    frames: [],
    graphTypes: base.graphTypes,
    // A type's graph runs nowhere by itself: it has no clock of its own to steer
    clockSources: [],
    nodes: [
      ...type.inputs.map((p) => ({
        id: p.name,
        type: "input",
        place: type.place,
        locked,
        values: "",
        use: null,
        settings: [],
        inputs: [],
        outputs: [{ ...p, name: "out", default: true }],
        error: null,
        planNodes: [],
        frame: null,
        within: null,
        inner: null,
      })),
      ...type.nodes,
    ],
    edges: type.edges.map((e) =>
      e.sourceNode !== null && inputs.has(e.sourceNode) ? { ...e, sourcePort: e.sourcePort ?? "out" } : e,
    ),
  };
}

function changed(status: Status): Status {
  return status === Statuses.Saved ? Statuses.Changed : status;
}

/**
 * Whether ``input`` takes what ``output`` emits, by the rules the server's graph builder applies when the config loads
 * (`InputPortSpec.accepts_payload_type`, `coercion_target` and `GraphBuilder._check_type`): never a type the port
 * refuses; else as it is, when one of its types takes it; else retyped, when exactly one of its types coerces from it
 * (a port of several colour types does not know which model a plain matrix is) and a known width matches that type's.
 * A source of a known width must also have the port's own width. A port of a type the server did not list is not
 * judged here (the server checks every edit).
 */
export function accepts(output: Port, input: Port, types: ReadonlyMap<string, PayloadType>): boolean {
  const emitted = output.types[0];
  if (emitted === undefined || input.types.length === 0) return true;
  if (input.refuses.includes(emitted)) return false;
  const own = input.types.map((name) => types.get(name));
  if (own.some((type) => type === undefined)) return true;
  const known = own as readonly PayloadType[];
  const fits = (width: number | null): boolean =>
    width === null || output.components === null || width === output.components;
  if (!fits(input.requiredComponents)) return false;
  if (known.some((type) => type.takes.includes(emitted))) return true;
  const retyped = known.filter((type) => type.coercesFrom.includes(emitted));
  return retyped.length === 1 && fits(retyped[0]!.components);
}

/** Where a node named ``name`` now came from: its name in the saved files, or that it was added in ``edits``. */
function originOf(edits: readonly Edit[], name: string): { readonly name: string; readonly added: boolean } {
  let current = name;
  for (let i = edits.length - 1; i >= 0; i -= 1) {
    const e = edits[i]!;
    if ("renameNode" in e && e.renameNode.newId === current) current = e.renameNode.id;
    else if ("addNode" in e && e.addNode.id === current) return { name: current, added: true };
  }
  return { name: current, added: false };
}

/** ``edit`` with every reference to the node ``from`` made to ``to``. */
function retarget(edit: Edit, from: string, to: string): Edit {
  const node = (id: string): string => (id === from ? to : id);
  if ("removeNode" in edit) return { removeNode: { id: node(edit.removeNode.id) } };
  if ("renameNode" in edit) return { renameNode: { ...edit.renameNode, id: node(edit.renameNode.id) } };
  if ("connect" in edit)
    return {
      connect: { ...edit.connect, source: renameRef(edit.connect.source, from, to), target: node(edit.connect.target) },
    };
  if ("disconnect" in edit)
    return {
      disconnect: {
        ...edit.disconnect,
        source: renameRef(edit.disconnect.source, from, to),
        target: node(edit.disconnect.target),
      },
    };
  if ("setSetting" in edit) return { setSetting: { ...edit.setSetting, node: node(edit.setSetting.node) } };
  if ("removeSetting" in edit) return { removeSetting: { ...edit.removeSetting, node: node(edit.removeSetting.node) } };
  if ("setNodeValues" in edit) return { setNodeValues: { ...edit.setNodeValues, node: node(edit.setNodeValues.node) } };
  if ("detach" in edit) return { detach: { id: node(edit.detach.id) } };
  return edit;
}

/**
 * Renaming a node back to the name the saved files give it: the queued renames that led from that name are dropped,
 * and the edits queued between them name the node by it again. Undefined when ``edit`` is not such a rename.
 */
function renameBack(
  edits: readonly Edit[],
  edit: { readonly id: string; readonly newId: string },
): readonly Edit[] | undefined {
  const chain = new Set<number>();
  let name = edit.id;
  for (let i = edits.length - 1; i >= 0; i -= 1) {
    const e = edits[i]!;
    if ("renameNode" in e && e.renameNode.newId === name) {
      chain.add(i);
      name = e.renameNode.id;
    } else if ("addNode" in e && e.addNode.id === name) return undefined;
  }
  if (chain.size === 0 || name !== edit.newId) return undefined;
  const origin = name;
  let current = origin;
  const kept: Edit[] = [];
  edits.forEach((e, i) => {
    if (chain.has(i) && "renameNode" in e) current = e.renameNode.newId;
    else kept.push(current === origin ? e : retarget(e, current, origin));
  });
  return kept;
}

/** ``settings`` with the ``index``-th line of ``key`` given ``values`` (appended when there is none), or removed. */
function foldSetting(
  settings: readonly Setting[],
  key: string,
  index: number,
  values: string | null,
): readonly Setting[] {
  let seen = -1;
  let found = false;
  const next: Setting[] = [];
  for (const s of settings) {
    if (s.key === key) seen += 1;
    if (s.key === key && seen === index) {
      found = true;
      if (values !== null) next.push({ key, values });
    } else next.push(s);
  }
  if (!found && values !== null) next.push({ key, values });
  return next;
}

/**
 * ``edits`` with ``edit`` queued, keeping only the net change (patchbay's ChangeList rule): queuing the reverse of a
 * queued change drops it rather than adding a second.
 *
 * - Removing a node added in this batch drops the add and every queued change that names it.
 * - A change to a node added in this batch folds into the add, which stays one added change with the new settings or
 *   values.
 * - Disconnecting a connection queued in this batch drops the connect; connecting again a saved connection whose
 *   disconnect is queued (with the same repeat) drops the disconnect.
 * - Renaming a node back to the name the saved files give it drops the renames that led from it.
 * - A later value for a setting line, or for a node's values, replaces the queued one; a value the saved files
 *   already hold (``base``) drops it.
 */
export function queue(edits: readonly Edit[], edit: Edit, base?: ConfigGraph): readonly Edit[] {
  const addOf = (id: string): number => edits.findIndex((e) => "addNode" in e && e.addNode.id === id);
  const savedNode = (name: string): ConfigNode | undefined => {
    const origin = originOf(edits, name);
    return origin.added ? undefined : base?.nodes.find((n) => n.id === origin.name);
  };

  if ("removeNode" in edit) {
    const { id } = edit.removeNode;
    if (addOf(id) >= 0) {
      return edits.filter((e) => {
        if ("addNode" in e) return e.addNode.id !== id;
        if ("connect" in e) return e.connect.target !== id && parseRef(e.connect.source)?.node !== id;
        if ("disconnect" in e) return e.disconnect.target !== id && parseRef(e.disconnect.source)?.node !== id;
        if ("setSetting" in e) return e.setSetting.node !== id;
        if ("removeSetting" in e) return e.removeSetting.node !== id;
        if ("setNodeValues" in e) return e.setNodeValues.node !== id;
        if ("renameNode" in e) return e.renameNode.id !== id && e.renameNode.newId !== id;
        if ("detach" in e) return e.detach.id !== id;
        if ("removeNode" in e) return e.removeNode.id !== id;
        return true;
      });
    }
  }
  if ("renameNode" in edit) {
    const back = renameBack(edits, edit.renameNode);
    if (back) return back;
  }
  if ("setSetting" in edit || "removeSetting" in edit || "setNodeValues" in edit) {
    const id =
      "setSetting" in edit
        ? edit.setSetting.node
        : "removeSetting" in edit
          ? edit.removeSetting.node
          : edit.setNodeValues.node;
    const at = addOf(id);
    const added = edits[at];
    if (added && "addNode" in added) {
      const add = added.addNode;
      const folded: Edit = {
        addNode:
          "setSetting" in edit
            ? {
                ...add,
                settings: foldSetting(add.settings, edit.setSetting.key, edit.setSetting.index, edit.setSetting.values),
              }
            : "removeSetting" in edit
              ? { ...add, settings: foldSetting(add.settings, edit.removeSetting.key, edit.removeSetting.index, null) }
              : { ...add, values: edit.setNodeValues.values },
      };
      return edits.map((e, i) => (i === at ? folded : e));
    }
  }
  if ("setSetting" in edit) {
    const { node, key, index, values } = edit.setSetting;
    const kept = edits.filter(
      (e) =>
        !("setSetting" in e && e.setSetting.node === node && e.setSetting.key === key && e.setSetting.index === index),
    );
    const saved = savedNode(node)?.settings.find((s) => s.key === key && s.index === index);
    return saved !== undefined && saved.values === values ? kept : [...kept, edit];
  }
  if ("setNodeValues" in edit) {
    const { node, values } = edit.setNodeValues;
    const kept = edits.filter((e) => !("setNodeValues" in e && e.setNodeValues.node === node));
    return savedNode(node)?.values === values ? kept : [...kept, edit];
  }
  if ("disconnect" in edit) {
    const { source, target, port } = edit.disconnect;
    const index = edits.findIndex(
      (e) => "connect" in e && e.connect.source === source && e.connect.target === target && e.connect.port === port,
    );
    if (index >= 0) return edits.filter((_, i) => i !== index);
  }
  if ("connect" in edit) {
    const { source, target, port, repeat, repeatUntil } = edit.connect;
    const index = edits.findIndex(
      (e) =>
        "disconnect" in e &&
        e.disconnect.source === source &&
        e.disconnect.target === target &&
        e.disconnect.port === port,
    );
    const saved = base?.edges.find((e) => e.source === source && e.target === target && e.port === port);
    if (index >= 0 && saved !== undefined && saved.repeat === repeat && saved.repeatUntil === repeatUntil)
      return edits.filter((_, i) => i !== index);
  }
  return [...edits, edit];
}

/** A connection's text from handle names: the port is left out where it is the default. */
export function connectEdit(from: ViewNode, sourcePort: string, to: ViewNode, targetPort: string): Edit {
  const source = defaultPort(from.outputs) === sourcePort ? from.id : `${from.id}.${sourcePort}`;
  const port = defaultPort(to.inputs) === targetPort ? null : targetPort;
  return { connect: { source, target: to.id, port, repeat: null, repeatUntil: null } };
}

/** A free id for a new node of ``type``: the type in snake case, numbered. */
export function nextId(type: string, taken: ReadonlySet<string>): string {
  const stem = type
    .replace(/([a-z0-9])([A-Z])/g, "$1_$2")
    .replace(/[^A-Za-z0-9_]/g, "_")
    .toLowerCase();
  for (let n = 1; ; n += 1) {
    const id = `${stem}_${n}`;
    if (!taken.has(id)) return id;
  }
}

/** A queued edit as the queue lists it: what it does (patchbay's change kinds), what it names, and what changes. */
export type ChangeWords = {
  readonly change: "added" | "removed" | "renamed" | "changed";
  readonly label: string;
  readonly detail: string;
};

function connectionLabel(c: {
  readonly source: string;
  readonly target: string;
  readonly port: string | null;
}): string {
  return `${c.source} → ${c.target}${c.port ? `.${c.port}` : ""}`;
}

/** An edit's words for the queue's list. */
export function changeOf(edit: Edit): ChangeWords {
  if ("addNode" in edit) {
    const settings = edit.addNode.settings.map((s) => `${s.key} ${s.values}`);
    const values = edit.addNode.values ? [edit.addNode.values] : [];
    return {
      change: "added",
      label: edit.addNode.id,
      detail: [`node ${edit.addNode.type}`, ...values, ...settings].join(" · "),
    };
  }
  if ("removeNode" in edit) return { change: "removed", label: edit.removeNode.id, detail: "node" };
  if ("renameNode" in edit)
    return { change: "renamed", label: `${edit.renameNode.id} → ${edit.renameNode.newId}`, detail: "node" };
  if ("connect" in edit) {
    const c = edit.connect;
    const repeat = c.repeat ? ` ×${c.repeat}` : c.repeatUntil ? ` →${c.repeatUntil}` : "";
    return { change: "added", label: connectionLabel(c), detail: `connection${repeat}` };
  }
  if ("disconnect" in edit) return { change: "removed", label: connectionLabel(edit.disconnect), detail: "connection" };
  if ("setSetting" in edit) {
    const s = edit.setSetting;
    return {
      change: "changed",
      label: `${s.node}.${s.key}${s.index > 0 ? `[${s.index}]` : ""}`,
      detail: `${s.values}${s.scope === "definition" ? " (at its definition)" : ""}`,
    };
  }
  if ("removeSetting" in edit) {
    const s = edit.removeSetting;
    return { change: "removed", label: `${s.node}.${s.key}${s.index > 0 ? `[${s.index}]` : ""}`, detail: "setting" };
  }
  if ("setNodeValues" in edit)
    return {
      change: "changed",
      label: `${edit.setNodeValues.node} values`,
      detail: edit.setNodeValues.values || "(none)",
    };
  if ("detach" in edit) return { change: "changed", label: edit.detach.id, detail: "detached from its @use" };
  if ("addPort" in edit)
    return {
      change: "added",
      label: edit.addPort.name,
      detail: `${edit.addPort.kind === "INPUT" ? "input" : "output"} port${edit.addPort.source ? ` reading ${edit.addPort.source}` : ""}`,
    };
  if ("removePort" in edit) return { change: "removed", label: edit.removePort.name, detail: "port" };
  if ("renamePort" in edit)
    return { change: "renamed", label: `${edit.renamePort.name} → ${edit.renamePort.newName}`, detail: "port" };
  if ("setParam" in edit)
    return {
      change: "changed",
      label: edit.setParam.name,
      detail: `setting of the type, gives ${edit.setParam.node}.${edit.setParam.key}`,
    };
  if ("removeParam" in edit) return { change: "removed", label: edit.removeParam.name, detail: "setting of the type" };
  if ("renameGraphType" in edit)
    return { change: "renamed", label: `→ ${edit.renameGraphType.newName}`, detail: "graph type" };
  if ("setClockRate" in edit)
    return {
      change: "changed",
      label: edit.setClockRate.node ?? "the graph",
      detail: `clock rate ${edit.setClockRate.rate}`,
    };
  return { change: "removed", label: "the graph type", detail: "graph type" };
}

/**
 * A graph type's settings as a JSON Schema, like a built-in type's: one property per `param` line, saying the inner
 * setting it feeds, and `required` listing those a node of the type must write.
 */
export function graphTypeSchema(type: GraphType): JsonSchema {
  return {
    type: "object",
    properties: Object.fromEntries(type.params.map((p) => [p.name, { description: `Gives its value to ${p.targets.map((t) => `${t.node}.${t.key}`).join(", ")}` }])),
    required: type.params.filter((p) => p.required).map((p) => p.name),
  };
}

/** The settings a node of a type with this schema must write: its `required` list. The one place the editor reads it. */
export function requiredSettings(schema: JsonSchema | null): ReadonlySet<string> {
  return new Set(schema?.required ?? []);
}
