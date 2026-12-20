import { describe as group, expect, it } from "vitest";

import type { NodeEvent, NodeMetrics } from "./api";
import { cardHealth, healthAfter, type HealthMap, seqAfter } from "./node-health";

const event = (over: Partial<NodeEvent> = {}): NodeEvent => ({
  node: "hue",
  instance: "1",
  state: "RUNNING",
  consecutiveFailures: 0,
  seq: "1",
  ...over,
});

const fold = (events: readonly NodeEvent[]): HealthMap => events.reduce(healthAfter, new Map() as HealthMap);

group("seqAfter", () => {
  it("compares the wrapping 32-bit count as serial numbers", () => {
    expect(seqAfter(2, 1)).toBe(true);
    expect(seqAfter(1, 2)).toBe(false);
    expect(seqAfter(1, 1)).toBe(false);
    expect(seqAfter(0, 2 ** 32 - 1)).toBe(true);
    expect(seqAfter(2 ** 32 - 1, 0)).toBe(false);
  });
});

group("healthAfter and cardHealth", () => {
  it("shows the latest state, failing with how many pulls in a row", () => {
    const health = fold([event(), event({ state: "FAILING", consecutiveFailures: 3, seq: "4" })]);
    expect(cardHealth(health, ["hue"], undefined)).toMatchObject({ label: "failing · 3 in a row", tone: "err" });
  });

  it("keeps a later event over an older one sent late, and a new object over the old", () => {
    const health = fold([
      event({ state: "FAILING", consecutiveFailures: 2, seq: "5" }),
      event({ state: "RUNNING", seq: "3" }),
    ]);
    expect(cardHealth(health, ["hue"], undefined).state).toBe("FAILING");
    const restarted = healthAfter(health, event({ instance: "2", state: "RUNNING", seq: "1" }));
    expect(cardHealth(restarted, ["hue"], undefined).label).toBe("ok");
    // The old object's events, still on their way, change nothing
    expect(healthAfter(restarted, event({ instance: "1", state: "STOPPED", seq: "9" }))).toBe(restarted);
  });

  it("says disabled and failed to start, and idle for a node that has not reported", () => {
    const health = fold([event({ node: "a", state: "DISABLED" }), event({ node: "b", state: "FAILED_TO_START" })]);
    expect(cardHealth(health, ["a"], undefined).label).toBe("disabled");
    expect(cardHealth(health, ["b"], undefined).label).toBe("failed to start");
    expect(cardHealth(health, ["c"], undefined)).toMatchObject({ state: "IDLE", label: "idle", tone: "off" });
  });

  it("rolls a node of a graph type up to its worst inner node, naming it", () => {
    const health = fold([
      event({ node: "fade_a/smooth" }),
      event({ node: "fade_a/gain", state: "FAILING", consecutiveFailures: 7 }),
    ]);
    const card = cardHealth(health, ["fade_a/smooth", "fade_a/gain"], undefined);
    expect(card.label).toBe("failing · 7 in a row");
    expect(card.title).toContain("(gain)");
  });
});

group("cardHealth with the live metrics", () => {
  const metrics = (over: Partial<NodeMetrics> = {}): NodeMetrics => ({
    nodeId: "hue",
    successRate: 1,
    avgExecutionTimeMs: 1,
    lastError: null,
    handleCount: 1,
    ...over,
  });

  it("shows a running node under 99% of pulls succeeding as degraded, with its last error in the tooltip", () => {
    const card = cardHealth(fold([event()]), ["hue"], metrics({ successRate: 0.9, lastError: "timed out" }));
    expect(card).toMatchObject({ state: "DEGRADED", label: "degraded", tone: "warn" });
    expect(card.title).toBe("90% of its pulls succeeded lately. Last error: timed out");
  });

  it("shows degraded on a node that has not reported an event yet", () => {
    expect(cardHealth(new Map(), ["hue"], metrics({ successRate: 0.5 })).state).toBe("DEGRADED");
  });

  it("lets the node events' worse states win over degraded, keeping the last error in the tooltip", () => {
    const failing = fold([event({ state: "FAILING", consecutiveFailures: 2 })]);
    const card = cardHealth(failing, ["hue"], metrics({ successRate: 0.5, lastError: "boom" }));
    expect(card).toMatchObject({ state: "FAILING", tone: "err" });
    expect(card.title).toBe("Its last 2 pulls failed. Last error: boom");
    const stopped = fold([event({ state: "STOPPED" })]);
    expect(cardHealth(stopped, ["hue"], metrics({ successRate: 0.5 })).state).toBe("STOPPED");
  });

  it("stays ok at 99% or more, the last error still in the tooltip", () => {
    const card = cardHealth(fold([event()]), ["hue"], metrics({ successRate: 0.99, lastError: "once" }));
    expect(card).toMatchObject({ state: "RUNNING", label: "ok", title: "Running. Last error: once" });
  });
});
