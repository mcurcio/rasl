import { describe as group, expect, it } from "vitest";

import type { PreviewInput, PreviewOutcome } from "./api";
import { askPreview, type AskPreview, type PreviewState } from "./use-preview";

const INPUT: PreviewInput = { baseVersion: "v1", edits: [], outputs: ["wave.out"], from: 0, to: 10, samples: 60 };

const answer = (stopped: PreviewOutcome["stopped"] = null): PreviewOutcome => ({
  outcome: { ok: stopped === null, version: "v1", conflict: null, refused: null, error: null },
  stopped,
  reason: stopped === null ? null : "stopped",
  times: [],
  outputs: [],
});

/** A fake server: each request's signal, and a way to answer it. */
function fakeServer(): { ask: AskPreview; signals: AbortSignal[]; answer: (outcome: PreviewOutcome) => void } {
  const signals: AbortSignal[] = [];
  let resolve: (outcome: PreviewOutcome) => void = () => undefined;
  return {
    signals,
    ask: (_input, signal) => {
      signals.push(signal);
      return new Promise((done) => {
        resolve = done;
      });
    },
    answer: (outcome) => resolve(outcome),
  };
}

/** The states `askPreview` puts, folded from idle. */
function recorder(): { update: (next: (current: PreviewState) => PreviewState) => void; state: () => PreviewState } {
  let state: PreviewState = { status: "idle" };
  return { update: (next) => (state = next(state)), state: () => state };
}

const settle = (): Promise<void> => new Promise((done) => setTimeout(done, 0));

group("askPreview", () => {
  it("loads, then shows the answer", async () => {
    const server = fakeServer();
    const states = recorder();
    askPreview(INPUT, states.update, server.ask);
    expect(states.state()).toEqual({ status: "loading", last: null });
    server.answer(answer());
    await settle();
    expect(states.state()).toEqual({ status: "ready", answer: answer() });
  });

  it("says another page's preview took its place when the latest request comes back cancelled", async () => {
    const server = fakeServer();
    const states = recorder();
    askPreview(INPUT, states.update, server.ask);
    server.answer(answer("CANCELLED"));
    await settle();
    expect(states.state()).toEqual({ status: "displaced" });
  });

  it("aborts the request when closed, and draws nothing that comes back after", async () => {
    const server = fakeServer();
    const states = recorder();
    const close = askPreview(INPUT, states.update, server.ask);
    expect(server.signals[0]?.aborted).toBe(false);
    close();
    expect(server.signals[0]?.aborted).toBe(true);
    server.answer(answer());
    await settle();
    expect(states.state()).toEqual({ status: "loading", last: null });
  });

  it("keeps the last frames drawn while a newer request loads", async () => {
    const server = fakeServer();
    const states = recorder();
    askPreview(INPUT, states.update, server.ask);
    server.answer(answer());
    await settle();
    askPreview(INPUT, states.update, server.ask);
    expect(states.state()).toEqual({ status: "loading", last: answer() });
  });
});
