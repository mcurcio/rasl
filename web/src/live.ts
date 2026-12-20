// The page's live state, pushed by rasl (owner, 2026-10-24: "It's all event driven"): one hook that subscribes to the
// change events, the node events, the clocks and the metrics, and folds each into its state with the pure reducers
// (save-steps.ts, node-health.ts). Components only draw what it returns.
import { useEffect, useState } from "react";

import { type Clock, type NodeMetrics, subscribe } from "./api";
import { healthAfter, type HealthMap } from "./node-health";
import { type ChangeState, changesAfter, NO_CHANGES } from "./save-steps";

export type Live = {
  /** Whether the page receives rasl's live updates now. */
  readonly connected: boolean;
  readonly changes: ChangeState;
  readonly health: HealthMap;
  /** Every clock of the running show, the show's (graph "") first. */
  readonly clocks: readonly Clock[];
  readonly metrics: ReadonlyMap<string, NodeMetrics>;
};

/** Subscribe while mounted; each event updates the state it belongs to. */
export function useLive(): Live {
  const [connected, setConnected] = useState(false);
  const [changes, setChanges] = useState<ChangeState>(NO_CHANGES);
  const [health, setHealth] = useState<HealthMap>(new Map());
  const [clocks, setClocks] = useState<readonly Clock[]>([]);
  const [metrics, setMetrics] = useState<ReadonlyMap<string, NodeMetrics>>(new Map());
  useEffect(
    () =>
      subscribe({
        onChangeEvent: (event) => setChanges((state) => changesAfter(state, event)),
        onNodeEvent: (event) => setHealth((state) => healthAfter(state, event)),
        onClocks: setClocks,
        onMetrics: (nodes) => setMetrics(new Map(nodes.map((m) => [m.nodeId, m]))),
        onConnection: (now) => {
          // A new connection starts each stream again from every node's state: a restarted rasl counts its node
          // objects from the start, which a kept event would read as older
          if (now) setHealth(new Map());
          setConnected(now);
        },
      }),
    [],
  );
  return { connected, changes, health, clocks, metrics };
}
