// The preview of the selected node's outputs, with the editor's unsaved changes (owner, 2026-12-17: an unsaved edit
// changes the preview, never the lights). Each change of the files version, the queue or the outputs asks again, and
// closes the request before it (the server then stops that job at its next tick), so only the latest answer is drawn.
// rasl keeps one preview waiting for every page, so another page's newer one can take this page's latest one's place:
// that says so, with a retry, rather than asking again by itself (two pages would push each other out).
import { useEffect, useState } from "react";

import { type Edit, type PreviewInput, type PreviewOutcome, previewFrames } from "./api";
import { PREVIEW_SPAN, type PreviewTarget, previewOutputs } from "./preview";

export type PreviewState =
  | { readonly status: "idle" }
  | { readonly status: "loading"; readonly last: PreviewOutcome | null }
  | { readonly status: "ready"; readonly answer: PreviewOutcome }
  /** The server stopped this page's latest preview for another page's newer one. */
  | { readonly status: "displaced" }
  | { readonly status: "failed"; readonly error: string };

export type PreviewOptions = {
  /** The files version the page shows; null: no graph yet, nothing asked. */
  readonly version: string | null;
  readonly edits: readonly Edit[];
  /** The plan outputs to preview; empty: nothing asked. */
  readonly targets: readonly PreviewTarget[];
};

export type Preview = {
  readonly state: PreviewState;
  /** Ask for the same preview again (after another page's displaced it). */
  readonly retry: () => void;
};

/** The state once the latest request's answer is in: a cancelled one was displaced by another page's. */
export function answeredState(answer: PreviewOutcome): PreviewState {
  return answer.stopped === "CANCELLED" ? { status: "displaced" } : { status: "ready", answer };
}

/** The state while a request is on its way: the last frames stay drawn until the answer replaces them. */
export function loadingState(current: PreviewState): PreviewState {
  const last = current.status === "ready" ? current.answer : current.status === "loading" ? current.last : null;
  return { status: "loading", last };
}

/** Asks for one preview. */
export type AskPreview = (input: PreviewInput, signal: AbortSignal) => Promise<PreviewOutcome>;

/**
 * Ask for `input` and put each state through `update`; the returned function closes the request (aborting the fetch,
 * which stops the job on the server), after which nothing more is put.
 */
export function askPreview(
  input: PreviewInput,
  update: (next: (current: PreviewState) => PreviewState) => void,
  ask: AskPreview = previewFrames,
): () => void {
  const controller = new AbortController();
  update(loadingState);
  ask(input, controller.signal).then(
    (answer) => {
      if (!controller.signal.aborted) update(() => answeredState(answer));
    },
    (error: unknown) => {
      if (!controller.signal.aborted) update(() => ({ status: "failed", error: String(error) }));
    },
  );
  return () => controller.abort();
}

/** The latest preview of `targets` for the files at `version` with `edits`. */
export function usePreview({ version, edits, targets }: PreviewOptions): Preview {
  const [state, setState] = useState<PreviewState>({ status: "idle" });
  const [attempt, setAttempt] = useState(0);
  const outputs = previewOutputs(targets);
  const key = JSON.stringify([version, edits, outputs]);
  useEffect(() => {
    if (version === null || outputs.length === 0) {
      setState({ status: "idle" });
      return;
    }
    return askPreview({ baseVersion: version, edits, outputs, ...PREVIEW_SPAN }, setState);
  }, [key, attempt]);
  return { state, retry: () => setAttempt((n) => n + 1) };
}
