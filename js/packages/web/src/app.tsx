// The rasl web UI: the graph as the config files write it, live health, and the editor.
// Edits queue (drawn dashed until saved), are checked against the server as they are made,
// and are written to the files only on Save; the watcher then reloads the running graph.
// A node of a graph type is an ordinary card; its Expand control shows that one node's inner nodes, live values and
// wires in place (model.ts expandInPlace), not kept across a reload. Editing a graph type is a separate step: the
// inspector's "Edit graph type" puts that type's graph on the canvas, whose edits are sent with the type's name and
// change every node of the type, until "Back to the graph".
// Live parts come pushed from rasl (live.ts): each save's steps and the reload's failures (change events), the settings
// waiting for a restart, each node's health (node events), every graph's clock, steered from the top bar (the show's)
// and each nested graph's box, and the selected node's preview with the queued changes (use-preview.ts).
import { Banner, CommandPalette, type PalettePoint, ShortcutSheet } from "@mcurcio/patchbay/composites";
import {
  ariaKeyShortcuts,
  keyLabel,
  type Shortcut,
  useMediaBreakpoint,
  usePersistentState,
  useShortcuts,
  useTheme,
} from "@mcurcio/patchbay/hooks";
import {
  type CanConnect,
  CanvasTools,
  type ConnectCandidate,
  ConnectHints,
  ConnectStatus,
  connectTargets,
  EmptyCanvasHint,
  mergeFlowProps,
  type OnAddAt,
  type PortRef,
  useAddAt,
  useConnectHints,
  useFollowFit,
  Wire,
  type WireEdge,
  type WireTone,
} from "@mcurcio/patchbay/graph";
import { SearchGlyph } from "@mcurcio/patchbay/icons";
import { Button, IconButton, Pill, SectionTitle, ThemeSwitch } from "@mcurcio/patchbay/primitives";
import { AppShell, clampInspectorWidth } from "@mcurcio/patchbay/shell";
import {
  Background,
  type Connection,
  type FitViewOptions,
  type Node,
  type NodeChange,
  ReactFlow,
  ReactFlowProvider,
  useReactFlow,
  useUpdateNodeInternals,
} from "@xyflow/react";
import { type ReactElement, useCallback, useEffect, useMemo, useRef, useState } from "react";

import {
  applyEdits,
  type ClockCommand,
  type ConfigGraph,
  type ConfigNode,
  type Edit,
  type EditOutcome,
  fetchConfigGraph,
  fetchNodeTypes,
  fetchPayloadTypes,
  type JsonSchema,
  type NodeType,
  type PayloadType,
  previewEdits,
  sendClockCommand,
} from "./api";
import { clockCommands, clockView, keepBlocked, type RateEdit } from "./clocks";
import { ClockControl } from "./components/clock-control";
import { PreviewStrips } from "./components/preview-strip";
import { SaveStatus } from "./components/save-status";
import { AddNodeDialog, type AddNodeRequest } from "./components/add-node-dialog";
import { FrameBox, type FrameBoxData } from "./components/frame-box";
import { Inspector, inspectorTitle } from "./components/inspector";
import { NodeCard, type NodeCardData } from "./components/node-card";
import { QueuedChanges } from "./components/queued-changes";
import {
  type FoldState,
  frameAt,
  frameGroups,
  frameOfNode,
  loadFoldState,
  nodeCount,
  saveFoldState,
  shownGroups,
  visible,
} from "./frames";
import { FOLDED_SIZE, layout, type Positions } from "./layout";
import { useLive } from "./live";
import {
  accepts,
  connectEdit,
  expandInPlace,
  graphTypeSchema,
  queue,
  rollUp,
  stage,
  type StagedGraph,
  typeGraph,
  type ViewEdge,
  type ViewNode,
} from "./model";
import { cardHealth } from "./node-health";
import { type Choice, editorCommands, KEYS, shortcutLines, typeCommands } from "./palette";
import { previewTargets } from "./preview";
import { THEME_KEY } from "./theme";
import { usePreview } from "./use-preview";

const NODE_TYPES = { card: NodeCard, frame: FrameBox };
const EDGE_TYPES = { wire: Wire };

/** A connection's tone on its Wire: a queued change in the change's tone, one the graph refuses in the refused one. */
const EDGE_TONES: Readonly<Record<ViewEdge["status"], WireTone | undefined>> = {
  saved: undefined,
  added: "added",
  removed: "removed",
  renamed: "changed",
  changed: "changed",
};

/** How every fit frames the graph: patchbay's useFollowFit after each layout, and CanvasTools' fit tool. */
const FIT: FitViewOptions = { padding: 0.12 };

/** The side column's width in px where nothing is kept; AppShell holds it to 280-560 px. */
const SIDE_WIDTH = 360;

/** Where the side column's width and, on a wide window, whether it is shown are kept (patchbay's usePersistentState). */
const SIDE_KEYS = { width: "rasl-web/1/side-width", open: "rasl-web/1/side-open" } as const;

/** The side column's name, as AppShell's inspector region and narrow window's sheet, and its splitter's. */
const SIDE_LABELS = { inspector: "Side panel", resizeInspector: "Resize the side panel" } as const;

const keptWidth = (value: unknown): number | undefined =>
  typeof value === "number" && Number.isFinite(value) ? clampInspectorWidth(value) : undefined;
const keptOpen = (value: unknown): boolean | undefined => (typeof value === "boolean" ? value : undefined);

type Selection = { readonly node?: string; readonly edge?: string };

/**
 * Adding a node: first its type is picked in patchbay's CommandPalette (anchored where the pane was double-clicked or
 * a wire dropped, else centred), then the add-node dialog takes its id and settings.
 */
