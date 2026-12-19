// The rasl GraphQL API (v2/README.md, App; the Rust server only): the config as written, node types, edits, metrics,
// and the live parts: change events, node events, clocks and clock commands, and the preview.
import { createClient } from "graphql-ws";

export type Port = {
  readonly name: string;
  readonly types: readonly string[];
  readonly minCount: number | null;
  readonly maxCount: number | null;
  readonly components: number | null;
  readonly default: boolean;
  /** An input's: the types it refuses although `types` take them, their subtypes included; empty for an output. */
  readonly refuses: readonly string[];
  /** An input's own width, which a source of a known width must have whatever its type; null for any. */
  readonly requiredComponents: number | null;
};

export type SourcePlace = { readonly path: string; readonly line: number };

export type Definition = {
  /** "variable": a @set line; "parameter": the @use line's argument. */
  readonly kind: string;
  readonly name: string;
  readonly values: string;
  readonly uses: number;
  readonly locked: string | null;
};

export type SettingLine = {
  readonly key: string;
  readonly index: number;
  readonly values: string;
  readonly written: string;
  readonly locked: string | null;
  readonly definition: Definition | null;
  readonly hasBlock: boolean;
};

export type ConfigNode = {
  readonly id: string;
  readonly type: string;
  readonly place: SourcePlace;
  readonly locked: string | null;
  readonly values: string;
  readonly use: string | null;
  readonly settings: readonly SettingLine[];
  readonly inputs: readonly Port[];
  readonly outputs: readonly Port[];
  readonly error: string | null;
  /** The plan ids it runs as: its own id, or a node of a graph type's inner path ids (`left/smooth`). */
  readonly planNodes: readonly string[];
  /** The id of the frame (an included file) its line is read in; null in the root file. */
  readonly frame: string | null;
  /** An inner node's: the path id of the node of a graph type it sits in directly; else null. */
  readonly within: string | null;
  /** A node of a graph type's (running graph only): its own inner graph, what expanding it shows; else null. */
  readonly inner: InnerGraph | null;
};

/** A port of a node of a graph type, and the inner node (path id) it goes through, with that node's port. */
export type InnerPort = {
  readonly within: string;
  readonly kind: "INPUT" | "OUTPUT";
  readonly name: string;
  readonly node: string;
  readonly port: string | null;
};

/**
 * The inner graph of one node of a graph type, as that node runs it: every inner node at every depth by path id (each
 * says the node it sits in by `within`), locked, with this node's settings applied; the inner connections; the ports.
 */
export type InnerGraph = {
  readonly nodes: readonly ConfigNode[];
  readonly edges: readonly ConfigEdge[];
  readonly ports: readonly InnerPort[];
};

/** A setting of a graph type: its `param <name> <node>.<key> [<node>.<key> ...];` line. */
export type GraphParam = {
  readonly name: string;
  /** The inner settings it gives its value to (local ids), in written order. */
  readonly targets: readonly { readonly node: string; readonly key: string }[];
  readonly place: SourcePlace;
  readonly locked: string | null;
  /** A node of the type must write it: the inner setting it feeds is required, and the type's graph gives none. */
  readonly required: boolean;
};

/** A node type written as a graph (`graph Name { ... }`): its settings, ports, and its graph by local id. */
export type GraphType = {
  readonly name: string;
  readonly place: SourcePlace;
  readonly locked: string | null;
  readonly params: readonly GraphParam[];
  readonly inputs: readonly Port[];
  readonly outputs: readonly Port[];
  readonly nodes: readonly ConfigNode[];
  readonly edges: readonly ConfigEdge[];
  /** The running graph's nodes of this type (and of types whose graph holds one). */
  readonly usedBy: readonly string[];
  readonly error: string | null;
};

/** An included file that holds nodes, drawn as a box around them: `id` is its chain of included files. */
export type Frame = {
  readonly id: string;
  /** The file's name (`kitchen.conf`). */
  readonly label: string;
  readonly path: string;
  /** The id of the frame it sits in, or null. */
  readonly parent: string | null;
};

export type ConfigEdge = {
  readonly target: string;
  readonly source: string;
  readonly port: string | null;
  readonly sourceNode: string | null;
  readonly sourcePort: string | null;
  readonly targetPort: string | null;
  readonly repeat: number | null;
  readonly repeatUntil: number | null;
  readonly place: SourcePlace;
  readonly locked: string | null;
};

