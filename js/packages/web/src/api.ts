// The rasl GraphQL API (docs/web-api.md): the config as written, node types, edits, metrics.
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
  | { readonly removeGraphType: true };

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

async function request<T>(query: string, variables: Record<string, unknown> = {}): Promise<T> {
  const response = await fetch(ENDPOINT, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ query, variables }),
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

export type Subscriptions = {
  readonly onConfigChange: (version: string, lastReloadOk: boolean | null, lastReloadError: string | null) => void;
  readonly onMetrics: (metrics: readonly NodeMetrics[]) => void;
  readonly onConnection: (connected: boolean) => void;
};

/** Subscribe to config changes and metrics; returns a function that stops both. */
export function subscribe(handlers: Subscriptions): () => void {
  const url = new URL(ENDPOINT, window.location.href);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  const client = createClient({
    url: url.toString(),
    retryAttempts: Infinity,
    shouldRetry: () => true,
    on: { connected: () => handlers.onConnection(true), closed: () => handlers.onConnection(false) },
  });
  const stopConfig = client.subscribe<{
    configChanged: { version: string; lastReloadOk: boolean | null; lastReloadError: string | null };
  }>(
    { query: "subscription { configChanged { version lastReloadOk lastReloadError } }" },
    {
      next: ({ data }) => {
        if (data)
          handlers.onConfigChange(
            data.configChanged.version,
            data.configChanged.lastReloadOk,
            data.configChanged.lastReloadError,
          );
      },
      error: () => undefined,
      complete: () => undefined,
    },
  );
  const stopMetrics = client.subscribe<{ metricsStream: { nodes: NodeMetrics[] } }>(
    {
      query:
        "subscription { metricsStream(intervalMs: 1000) { nodes { nodeId successRate avgExecutionTimeMs lastError handleCount } } }",
    },
    {
      next: ({ data }) => {
        if (data) handlers.onMetrics(data.metricsStream.nodes);
      },
      error: () => undefined,
      complete: () => undefined,
    },
  );
  return () => {
    stopConfig();
    stopMetrics();
    void client.dispose();
  };
}