type Adding = {
  /**
   * Opened by Mod+K or the top bar's Commands button: the whole palette, adding a node its first group. Otherwise the
   * palette is adding alone.
   */
  readonly all?: boolean;
  /** Set when a dropped wire opened it: the new node is connected to it. */
  readonly from: { readonly node: string; readonly port: string } | null;
  /**
   * The frame (`Frame.id`) the node is added in, where the server writes it when it has no connection (null: the root
   * file): the open frame double-clicked in, the frame of the node a dropped wire comes from, else the selected node's.
   */
  readonly frame: string | null;
  readonly at?: PalettePoint;
  /** The type picked (a node type or a graph type); null while the palette is open. */
  readonly type: Choice | null;
  /**
   * Back from the dialog: the palette opens once the dialog has given the focus back to what opened it (in its
   * effect's cleanup), so the palette returns it there too and keeps the focus it takes.
   */
  readonly back?: boolean;
};

function portOf(node: ViewNode | undefined, handle: string | null): ViewNode["inputs"][number] | undefined {
  if (!node || handle === null) return undefined;
  const [side, name] = [handle.slice(0, handle.indexOf(":")), handle.slice(handle.indexOf(":") + 1)];
  return (side === "in" ? node.inputs : node.outputs).find((p) => p.name === name);
}

/** The ports a refused connection names, by node and handle, with the refusal's words. */
function problemPorts(outcome: EditOutcome | null): ReadonlyMap<string, ReadonlyMap<string, string>> {
  const ports = new Map<string, Map<string, string>>();
  const error = outcome?.error;
  const connection = error?.connection;
  if (!error || !connection) return ports;
  const add = (node: string, handle: string): void => {
    ports.set(node, (ports.get(node) ?? new Map<string, string>()).set(handle, error.message));
  };
  if (connection.source.port) add(connection.source.node, `out:${connection.source.port}`);
  if (connection.target.port) add(connection.target.node, `in:${connection.target.port}`);
  return ports;
}