export type Endpoint = {
  readonly node: string;
  readonly port: string | null;
  readonly sliceStart: number | null;
  readonly sliceEnd: number | null;
};

export type ConfigProblem = {
  readonly message: string;
  readonly formatted: string;
  readonly path: string | null;
  readonly line: number;
  readonly column: number | null;
  readonly connection: {
    readonly problem: string;
    readonly source: Endpoint;
    readonly target: Endpoint;
    readonly other: Endpoint | null;
    readonly supplied: number | null;
    readonly takes: number | null;
  } | null;
};

export type ConfigGraph = {
  readonly path: string;
  readonly version: string;
  readonly editable: boolean;
  readonly nodes: readonly ConfigNode[];
  readonly edges: readonly ConfigEdge[];
  readonly error: ConfigProblem | null;
  /** Each frame after the frame it sits in. */
  readonly frames: readonly Frame[];
  /** The node types written as graphs, in reading order. */
  readonly graphTypes: readonly GraphType[];
  /** Where each graph's clock rate is written in the files, the show's (graph "") first. */
  readonly clockSources: readonly ClockSource[];
};

/** Where a graph's clock rate is written: its own block, its nested graph's node line, its type's body, or nowhere. */
export type RateHome = "GRAPH" | "NODE" | "TYPE" | "NOWHERE";

/** One graph's clock rate as the files write it (1 when written nowhere), and where a rate edit writes it. */
export type ClockSource = {
  /** "" for the show's clock, else the nested graph's path id. */
  readonly graph: string;
  readonly rate: number;
  readonly writtenAt: RateHome;
  /** The graph type a rate edit is sent with (its graphType); null: the running graph. */
  readonly type: string | null;
  /** The nested graph's node line the edit names (NODE and NOWHERE); null for the graph's own block. */
  readonly node: string | null;
};

export type NodeType = {
  readonly name: string;
  readonly aliases: readonly string[];
  readonly summary: string;
  readonly schema: JsonSchema | null;
};

export type JsonSchema = {
  readonly type?: string;
  readonly title?: string;
  readonly description?: string;
  readonly default?: unknown;
  readonly enum?: readonly unknown[];
  readonly properties?: Readonly<Record<string, JsonSchema>>;
  readonly required?: readonly string[];
};

export type Setting = { readonly key: string; readonly values: string };

export type PayloadType = {
  readonly name: string;
  readonly components: number | null;
  /** The types a port of this type takes from an output as they are (itself and its subtypes). */
  readonly takes: readonly string[];
  /** The types a port of this type takes by retyping them (its ancestors). */
  readonly coercesFrom: readonly string[];
};

/** "line" writes the value on the line; "definition" where it comes from ($variable, @use). */
export type SettingScope = "line" | "definition";

/** One edit, as the API takes it: exactly one key. */
export type Edit =
  | {
      readonly addNode: {
        readonly type: string;
        readonly id: string;
        readonly values: string;
        readonly settings: readonly Setting[];
        /** The frame (`Frame.id`) it is added in, where it goes when it has no connection; null or absent: the root file. */
        readonly frame?: string | null;
      };
    }
  | { readonly removeNode: { readonly id: string } }
  | { readonly renameNode: { readonly id: string; readonly newId: string } }
  | {
      readonly connect: {
        readonly source: string;
        readonly target: string;
        readonly port: string | null;
        readonly repeat: number | null;
        readonly repeatUntil: number | null;
      };
    }
  | { readonly disconnect: { readonly source: string; readonly target: string; readonly port: string | null } }
  | {
      readonly setSetting: {
        readonly node: string;
        readonly key: string;
        readonly values: string;
        readonly index: number;
        readonly scope: SettingScope;
      };
    }
  | { readonly removeSetting: { readonly node: string; readonly key: string; readonly index: number } }
  | { readonly setNodeValues: { readonly node: string; readonly values: string } }
  | { readonly detach: { readonly id: string } }
  // A graph type's own edits: sent with the type's name (graphType)
  | { readonly addPort: { readonly kind: "INPUT" | "OUTPUT"; readonly name: string; readonly source: string | null } }
  | { readonly removePort: { readonly name: string } }
  | { readonly renamePort: { readonly name: string; readonly newName: string } }
  | { readonly setParam: { readonly name: string; readonly node: string; readonly key: string } }
  | { readonly removeParam: { readonly name: string } }
  | { readonly renameGraphType: { readonly newName: string } }
  | { readonly removeGraphType: true }
  // A clock's rate: a nested graph's node line's block, or (node null) the edited graph's own
  | { readonly setClockRate: { readonly node: string | null; readonly rate: string } };

