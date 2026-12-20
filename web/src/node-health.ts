// Each node's health from the runtime's node events (`nodeEvents`): the latest state of each plan node, and what a card
// shows for the plan nodes it runs as (a node of a graph type runs as its inner nodes), with the live metrics' word
// where the events say nothing worse: "degraded" when under 99% of its pulls succeed lately, and its last error in the
// tooltip. Pure: `healthAfter` keeps one event, `cardHealth` rolls a card's up; the hook in live.ts holds the map.
import type { NodeEvent, NodeMetrics, NodeState } from "./api";
import { PATH_SEPARATOR } from "./model";

/** Each plan node's latest event, by its id. */
export type HealthMap = ReadonlyMap<string, NodeEvent>;

const SEQ_HALF = 2 ** 31;

/**
 * Whether the 32-bit, wrapping count `next` comes after `last` (serial-number arithmetic, RFC 1982): an event of one
 * node object is newer when its count is less than half the counter's range ahead.
 */
export function seqAfter(next: number, last: number): boolean {
  const ahead = (next - last + 2 ** 32) % 2 ** 32;
  return ahead !== 0 && ahead < SEQ_HALF;
}

/** Whether `event` is news about its node: a newer object, or a later event (or the same again) of the same one. */
function newer(event: NodeEvent, last: NodeEvent | undefined): boolean {
  if (last === undefined) return true;
  const [instance, before] = [BigInt(event.instance), BigInt(last.instance)];
  if (instance !== before) return instance > before;
  const [seq, lastSeq] = [Number(event.seq), Number(last.seq)];
  return seq === lastSeq || seqAfter(seq, lastSeq);
}

/** The map after `event`; the same map when it is older than what is kept (an event resent after a lag, out of order). */
export function healthAfter(health: HealthMap, event: NodeEvent): HealthMap {
  if (!newer(event, health.get(event.node))) return health;
  return new Map(health).set(event.node, event);
}

/** What a card shows: its word, its tone, and, failing, how many pulls in a row failed. */
export type CardHealth = {
  readonly state: NodeState | "IDLE" | "DEGRADED";
  readonly label: string;
  readonly tone: "ok" | "warn" | "err" | "off";
  /** Why, in words, for its tooltip. */
  readonly title: string;
};

/** Worst first: what a card of several plan nodes shows is its worst one's. */
const SEVERITY: readonly NodeState[] = ["FAILED_TO_START", "DISABLED", "FAILING", "STOPPED", "RUNNING"];

function words(event: NodeEvent, nodes: number): CardHealth {
  const inner = nodes > 1 ? ` (${event.node.split(PATH_SEPARATOR).slice(1).join(PATH_SEPARATOR)})` : "";
  switch (event.state) {
    case "RUNNING":
      return { state: event.state, label: "ok", tone: "ok", title: "Running" };
    case "FAILING":
      return {
        state: event.state,
        label: `failing · ${event.consecutiveFailures} in a row`,
        tone: "err",
        title: `Its last ${event.consecutiveFailures} pulls failed${inner}`,
      };
    case "DISABLED":
      return {
        state: event.state,
        label: "disabled",
        tone: "err",
        title: `Not pulled after too many failures in a row, until a reload gives it new settings${inner}`,
      };
    case "FAILED_TO_START":
      return {
        state: event.state,
        label: "failed to start",
        tone: "err",
        title: `Its start failed; rasl tries again${inner}`,
      };
    case "STOPPED":
      return { state: event.state, label: "stopped", tone: "off", title: `Stopped${inner}` };
  }
}

/** A success rate (of pulls lately, 0..1) under this shows a running node as degraded. */
export const DEGRADED_BELOW = 0.99;

/**
 * What a card running as `planNodes` shows: its worst plan node's state from the node events (idle when none has
 * reported yet). Where that is running or idle, `metrics` (the card's, rolled up: model.ts rollUp) under
 * DEGRADED_BELOW shows it degraded; the events' worse states win. Its last error, if any, ends the tooltip.
 */
export function cardHealth(
  health: HealthMap,
  planNodes: readonly string[],
  metrics: NodeMetrics | undefined,
): CardHealth {
  const events = eventHealth(health, planNodes);
  const degraded =
    metrics !== undefined &&
    metrics.successRate < DEGRADED_BELOW &&
    (events.state === "RUNNING" || events.state === "IDLE");
  const shown: CardHealth = degraded
    ? {
        state: "DEGRADED",
        label: "degraded",
        tone: "warn",
        title: `${Number((metrics.successRate * 100).toFixed(1))}% of its pulls succeeded lately`,
      }
    : events;
  const lastError = metrics?.lastError ?? null;
  return lastError === null ? shown : { ...shown, title: `${shown.title}. Last error: ${lastError}` };
}

/** The card's health from the node events alone: its worst plan node's state, or idle when none has reported yet. */
function eventHealth(health: HealthMap, planNodes: readonly string[]): CardHealth {
  const events = planNodes.flatMap((id) => health.get(id) ?? []);
  const worst = events.reduce<NodeEvent | undefined>((found, event) => {
    if (found === undefined) return event;
    const [a, b] = [SEVERITY.indexOf(event.state), SEVERITY.indexOf(found.state)];
    if (a !== b) return a < b ? event : found;
    return event.consecutiveFailures > found.consecutiveFailures ? event : found;
  }, undefined);
  if (worst === undefined) return { state: "IDLE", label: "idle", tone: "off", title: "Not running yet" };
  return words(worst, planNodes.length);
}
