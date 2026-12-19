import { describe as group, expect, it } from "vitest";

import type { NodeEvent } from "./api";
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
    expect(cardHealth(health, ["hue"])).toMatchObject({ label: "failing · 3 in a row", tone: "err" });
  });

  it("keeps a later event over an older one sent late, and a new object over the old", () => {
    const health = fold([
      event({ state: "FAILING", consecutiveFailures: 2, seq: "5" }),
      event({ state: "RUNNING", seq: "3" }),
    ]);
    expect(cardHealth(health, ["hue"]).state).toBe("FAILING");
    const restarted = healthAfter(health, event({ instance: "2", state: "RUNNING", seq: "1" }));
    expect(cardHealth(restarted, ["hue"]).label).toBe("ok");
    // The old object's events, still on their way, change nothing
    expect(healthAfter(restarted, event({ instance: "1", state: "STOPPED", seq: "9" }))).toBe(restarted);
  });

  it("says disabled and failed to start, and idle for a node that has not reported", () => {
    const health = fold([event({ node: "a", state: "DISABLED" }), event({ node: "b", state: "FAILED_TO_START" })]);
    expect(cardHealth(health, ["a"]).label).toBe("disabled");
    expect(cardHealth(health, ["b"]).label).toBe("failed to start");
    expect(cardHealth(health, ["c"])).toMatchObject({ state: "IDLE", label: "idle", tone: "off" });
  });

  it("rolls a node of a graph type up to its worst inner node, naming it", () => {
    const health = fold([
      event({ node: "fade_a/smooth" }),
      event({ node: "fade_a/gain", state: "FAILING", consecutiveFailures: 7 }),
    ]);
    const card = cardHealth(health, ["fade_a/smooth", "fade_a/gain"]);
    expect(card.label).toBe("failing · 7 in a row");
    expect(card.title).toContain("(gain)");
  });
});