export type EditOutcome = {
  readonly ok: boolean;
  readonly version: string;
  readonly changes: readonly { readonly path: string; readonly diff: string }[];
  readonly saved: readonly string[];
  readonly error: ConfigProblem | null;
  readonly refused: { readonly index: number; readonly message: string } | null;
  readonly conflict: string | null;
  /** For a batch sent with a graph type: the running graph's nodes of that type the batch changes. */
  readonly nodesOfType: readonly string[];
};

export type NodeMetrics = {
  readonly nodeId: string;
  readonly successRate: number;
  readonly avgExecutionTimeMs: number;
  readonly lastError: string | null;
  readonly handleCount: number;
};

export class ApiError extends Error {}

const ENDPOINT = "graphql";

/** One GraphQL request; aborting `signal` closes it, which drops it on the server too (it rejects with an AbortError). */
async function request<T>(query: string, variables: Record<string, unknown> = {}, signal?: AbortSignal): Promise<T> {
  const response = await fetch(ENDPOINT, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ query, variables }),
    signal,
  });
  if (!response.ok) throw new ApiError(`GraphQL request failed: ${response.status}`);
  const payload = (await response.json()) as { data?: T; errors?: readonly { message: string }[] };
  if (payload.errors?.length) throw new ApiError(payload.errors.map((e) => e.message).join("\n"));
  if (payload.data === undefined) throw new ApiError("GraphQL answered without data");
  return payload.data;
}

const PORT = "name types minCount maxCount components default refuses requiredComponents";
const PROBLEM = `message formatted path line column connection {
  problem supplied takes
  source { node port sliceStart sliceEnd } target { node port sliceStart sliceEnd } other { node port sliceStart sliceEnd } }`;
const SETTING = "key index values written locked hasBlock definition { kind name values uses locked }";
const NODE = `id type place { path line } locked values use settings { ${SETTING} } inputs { ${PORT} } outputs { ${PORT} } error planNodes frame within`;
/** Asked of nodes whose `inner` is always null (inner nodes, a type's nodes, a preview), so it is null, not missing. */
const NO_INNER = "inner { ports { name } }";
const EDGE = "target source port sourceNode sourcePort targetPort repeat repeatUntil place { path line } locked";

export async function fetchConfigGraph(): Promise<ConfigGraph | null> {
  const data = await request<{ configGraph: ConfigGraph | null }>(`{ configGraph {
    path version editable error { ${PROBLEM} }
    nodes { ${NODE} inner { nodes { ${NODE} ${NO_INNER} } edges { ${EDGE} } ports { within kind name node port } } }
    frames { id label path parent }
    clockSources { graph rate writtenAt type node }
    edges { ${EDGE} }
    graphTypes {
      name place { path line } locked usedBy error
      params { name targets { node key } place { path line } locked required }
      inputs { ${PORT} } outputs { ${PORT} }
      nodes { ${NODE} ${NO_INNER} }
      edges { ${EDGE} }
    }
  } }`);
  return data.configGraph;
}

export async function fetchNodeTypes(): Promise<readonly NodeType[]> {
  const data = await request<{ nodeTypes: NodeType[] }>("{ nodeTypes { name aliases summary schema } }");
  return data.nodeTypes;
}

export async function fetchPayloadTypes(): Promise<readonly PayloadType[]> {
  const data = await request<{ payloadTypes: PayloadType[] }>("{ payloadTypes { name components takes coercesFrom } }");
  return data.payloadTypes;
}

export async function previewNode(type: string, values: string, settings: readonly Setting[]): Promise<ConfigNode> {
  const data = await request<{ previewNode: ConfigNode }>(
    `query($type: String!, $values: String!, $settings: [SettingInput!]) {
      previewNode(type: $type, values: $values, settings: $settings) { ${NODE} ${NO_INNER} } }`,
    { type, values, settings },
  );
  return data.previewNode;
}

async function runEdits(
  mutation: "previewEdits" | "applyEdits",
  baseVersion: string,
  edits: readonly Edit[],
  graphType: string | null,
): Promise<EditOutcome> {
  const data = await request<Record<string, EditOutcome>>(
    `mutation($v: String!, $edits: [EditInput!]!, $t: String) { ${mutation}(baseVersion: $v, edits: $edits, graphType: $t) {
      ok version saved conflict nodesOfType refused { index message } changes { path diff } error { ${PROBLEM} } } }`,
    { v: baseVersion, edits, t: graphType },
  );
  const outcome = data[mutation];
  if (outcome === undefined) throw new ApiError(`No ${mutation} in the answer`);
  return outcome;
}

