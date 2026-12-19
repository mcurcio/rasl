import { describe as group, expect, it } from "vitest";

import type { ChangeEvent } from "./api";
import { type ChangeState, changesAfter, NO_CHANGES, stepWords } from "./save-steps";

const status = (over: Partial<Extract<ChangeEvent, { __typename: "StatusEvent" }>> = {}): ChangeEvent => ({
  __typename: "StatusEvent",
  files: "v1",
  running: "v1",
  settled: true,
  lastFailure: null,
  restartChanges: [],
  ...over,
});

function fold(events: readonly ChangeEvent[], from: ChangeState = NO_CHANGES): ChangeState {
  return events.reduce(changesAfter, from);
}

const labels = (state: ChangeState): string[] => (state.steps ? stepWords(state.steps).map((w) => w.label) : []);

group("changesAfter", () => {
  it("shows nothing before a save, then Saved, Reloaded and Settled as each happens", () => {
    const start = fold([status()]);
    expect(start.known).toBe(true);
    expect(labels(start)).toEqual([]);
    const saved = fold([{ __typename: "SavedEvent", files: "v2" }], start);
    expect(labels(saved)).toEqual(["Saved"]);
    expect(saved.files).toBe("v2");
    const reloaded = changesAfter(saved, { __typename: "ReloadedEvent", running: "v2" });
    expect(labels(reloaded)).toEqual(["Saved", "Reloaded"]);
    const settled = changesAfter(reloaded, { __typename: "SettledEvent", running: "v2" });
    expect(labels(settled)).toEqual(["Saved", "Reloaded", "Settled"]);
  });

  it("a failed reload says why, and the reason stays until a reload succeeds", () => {
    const failed = fold([
      status(),
      { __typename: "SavedEvent", files: "v2" },
      {
        __typename: "ReloadFailedEvent",
        files: "v2",
        running: "v1",
        problem: { __typename: "RefusedProblem", message: "the runtime refused it" },
      },
    ]);
    expect(labels(failed)).toEqual(["Saved", "Reload failed"]);
    expect(failed.steps?.failure).toBe("the runtime refused it");
    expect(failed.reloadError).toBe("the runtime refused it");
    expect(failed.running).toBe("v1");
    const fixed = fold(
      [
        { __typename: "SavedEvent", files: "v3" },
        { __typename: "ReloadedEvent", running: "v3" },
      ],
      failed,
    );
    expect(fixed.reloadError).toBeNull();
    expect(labels(fixed)).toEqual(["Saved", "Reloaded"]);
  });

  it("a problem placed in a file names the file and line", () => {
    const failed = fold([
      status(),
      { __typename: "SavedEvent", files: "v2" },
      {
        __typename: "ReloadFailedEvent",
        files: "v2",
        running: "v1",
        problem: {
          __typename: "ConfigProblem",
          message: "Unknown node type 'Nope'",
          formatted: "",
          path: "/config/rasl.conf",
          line: 3,
          column: 4,
          connection: null,
        },
      },
    ]);
    expect(failed.reloadError).toBe("rasl.conf:3: Unknown node type 'Nope'");
  });

  it("a save a newer one overtook shows nothing, and the newer one's steps follow", () => {
    const state = fold([
      status(),
      { __typename: "SavedEvent", files: "v2" },
      { __typename: "SupersededEvent", files: "v2" },
    ]);
    expect(state.steps).toBeNull();
    // The newer save's SAVED comes after; an older SETTLED changes nothing
    const next = fold(
      [
        { __typename: "SavedEvent", files: "v3" },
        { __typename: "SettledEvent", running: "v1" },
      ],
      state,
    );
    expect(labels(next)).toEqual(["Saved"]);
  });

  it("a STATUS after falling behind moves the save on to what ran, or drops it when overtaken", () => {
    const saved = fold([status(), { __typename: "SavedEvent", files: "v2" }]);
    expect(labels(changesAfter(saved, status({ files: "v2", running: "v2", settled: false })))).toEqual([
      "Saved",
      "Reloaded",
    ]);
    expect(labels(changesAfter(saved, status({ files: "v2", running: "v2", settled: true })))).toEqual([
      "Saved",
      "Reloaded",
      "Settled",
    ]);
    expect(changesAfter(saved, status({ files: "v3", running: "v1" })).steps).toBeNull();
    expect(labels(changesAfter(saved, status({ files: "v2", running: "v1" })))).toEqual(["Saved"]);
  });

  it("keeps the settings waiting for a restart from STATUS and NEEDS_RESTART, emptied by a revert", () => {
    const state = fold([
      status({ restartChanges: ["changed ui port"] }),
      { __typename: "NeedsRestartEvent", files: "v2", changes: ["changed ui port", "changed runtime fps"] },
    ]);
    expect(state.restartChanges).toEqual(["changed ui port", "changed runtime fps"]);
    expect(changesAfter(state, { __typename: "NeedsRestartEvent", files: "v3", changes: [] }).restartChanges).toEqual(
      [],
    );
  });

  it("STATUS carries the last failure and an unreadable root file", () => {
    const state = fold([
      status({ files: null, lastFailure: { __typename: "UnreadableProblem", message: "Config file not found" } }),
    ]);
    expect(state.files).toBeNull();
    expect(state.reloadError).toBe("Config file not found");
  });
});