function Editor(): ReactElement {
  const [graph, setGraph] = useState<ConfigGraph | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [types, setTypes] = useState<readonly NodeType[]>([]);
  const [payloadTypes, setPayloadTypes] = useState<ReadonlyMap<string, PayloadType>>(new Map());
  const [edits, setEdits] = useState<readonly Edit[]>([]);
  const [previews, setPreviews] = useState<ReadonlyMap<string, ConfigNode>>(new Map());
  const [outcome, setOutcome] = useState<EditOutcome | null>(null);
  const [busy, setBusy] = useState<"check" | "save" | null>(null);
  const [sideWidth, setSideWidth] = usePersistentState<number>(SIDE_KEYS.width, SIDE_WIDTH, keptWidth);
  const [stale, setStale] = useState(false);
  const live = useLive();
  const { connected, metrics } = live;
  const reloadError = live.changes.reloadError;
  const restartChanges = live.changes.restartChanges;
  const [selection, setSelection] = useState<Selection>({});
  // The nodes of graph types shown expanded in place, by id (one node, never its whole type); not kept
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set());
  // The graph type whose graph the canvas shows and the edits change; null for the running graph
  const [editingType, setEditingType] = useState<string | null>(null);
  const [dialog, setDialog] = useState<Adding | null>(null);
  const [keysShown, setKeysShown] = useState(false);
  const [positions, setPositions] = useState<Positions>(new Map());
  // The graph shape the view was last laid out (and, while the view follows the layout, fitted) for: the canvas says
  // data-layout="ready" when it matches the shape now shown (tests wait for it)
  const [fittedShape, setFittedShape] = useState<string | null>(null);
  const positionsShape = useRef<string | null>(null);
  // Each node's measured size, as React Flow reports it. The nodes are rebuilt from the
  // graph on every render, so the size is passed back with them: without it React Flow
  // keeps a rebuilt node hidden until it measures it again, which it may never do.
  const [measured, setMeasured] = useState<ReadonlyMap<string, { width: number; height: number }>>(new Map());
  const onNodesChange = useCallback((changes: NodeChange[]): void => {
    const sizes = changes.flatMap((c) =>
      c.type === "dimensions" && c.dimensions ? [[c.id, c.dimensions] as const] : [],
    );
    if (sizes.length === 0) return;
    setMeasured((current) => {
      const next = new Map(current);
      for (const [id, size] of sizes) next.set(id, size);
      return next;
    });
  }, []);
  // A rebuilt node that reaches React Flow before its size is passed back loses its handles' bounds, and React Flow
  // may not measure it again (its size has not changed), so a wire could not be dragged from it: once the sizes are
  // passed back, the handles are measured again. (NodeBox measures them again only when its ports change.)
  const updateNodeInternals = useUpdateNodeInternals();
  useEffect(() => {
    if (measured.size > 0) updateNodeInternals([...measured.keys()]);
  }, [measured, updateNodeInternals]);
  const [saved, setSaved] = useState<readonly string[]>([]);
  const [theme, setTheme] = useTheme({ key: THEME_KEY });
  // The side column is AppShell's inspector. On a wide window it is shown beside the canvas until the top bar's button
  // hides it, which is kept. Below 760 px AppShell draws it as a Sheet over the canvas (from its bottom below 600 px),
  // which starts closed: a press on the canvas, its close button or Escape inside it close it. At every width a
  // selection shows it and the top bar's button toggles it.
  const narrow = useMediaBreakpoint().width !== "wide";
  const [wideOpen, setWideOpen] = usePersistentState<boolean>(SIDE_KEYS.open, true, keptOpen);
  const [sheetOpen, setSheetOpen] = useState(false);
  const sideOpen = narrow ? sheetOpen : wideOpen;
  const setSideOpen = narrow ? setSheetOpen : setWideOpen;
  useEffect(() => {
    if (selection.node !== undefined || selection.edge !== undefined) setSideOpen(true);
  }, [selection]);
  const flow = useReactFlow();
  const versionRef = useRef<string | null>(null);
  const editsRef = useRef(edits);
  editsRef.current = edits;

  const load = useCallback(async (): Promise<void> => {
    try {
      const fresh = await fetchConfigGraph();
      setLoadError(fresh === null ? "This server has no watched config: start rasl without --no-watch to edit." : null);
      if (fresh) {
        if (versionRef.current !== null && versionRef.current !== fresh.version && editsRef.current.length > 0)
          setStale(true);
        versionRef.current = fresh.version;
      }
      setGraph(fresh);
    } catch (error) {
      setLoadError(String(error));
    }
  }, []);

  useEffect(() => {
    void load();
    fetchNodeTypes().then(setTypes, (e: unknown) => setLoadError(String(e)));
    fetchPayloadTypes().then(
      (list) => setPayloadTypes(new Map(list.map((t) => [t.name, t]))),
      (e: unknown) => setLoadError(String(e)),
    );
  }, [load]);
  // The files on disk changed (a save, here or anywhere): read the graph as they now write it
  const filesOnDisk = live.changes.files;
  useEffect(() => {
    if (filesOnDisk !== null && filesOnDisk !== versionRef.current) void load();
  }, [filesOnDisk, load]);

  // The graph the canvas edits: the running graph, or the graph of the type being edited
  const graphType = (editingType !== null && graph?.graphTypes.find((t) => t.name === editingType)) || null;
  const base: ConfigGraph | null = useMemo(
    () => (graph && graphType ? typeGraph(graph, graphType) : graph),
    [graph, graphType],
  );
  const scope = graphType?.name ?? null;

  // The running show's clocks by graph path, and where the files write each one's rate. Steered only while the canvas
  // shows the running graph: a graph type's own graph runs nowhere by itself
  const clocks = useMemo(() => new Map(live.clocks.map((c) => [c.graph, c])), [live.clocks]);
  const clockSources = useMemo(() => new Map((graph?.clockSources ?? []).map((c) => [c.graph, c])), [graph]);
  const [keeping, setKeeping] = useState(false);
  const command = useCallback((path: string, sent: ClockCommand): void => {
    sendClockCommand(path, sent).then(
      (reply) => {
        if (!reply.accepted) setLoadError(`The clock did not take the command: ${reply.refusal ?? "refused"}`);
      },
      (e: unknown) => setLoadError(String(e)),
    );
  }, []);
  const staged: StagedGraph | null = useMemo(
    () => (base ? stage(base, edits, previews) : null),
    [base, edits, previews],
  );
  // The staged graph with the expanded nodes of graph types shown in place, each a group around its inner cards
  const expansion = useMemo(
    () => (staged && base ? expandInPlace(staged, base, expanded) : null),
    [staged, base, expanded],
  );
  const toggleExpanded = useCallback((id: string): void => {
    setExpanded((current) => {
      const next = new Set(current);
      if (!next.delete(id)) next.add(id);
      return next;
    });
  }, []);
  // The graph type each node is of, by id, the running graph's and every inner node's: what "Edit graph type" opens
  const typeOfNode = useMemo(() => {
    const types = new Map<string, string>();
    for (const n of graph?.nodes ?? []) {
      types.set(n.id, n.type);
      for (const m of n.inner?.nodes ?? []) types.set(m.id, m.type);
    }
    return types;
  }, [graph]);
  const graphTypeNames = useMemo(() => new Set(graph?.graphTypes.map((t) => t.name) ?? []), [graph]);
  const editTypeOf = (node: ViewNode | null): string | null => {
    if (node === null || scope !== null) return null;
    if (graphTypeNames.has(node.type)) return node.type;
    const container = node.within === null ? undefined : typeOfNode.get(node.within);
    return container !== undefined && graphTypeNames.has(container) ? container : null;
  };
  // The settings' schema of a node's type: a built-in type's, or a graph type's made from its params
  const schemaOf = (node: ViewNode | null): JsonSchema | null => {
    if (node === null) return null;
    const graphType = graph?.graphTypes.find((t) => t.name === node.type);
    if (graphType) return graphTypeSchema(graphType);
    return types.find((t) => t.name === node.type || t.aliases.includes(node.type))?.schema ?? null;
  };

  // The frames folded in this browser for this config file (frames.ts): every other frame is open, so a config opens
  // with all of them open. A toggle is kept at once.
  const configPath = graph?.path ?? null;
  const [folds, setFolds] = useState<{ readonly path: string | null; readonly folded: FoldState }>({
    path: null,
    folded: new Set(),
  });
  const foldedFrames = useMemo(
    () =>
      configPath === null || folds.path === configPath ? folds.folded : loadFoldState(configPath, window.localStorage),
    [folds, configPath],
  );
  const toggleFrame = useCallback(
    (id: string): void => {
      if (configPath === null) return;
      const next = new Set(foldedFrames);
      if (!next.delete(id)) next.add(id);
      saveFoldState(configPath, next, window.localStorage);
      setFolds({ path: configPath, folded: next });
    },
    [configPath, foldedFrames],
  );
  const frames = useMemo(
    () => (staged && base ? frameGroups(staged, base.frames, foldedFrames) : []),
    [staged, base, foldedFrames],
  );
  // Frames first, then the expanded nodes' groups: each after the group it sits in
  const groups = useMemo(() => [...frames, ...(expansion?.groups ?? [])], [frames, expansion]);
  const expandedIds = useMemo(() => new Set(expansion?.groups.map((g) => g.id) ?? []), [expansion]);
  // The graph as the canvas draws it: a folded frame's nodes hidden, their wires ending on its box
  const shown: StagedGraph | null = useMemo(
    () => (expansion ? visible(expansion.graph, groups) : null),
    [expansion, groups],
  );

  // Layout follows the structure only, so a metrics tick does not move anything
  const shape = shown
    ? JSON.stringify([
        shown.nodes.map((n) => [n.id, n.inputs.length, n.outputs.length]),
        shown.edges.map((e) => e.key),
        groups.map((g) => [g.id, g.folded, g.members]),
      ])
    : "";
  useEffect(() => {
    if (!shown) return;
    let current = true;
    layout(shown, groups).then(
      (p) => {
        if (!current) return;
        positionsShape.current = shape;
        setPositions(p);
      },
      () => undefined,
    );
    return () => {
      current = false;
    };
  }, [shape]);

  // Fit the view to each new layout once it is drawn and measured, until the person moves the view (patchbay's
  // useFollowFit; CanvasTools' fit tool follows again). Each fit that lands says the layout is ready; while the view
  // does not follow, a layout is ready once it is placed, as nothing will move the view.
  const follow = useFollowFit({
    key: positions,
    fitOptions: FIT,
    onFitted: () => setFittedShape(positionsShape.current),
  });
  useEffect(() => {
    if (!follow.following && positions.size > 0) setFittedShape(positionsShape.current);
  }, [positions, follow.following]);

  // Check the queue against the server as it changes: the diff, and whether it builds
  useEffect(() => {
    setOutcome(null);
    if (!graph || edits.length === 0) return;
    const timer = window.setTimeout(() => {
      previewEdits(graph.version, edits, scope).then(setOutcome, (e: unknown) => setLoadError(String(e)));
    }, 300);
    return () => window.clearTimeout(timer);
  }, [graph, edits, scope]);

  // Each edit joins the queue as its net change (model.ts queue()), judged against the saved graph
  const push = useCallback(
    (edit: Edit) => {
      setSaved([]);
      setEdits((current) => queue(current, edit, base ?? undefined));
    },
    [base],
  );

  const check = useCallback(async (): Promise<void> => {
    if (!graph) return;
    setBusy("check");
    try {
      setOutcome(await previewEdits(graph.version, edits, scope));
      setStale(false);
    } finally {
      setBusy(null);
    }
  }, [graph, edits, scope]);

  const save = useCallback(async (): Promise<void> => {
    if (!graph) return;
    setBusy("save");
    try {
      const result = await applyEdits(graph.version, edits, scope);
      setOutcome(result);
      if (result.ok) {
        setEdits([]);
        setPreviews(new Map());
        setStale(false);
        setSaved(result.saved);
        await load();
      } else if (result.conflict) {
        setStale(true);
        await load();
      }
    } finally {
      setBusy(null);
    }
  }, [graph, edits, load, scope]);

  // Keep: write a clock's commanded rate into the files where its rate is written (clocks.ts rateEdit), saved at once;
  // the reload that follows ends the command's hold
  const keep = useCallback(
    async (rate: RateEdit): Promise<void> => {
      if (!graph) return;
      setKeeping(true);
      try {
        const result = await applyEdits(graph.version, [rate.edit], rate.graphType);
        if (!result.ok)
          setLoadError(
            `The rate was not kept: ${result.conflict ?? result.refused?.message ?? result.error?.message ?? "refused"}`,
          );
        await load();
      } catch (e) {
        setLoadError(String(e));
      } finally {
        setKeeping(false);
      }
    },
    [graph, load],
  );

  /** The control of the clock at `path`, when the running show has one there and the canvas shows the running graph. */
  const clockControl = (path: string, label: string, size: "md" | "sm"): ReactElement | null => {
    const clock = scope === null ? clocks.get(path) : undefined;
    if (clock === undefined) return null;
    const view = clockView(clock, clockSources.get(path));
    const held = view.keep;
    const blocked = keepBlocked({ editable, saving: keeping, queued: edits.length });
    return (
      <ClockControl
        view={view}
        label={label}
        size={size}
        onPlay={() => command(path, clockCommands.play())}
        onPause={() => command(path, clockCommands.pause())}
        onRate={(rate) => command(path, clockCommands.rate(rate))}
        keep={
          held === null || blocked !== null
            ? { blocked: blocked ?? "No rate set by hand to keep" }
            : { run: () => void keep(held) }
        }
      />
    );
  };

  const addNode = useCallback(
    (request: AddNodeRequest): void => {
      const from = dialog?.from ?? null;
      setPreviews((current) => new Map(current).set(request.id, request.preview));
      push({
        addNode: {
          type: request.type,
          id: request.id,
          values: request.values,
          settings: request.settings,
          frame: dialog?.frame ?? null,
        },
      });
      if (from && staged) {
        const source = staged.nodes.find((n) => n.id === from.node);
        const input = request.preview.inputs.find((p) => p.default) ?? request.preview.inputs[0];
        if (source && input) {
          const target = {
            ...source,
            id: request.id,
            inputs: request.preview.inputs,
            outputs: request.preview.outputs,
          };
          push(connectEdit(source, from.port, target, input.name));
        }
      }
      setSelection({ node: request.id });
      setDialog(null);
    },
    [dialog, push, staged],
  );

  const onConnect = useCallback(
    (connection: Connection): void => {
      if (!staged || !connection.sourceHandle || !connection.targetHandle) return;
      const from = staged.nodes.find((n) => n.id === connection.source);
      const to = staged.nodes.find((n) => n.id === connection.target);
      if (!from || !to) return;
      push(
        connectEdit(
          from,
          connection.sourceHandle.replace(/^out:/, ""),
          to,
          connection.targetHandle.replace(/^in:/, ""),
        ),
      );
    },
    [staged, push],
  );

  // The frame a node (or an inner node, by its path id) is drawn in; null for none or the root file
  const frameOf = (id: string | undefined): string | null => (staged ? frameOfNode(staged, id) : null);

  // A double-click on empty canvas, or a wire from an output dropped there, opens the palette at that point; the wire's
  // output is then joined to the new node. A wire from an input dropped there adds nothing.
  const onAddAt: OnAddAt = (point, from) => {
    if (from !== undefined && (from.side !== "output" || from.handleId === null)) return;
    setDialog({
      from: from ? { node: from.nodeId, port: (from.handleId ?? "").replace(/^out:/, "") } : null,
      frame: from ? frameOf(from.nodeId) : staged ? frameAt(staged, frames, positions, point) : null,
      at: flow.flowToScreenPosition(point),
      type: null,
    });
  };
  const addAt = useAddAt(onAddAt, { enabled: graph?.editable === true });

  const removeSelection = useCallback((): void => {
    if (!staged) return;
    if (selection.edge) {
      const edge = staged.edges.find((e) => e.key === selection.edge);
      if (edge && edge.status !== "removed" && !edge.locked)
        push({ disconnect: { source: edge.source, target: edge.target, port: edge.port } });
    } else if (selection.node) {
      const node = staged.nodes.find((n) => n.id === selection.node);
      if (node && node.status !== "removed" && !node.locked) push({ removeNode: { id: node.id } });
    }
    setSelection({});
  }, [staged, selection, push]);

  const undo = useCallback((): void => setEdits((current) => current.slice(0, -1)), []);
  // Switching the canvas between the running graph and a type's graph keeps no queued edit: it waits for none
  const openType = useCallback((name: string): void => {
    setEditingType(name);
    setSelection({});
  }, []);
  const backToGraph = useCallback((): void => {
    setEditingType(null);
    setSelection({});
  }, []);
  const discard = useCallback((): void => {
    setEdits([]);
    setPreviews(new Map());
    setStale(false);
  }, []);
  const editable = graph?.editable === true;
  // A loaded graph the server cannot save; null while none has loaded, which is not read-only news
  const readOnly = graph !== null && !graph.editable ? graph : null;
  // Save acts only on a graph the server can save, with changes queued that the last check did not refuse, while no
  // request is on its way: the Save button, the palette's Save and Mod+S all run this one function
  const savable = editable && busy === null && edits.length > 0 && outcome?.ok !== false;
  const saveQueued = (): void => {
    if (savable) void save();
  };
  const openCommands = (): void => setDialog({ all: true, from: null, frame: frameOf(selection.node), type: null });

  // The editor's keys (palette.ts KEYS, patchbay U18), on patchbay's useShortcuts: idle while the palette, the
  // add-node dialog or the shortcut sheet is open. Single keys never act while a text field has the focus; Mod is
  // Cmd on Apple platforms and Ctrl elsewhere. A read-only graph queues nothing, so A, Delete and Mod+Z do nothing there.
  // Mod+S is always bound, so it keeps the browser's "Save page" away even when there is nothing to save.
  const shortcuts: readonly Shortcut[] = [
    { keys: KEYS.remove, run: removeSelection, enabled: editable },
    { keys: KEYS.undo, run: undo, enabled: editable },
    // The chords act in a text field too
    { keys: KEYS.palette, run: openCommands, inTextFields: true },
    { keys: KEYS.save, run: saveQueued, inTextFields: true },
    {
      keys: KEYS.add,
      run: () => setDialog({ from: null, frame: frameOf(selection.node), type: null }),
      enabled: editable,
    },
    { keys: KEYS.fit, run: follow.fit },
    { keys: KEYS.shortcuts, run: () => setKeysShown(true) },
  ];
  useShortcuts(shortcuts, { enabled: dialog === null && !keysShown });
  // While those are open Mod+S saves nothing, but still never opens the browser's "Save page"
  useShortcuts([{ keys: KEYS.save, run: () => undefined, inTextFields: true }], {
    enabled: dialog !== null || keysShown,
  });

  useEffect(() => {
    if (dialog?.back) setDialog({ ...dialog, back: false });
  }, [dialog]);

  // An inner node of an expanded node, or an inner wire, can be selected too: looked up in the graph as expanded
  const selectedNode = expansion?.graph.nodes.find((n) => n.id === selection.node) ?? null;
  const selectedEdge = expansion?.graph.edges.find((e) => e.key === selection.edge) ?? null;
  // The selected node's outputs, previewed with the queued changes (only the running graph's: a graph type's own graph
  // is not previewed)
  const selectedTargets = useMemo(
    () => (selectedNode && graph && scope === null ? previewTargets(selectedNode, graph) : null),
    [selectedNode, graph, scope],
  );
  const preview = usePreview({
    version: graph?.version ?? null,
    edits,
    targets: selectedTargets === null || "reason" in selectedTargets ? [] : selectedTargets,
  });
  const removable =
    (selectedEdge !== null && selectedEdge.status !== "removed" && !selectedEdge.locked) ||
    (selectedEdge === null && selectedNode !== null && selectedNode.status !== "removed" && !selectedNode.locked);

  // The palette asks to close before a command runs, so adding sets the step from the palette's own state
  const chooseType = (type: Choice): void => setDialog(dialog && { ...dialog, type });
  const graphTypes = graph?.graphTypes ?? [];
  const commands = dialog?.all
    ? editorCommands(
        {
          types,
          graphTypes,
          editable,
          removable,
          queued: edits.length,
          busy,
          refused: outcome?.ok === false,
          sideOpen,
          theme,
        },
        {
          add: chooseType,
          remove: removeSelection,
          undo,
          check: () => void check(),
          save: saveQueued,
          discard,
          fit: follow.fit,
          toggleSide: () => setSideOpen(!sideOpen),
          setTheme,
          shortcuts: () => setKeysShown(true),
        },
      )
    : typeCommands(types, graphTypes, chooseType);

  const problems = useMemo(() => problemPorts(outcome), [outcome]);
  // One rule for the hints a dragged wire shows, React Flow's check on the drop, the canvas's status line
  // (ConnectStatus) and the inspector's "Connect to" choices (connectTargets): the output's payload must be one the
  // input takes (model.ts accepts()), and a node is never wired to itself. A refusal is its reason, in words.
  const canConnect: CanConnect = (from: PortRef, to: PortRef): boolean | string => {
    if (from.nodeId === to.nodeId) return "A node is not wired to itself";
    const output = portOf(
      staged?.nodes.find((n) => n.id === from.nodeId),
      from.handleId,
    );
    const input = portOf(
      staged?.nodes.find((n) => n.id === to.nodeId),
      to.handleId,
    );
    if (output === undefined || input === undefined || accepts(output, input, payloadTypes)) return true;
    const type = output.types[0] ?? "?";
    if (input.refuses.includes(type)) return `${to.nodeId}.${input.name} refuses ${type}`;
    const emitted = `${type}${output.components !== null ? `[${output.components}]` : ""}`;
    return `${to.nodeId}.${input.name} takes ${input.types.join(" or ")}, not ${emitted}`;
  };
  const hints = useConnectHints(canConnect);

  // The ports a wire may start or end at, for the inspector's "Connect to" choices: those of every node not queued for
  // removal, as on the canvas (the inspector offers none while the graph is read-only)
  const candidates: (ConnectCandidate & { readonly label: string })[] = useMemo(
    () =>
      (staged?.nodes ?? [])
        .filter((n) => n.status !== "removed")
        .flatMap((n) => [
          ...n.inputs.map((p) => ({
            nodeId: n.id,
            handleId: `in:${p.name}`,
            side: "input" as const,
            label: `${n.id}.${p.name}`,
          })),
          ...n.outputs.map((p) => ({
            nodeId: n.id,
            handleId: `out:${p.name}`,
            side: "output" as const,
            label: `${n.id}.${p.name}`,
          })),
        ]),
    [staged],
  );

  // The frames first, each after the frame it sits in, so each is drawn behind what it holds
  const frameNodes: Node[] = useMemo(
    () =>
      expansion
        ? shownGroups(expansion.graph, groups).map((group) => {
            const at = positions.get(group.id);
            const node = expandedIds.has(group.id);
            return {
              id: group.id,
              type: "frame",
              position: { x: at?.x ?? 0, y: at?.y ?? 0 },
              width: at?.width ?? FOLDED_SIZE.width,
              height: at?.height ?? FOLDED_SIZE.height,
              draggable: false,
              selectable: false,
              connectable: false,
              // An open frame lets presses through to the nodes and wires it holds (its title row takes its own)
              style: group.folded ? undefined : { pointerEvents: "none" },
              data: node
                ? {
                    label: group.label,
                    path: `${group.id}, a node of graph type ${typeOfNode.get(group.id) ?? "?"}, expanded in place`,
                    folded: false,
                    count: group.members.length,
                    onToggle: () => toggleExpanded(group.id),
                    toggleWords: { open: "Collapse", folded: "Expand" },
                    clock: clockControl(group.id, `Clock of ${group.id}`, "sm"),
                  }
                : ({
                    label: group.label,
                    path: base?.frames.find((f) => f.id === group.id)?.path ?? group.label,
                    folded: group.folded,
                    count: nodeCount(frames, group.id),
                    onToggle: () => toggleFrame(group.id),
                  } satisfies FrameBoxData),
            };
          })
        : [],
    [
      expansion,
      groups,
      frames,
      expandedIds,
      positions,
      base,
      toggleFrame,
      toggleExpanded,
      typeOfNode,
      clocks,
      clockSources,
      scope,
      keeping,
      edits.length,
    ],
  );

  const flowNodes: Node[] = useMemo(
    () =>
      (shown?.nodes ?? []).map((node) => ({
        id: node.id,
        type: "card",
        position: positions.get(node.id) ?? { x: 0, y: 0 },
        measured: measured.get(node.id),
        selected: selection.node === node.id,
        draggable: false,
        // The one rule for where a wire may start or end (D23): never on a node queued for removal, nor on an inner
        // node (edited only through its type's graph), nor while the graph is read-only. NodeCard passes it to each
        // PortRow, as React Flow's handles would start a drag regardless.
        connectable: graph?.editable === true && node.status !== "removed" && node.within === null,
        data: {
          node,
          health: cardHealth(live.health, node.planNodes, rollUp(metrics, node.planNodes)),
          clock: node.status === "saved" ? clockControl(node.id, `Clock of ${node.id}`, "sm") : null,
          problemPorts: problems.get(node.id) ?? new Map(),
          onExpand: node.expandable ? () => toggleExpanded(node.id) : undefined,
        } satisfies NodeCardData,
      })),
    // clockControl reads clocks, clockSources, scope, editable, keeping and the queue's length
    [
      shown,
      positions,
      measured,
      selection,
      live.health,
      metrics,
      problems,
      graph,
      toggleExpanded,
      clocks,
      clockSources,
      scope,
      keeping,
      edits.length,
    ],
  );

  const flowEdges: WireEdge[] = useMemo(() => {
    const connection = outcome?.error?.connection;
    return (shown?.edges ?? [])
      .filter((e) => e.sourceNode !== null)
      .map((e: ViewEdge) => {
        const failing =
          connection !== undefined &&
          connection !== null &&
          connection.target.node === e.target &&
          connection.source.node === e.sourceNode;
        return {
          id: e.key,
          source: e.sourceNode as string,
          target: e.target,
          sourceHandle: e.sourcePort ? `out:${e.sourcePort}` : null,
          targetHandle: e.targetPort ? `in:${e.targetPort}` : null,
          selected: selection.edge === e.key,
          type: "wire",
          data: {
            tone: failing ? "refused" : EDGE_TONES[e.status],
            dashed: e.status !== "saved",
            arrow: true,
            label: e.repeat ? `×${e.repeat}` : e.repeatUntil ? `→${e.repeatUntil}` : undefined,
            title: failing ? outcome?.error?.message : undefined,
          },
        } satisfies WireEdge;
      });
  }, [shown, selection, outcome]);

  // The side column's body under its one header row, which AppShell draws from the title (D19): a Panel's beside the
  // canvas, the sheet's own beside its close button on a narrow window
  const side = (
    <div className="side">
      <Inspector
        node={selectedNode}
        edge={selectedEdge}
        metrics={selectedNode ? rollUp(metrics, selectedNode.planNodes) : undefined}
        editable={editable}
        onRename={(id, newId) => push({ renameNode: { id, newId } })}
        onRemove={(id) => push({ removeNode: { id } })}
        onDisconnect={(edge) => push({ disconnect: { source: edge.source, target: edge.target, port: edge.port } })}
        connectTargets={(side, port) =>
          selectedNode
            ? connectTargets(
                { nodeId: selectedNode.id, handleId: `${side === "input" ? "in" : "out"}:${port}` },
                side,
                candidates,
                canConnect,
              ).accepted.map((c) => ({ value: `${c.nodeId}|${c.handleId ?? ""}`, label: c.label }))
            : []
        }
        onConnectTo={(side, port, value) => {
          const [other, handle] = value.split("|") as [string, string];
          const here = `${side === "input" ? "in" : "out"}:${port}`;
          onConnect(
            side === "output"
              ? { source: selectedNode?.id ?? "", sourceHandle: here, target: other, targetHandle: handle }
              : { source: other, sourceHandle: handle, target: selectedNode?.id ?? "", targetHandle: here },
          );
        }}
        schema={schemaOf(selectedNode)}
        onSetSetting={(key, index, values, scope) => {
          if (selectedNode) push({ setSetting: { node: selectedNode.id, key, index, values, scope } });
        }}
        onRemoveSetting={(key, index) => {
          if (selectedNode) push({ removeSetting: { node: selectedNode.id, key, index } });
        }}
        onSetValues={(values) => {
          if (selectedNode) push({ setNodeValues: { node: selectedNode.id, values } });
        }}
        onDetach={() => {
          if (selectedNode) push({ detach: { id: selectedNode.id } });
        }}
        editType={editTypeOf(selectedNode)}
        onEditType={edits.length === 0 ? openType : null}
      >
        {selectedNode && selectedNode.status === "saved" && clocks.has(selectedNode.id) && scope === null ? (
          <section className="live-section" aria-label="Clock">
            <SectionTitle>Clock</SectionTitle>
            {clockControl(selectedNode.id, `Clock of ${selectedNode.id}`, "md")}
          </section>
        ) : null}
        {selectedNode && selectedTargets !== null ? (
          <PreviewStrips
            node={selectedNode.id}
            targets={selectedTargets}
            state={preview.state}
            queued={edits.length}
            onRetry={preview.retry}
          />
        ) : null}
      </Inspector>
      {outcome && outcome.nodesOfType.length > 0 ? (
        <p className="muted small" role="note" aria-label="Nodes of the type">
          These changes reach every node of graph type {scope}: {outcome.nodesOfType.join(", ")}
        </p>
      ) : null}
      {editable ? (
        <QueuedChanges
          edits={edits}
          outcome={outcome}
          saved={saved}
          busy={busy}
          stale={stale}
          onDrop={(index) => setEdits((current) => current.filter((_, i) => i !== index))}
          onCheck={() => void check()}
          onSave={saveQueued}
          onDiscard={discard}
        />
      ) : null}
    </div>
  );

  return (
    <>
      <AppShell
        topBar={{
          brand: "rasl",
          status: (
            <span className="live-status">
              <Pill
                tone={connected ? "ok" : "err"}
                label={connected ? "live" : "offline"}
                title={connected ? "Receiving live updates from rasl" : "Not connected to rasl's live updates"}
              />
              <SaveStatus steps={live.changes.steps} />
            </span>
          ),
          start: (
            <>
              {clockControl("", "Show clock", "md")}
              {editable ? (
                <Button
                  aria-keyshortcuts={ariaKeyShortcuts(KEYS.add)}
                  onClick={() => setDialog({ from: null, frame: frameOf(selection.node), type: null })}
                >
                  Add node ({keyLabel(KEYS.add)})
                </Button>
              ) : null}
              {/* The whole palette for a screen with no keyboard to press Mod+K on (patchbay U18) */}
              <IconButton
                label="Commands"
                title={`Commands (${keyLabel(KEYS.palette)})`}
                aria-keyshortcuts={ariaKeyShortcuts(KEYS.palette)}
                onClick={openCommands}
              >
                <SearchGlyph />
              </IconButton>
              <Button aria-expanded={sideOpen} onClick={() => setSideOpen(!sideOpen)}>
                Side panel
              </Button>
              <span className="path muted mono small">{graph?.path}</span>
            </>
          ),
          end: <ThemeSwitch choice={theme} onChoose={setTheme} />,
        }}
        inspector={{
          title: inspectorTitle(selectedNode, selectedEdge),
          content: side,
          open: sideOpen,
          onOpen: setSideOpen,
          width: sideWidth,
          onWidth: setSideWidth,
        }}
        labels={SIDE_LABELS}
      >
        <div className="workspace">
          {loadError ||
          reloadError ||
          restartChanges.length > 0 ||
          readOnly ||
          graphType ||
          (graph?.error && edits.length === 0) ? (
            <div className="banners">
              {graphType ? (
                <Banner
                  tone="quiet"
                  actions={
                    <Button
                      disabled={edits.length > 0}
                      title={edits.length > 0 ? "Save or discard the queued changes first" : undefined}
                      onClick={backToGraph}
                    >
                      Back to the graph
                    </Button>
                  }
                >
                  Editing graph type <span className="mono">{graphType.name}</span>: a change here reaches every node of
                  the type ({graphType.usedBy.join(", ") || "none yet"}).
                </Banner>
              ) : null}
              {readOnly ? (
                // The API says only that the server cannot save edits (configGraph.editable), not why, so the
                // banner says that and where the graph is written (patchbay's U60)
                <Banner tone="quiet">
                  Read-only: rasl cannot save changes made here. The graph is written in{" "}
                  <span className="mono">{readOnly.path}</span>; change it there.
                </Banner>
              ) : null}
              {loadError ? <Banner tone="err">{loadError}</Banner> : null}
              {reloadError ? (
                <Banner tone="err">
                  The running graph did not reload: {reloadError}. The show keeps the last version that loaded.
                </Banner>
              ) : null}
              {restartChanges.length > 0 ? (
                <Banner tone="warn">Restart rasl to apply: {restartChanges.join(", ")}</Banner>
              ) : null}
              {graph?.error && edits.length === 0 && !graphType ? (
                <Banner tone="warn">The config does not build: {graph.error.message}</Banner>
              ) : null}
            </div>
          ) : null}
          <section className="canvas" data-layout={shown && fittedShape === shape ? "ready" : "pending"}>
            <ConnectHints value={hints.value}>
              <ReactFlow
                {...mergeFlowProps(hints.flowProps, addAt.flowProps, follow.flowProps)}
                nodes={[...frameNodes, ...flowNodes]}
                edges={flowEdges}
                nodeTypes={NODE_TYPES}
                edgeTypes={EDGE_TYPES}
                onConnect={onConnect}
                onNodesChange={onNodesChange}
                onNodeClick={(_, node) => {
                  if (node.type !== "frame") setSelection({ node: node.id });
                }}
                onEdgeClick={(_, edge) => setSelection({ edge: edge.id })}
                onPaneClick={() => {
                  setSelection({});
                  setSheetOpen(false);
                }}
                nodesConnectable={editable}
                deleteKeyCode={null}
                proOptions={{ hideAttribution: true }}
              >
                <Background />
                <CanvasTools
                  onFit={follow.fit}
                  onViewMove={follow.stop}
                  fitOptions={FIT}
                  keyShortcuts={{ fit: ariaKeyShortcuts(KEYS.fit) }}
                />
                <ConnectStatus value={hints.value} refused={hints.refused} />
                {/* Said only once the graph has loaded, so a loading page does not claim it is empty */}
                <EmptyCanvasHint empty={staged !== null && staged.nodes.length === 0} add={editable} keys={KEYS.add}>
                  <p>The config has no nodes yet.</p>
                </EmptyCanvasHint>
              </ReactFlow>
            </ConnectHints>
          </section>
        </div>
      </AppShell>
      <CommandPalette
        open={dialog !== null && dialog.type === null && dialog.back !== true}
        onClose={() => setDialog(null)}
        commands={commands}
        at={dialog?.at}
        labels={
          dialog?.all
            ? {
                palette: "Commands",
                placeholder: "Type a command or a node type",
                noMatch: (query) => `No command or node type matches “${query}”`,
              }
            : {
                palette: "Add a node",
                placeholder: "Search node types",
                empty: "No node types",
                noMatch: (query) => `No node type matches “${query}”`,
              }
        }
      />
      <ShortcutSheet open={keysShown} onClose={() => setKeysShown(false)} shortcuts={shortcutLines(editable)}>
        <p className="muted small">Single keys do nothing while a text field has the focus.</p>
      </ShortcutSheet>
      {dialog?.type && staged ? (
        <AddNodeDialog
          key={`${dialog.type.kind}:${dialog.type.name}`}
          type={dialog.type}
          takenIds={new Set(staged.nodes.map((n) => n.id))}
          from={dialog.from}
          onAdd={addNode}
          onBack={() => setDialog({ ...dialog, type: null, back: true })}
          onClose={() => setDialog(null)}
        />
      ) : null}
    </>
  );
}

export function App(): ReactElement {
  return (
    <ReactFlowProvider>
      <Editor />
    </ReactFlowProvider>
  );
}