/** `graphType` names the graph the batch edits: null for the running graph, else that graph type's graph. */
export function previewEdits(
  baseVersion: string,
  edits: readonly Edit[],
  graphType: string | null = null,
): Promise<EditOutcome> {
  return runEdits("previewEdits", baseVersion, edits, graphType);
}

export function applyEdits(
  baseVersion: string,
  edits: readonly Edit[],
  graphType: string | null = null,
): Promise<EditOutcome> {
  return runEdits("applyEdits", baseVersion, edits, graphType);
}

// -- live --------------------------------------------------------------------------------------------------------

/** Why a reload changed nothing: a problem placed in the files, or the root file unreadable, a refused update, or a stopped run. */
export type ReloadProblem =
  | ({ readonly __typename: "ConfigProblem" } & ConfigProblem)
  | { readonly __typename: "UnreadableProblem" | "RefusedProblem" | "RuntimeStoppedProblem"; readonly message: string };

/** One step of a change to the config's files (`changeEvents`): STATUS first, then each step as it happens. */
export type ChangeEvent =
  | {
      readonly __typename: "StatusEvent";
      /** The files version on disk; null when the root file cannot be read. */
      readonly files: string | null;
      readonly running: string;
      readonly settled: boolean;
      readonly lastFailure: ReloadProblem | null;
      readonly restartChanges: readonly string[];
    }
  | { readonly __typename: "SavedEvent"; readonly files: string }
  | { readonly __typename: "ReloadedEvent"; readonly running: string }
  | {
      readonly __typename: "ReloadFailedEvent";
      readonly files: string | null;
      readonly running: string;
      readonly problem: ReloadProblem;
    }
  | { readonly __typename: "SupersededEvent"; readonly files: string }
  | { readonly __typename: "NeedsRestartEvent"; readonly files: string; readonly changes: readonly string[] }
  | { readonly __typename: "SettledEvent"; readonly running: string };

export type NodeState = "RUNNING" | "FAILING" | "DISABLED" | "FAILED_TO_START" | "STOPPED";

/** One node object's state (`nodeEvents`), self-contained. */
export type NodeEvent = {
  /** The plan node's id. */
  readonly node: string;
  /** Which object of that id, a decimal count: a restart replaces it with a higher one. */
  readonly instance: string;
  readonly state: NodeState;
  readonly consecutiveFailures: number;
  /** Orders one object's events: a 32-bit count that wraps (compare as serial numbers), as a decimal string. */
  readonly seq: string;
};

/** One graph's clock as the show runs it now (`clocks`). */
export type Clock = {
  /** "" for the show's, else the nested graph's path id. */
  readonly graph: string;
  readonly parent: string | null;
  /** Its own rate now, against its parent. */
  readonly rate: number;
  /** The running plan's rate. */
  readonly planRate: number;
  /** A command set a rate the plan does not say. */
  readonly commanded: boolean;
  /** It follows a live rate input: a command waits until that input goes absent. */
  readonly live: boolean;
};

/** A clock command, eased over `seconds` of wall time. */
export type ClockCommand =
  | { readonly setRate: { readonly rate: number; readonly seconds: number } }
  | { readonly start: { readonly seconds: number } }
  | { readonly stop: { readonly seconds: number } };

export type ClockReply = { readonly accepted: boolean; readonly refusal: "NO_SUCH_CLOCK" | "NOT_FINITE" | null };

/** Move the clock of the graph at `graph` ("" the show's); every page's `clocks` shows it. */
export async function sendClockCommand(graph: string, command: ClockCommand): Promise<ClockReply> {
  const data = await request<{ clock: ClockReply }>(
    "mutation($g: String!, $c: ClockCommandInput!) { clock(graph: $g, command: $c) { accepted refusal } }",
    { g: graph, c: command },
  );
  return data.clock;
}

export type Seekability = "SEEKABLE" | "FORWARD_ONLY" | "LIVE" | "UNKNOWN_OUTPUT";

export type PreviewOutput = {
  /** `node.port`, as asked. */
  readonly output: string;
  readonly seekability: Seekability;
  /** Its frames' payload type (`matrix`, `color:srgb`); null without a frame. */
  readonly payloadType: string | null;
  /** Per sample `[row][column]`, null where it made no frame; null when it is not seekable. */
  readonly frames: readonly (readonly (readonly number[])[] | null)[] | null;
};

export type PreviewOutcome = {
  /** Ok when it ran; else the conflict, refused edit or build problem, as previewEdits answers them. */
  readonly outcome: Pick<EditOutcome, "ok" | "version" | "conflict" | "refused"> & {
    readonly error: Pick<ConfigProblem, "message"> | null;
  };
  /**
   * Why it stopped without frames though the files built: too large, a newer preview took its place (the server keeps
   * one waiting for every page), or a failure.
   */
  readonly stopped: "TOO_LARGE" | "CANCELLED" | "FAILED" | null;
  readonly reason: string | null;
  readonly times: readonly number[];
  readonly outputs: readonly PreviewOutput[];
};

export type PreviewInput = {
  readonly baseVersion: string;
  /** An unsaved batch on the running graph; empty: the saved files. */
  readonly edits: readonly Edit[];
  readonly outputs: readonly string[];
  /** Root show seconds from a fresh start. */
  readonly from: number;
  readonly to: number;
  readonly samples: number;
};

/**
 * Frames of outputs over show time from a fresh start, for the files with an unsaved batch; writes nothing. Aborting
 * `signal` stops the job on the server (at its next tick).
 */
export async function previewFrames(input: PreviewInput, signal?: AbortSignal): Promise<PreviewOutcome> {
  const data = await request<{ previewFrames: PreviewOutcome }>(
    `mutation($input: PreviewInput!) { previewFrames(input: $input) {
      outcome { ok version conflict refused { index message } error { message } }
      stopped reason times outputs { output seekability payloadType frames } } }`,
    { input },
    signal,
  );
  return data.previewFrames;
}

const PROBLEM_UNION = `__typename ... on ConfigProblem { ${PROBLEM} }
  ... on UnreadableProblem { message } ... on RefusedProblem { message } ... on RuntimeStoppedProblem { message }`;

const CHANGE_EVENTS = `subscription { changeEvents { __typename
  ... on StatusEvent { files running settled restartChanges lastFailure { ${PROBLEM_UNION} } }
  ... on SavedEvent { files }
  ... on ReloadedEvent { running }
  ... on ReloadFailedEvent { files running problem { ${PROBLEM_UNION} } }
  ... on SupersededEvent { files }
  ... on NeedsRestartEvent { files changes }
  ... on SettledEvent { running } } }`;

export type Subscriptions = {
  readonly onChangeEvent: (event: ChangeEvent) => void;
  readonly onNodeEvent: (event: NodeEvent) => void;
  readonly onClocks: (clocks: readonly Clock[]) => void;
  readonly onMetrics: (metrics: readonly NodeMetrics[]) => void;
  readonly onConnection: (connected: boolean) => void;
};

/** Subscribe to the change events, node events, clocks and metrics; returns a function that stops them all. */
export function subscribe(handlers: Subscriptions): () => void {
  const url = new URL(ENDPOINT, window.location.href);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  const client = createClient({
    url: url.toString(),
    retryAttempts: Infinity,
    shouldRetry: () => true,
    on: { connected: () => handlers.onConnection(true), closed: () => handlers.onConnection(false) },
  });
  const each = <T>(query: string, next: (data: T) => void): (() => void) =>
    client.subscribe<T>(
      { query },
      {
        next: ({ data }) => {
          if (data) next(data);
        },
        error: () => undefined,
        complete: () => undefined,
      },
    );
  const stops = [
    each<{ changeEvents: ChangeEvent }>(CHANGE_EVENTS, (d) => handlers.onChangeEvent(d.changeEvents)),
    each<{ nodeEvents: NodeEvent }>(
      "subscription { nodeEvents { node instance state consecutiveFailures seq } }",
      (d) => handlers.onNodeEvent(d.nodeEvents),
    ),
    each<{ clocks: Clock[] }>("subscription { clocks { graph parent rate planRate commanded live } }", (d) =>
      handlers.onClocks(d.clocks),
    ),
    each<{ metricsStream: { nodes: NodeMetrics[] } }>(
      "subscription { metricsStream(intervalMs: 1000) { nodes { nodeId successRate avgExecutionTimeMs lastError handleCount } } }",
      (d) => handlers.onMetrics(d.metricsStream.nodes),
    ),
  ];
  return () => {
    for (const stop of stops) stop();
    void client.dispose();
  };
}
