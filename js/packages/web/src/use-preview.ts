// The preview of the selected node's outputs, with the editor's unsaved changes (owner, 2026-12-17: an unsaved edit
// changes the preview, never the lights). Each change of the files version, the queue or the outputs asks again; rasl
// keeps one preview waiting and stops an older one, so only the latest answer is drawn (an older one that comes back
// later is dropped here too).
import { useEffect, useRef, useState } from "react";

import { type Edit, type PreviewOutcome, previewFrames } from "./api";
import { PREVIEW_SPAN, type PreviewTarget } from "./preview";

export type PreviewState =
  | { readonly status: "idle" }
  | { readonly status: "loading"; readonly last: PreviewOutcome | null }
  | { readonly status: "ready"; readonly answer: PreviewOutcome }
  | { readonly status: "failed"; readonly error: string };

export type PreviewOptions = {
  /** The files version the page shows; null: no graph yet, nothing asked. */
  readonly version: string | null;
  readonly edits: readonly Edit[];
  /** The plan outputs to preview; empty: nothing asked. */
  readonly targets: readonly PreviewTarget[];
};

/** The latest preview of `targets` for the files at `version` with `edits`. */
export function usePreview({ version, edits, targets }: PreviewOptions): PreviewState {
  const [state, setState] = useState<PreviewState>({ status: "idle" });
  const asked = useRef(0);
  const outputs = targets.map((t) => t.output);
  const key = JSON.stringify([version, edits, outputs]);
  useEffect(() => {
    const request = ++asked.current;
    if (version === null || outputs.length === 0) {
      setState({ status: "idle" });
      return;
    }
    setState((current) => ({
      status: "loading",
      last: current.status === "ready" ? current.answer : current.status === "loading" ? current.last : null,
    }));
    previewFrames({ baseVersion: version, edits, outputs, ...PREVIEW_SPAN }).then(
      (answer) => {
        // A newer request is on its way (this one may have been stopped for it): only the latest is drawn
        if (request !== asked.current || answer.stopped === "CANCELLED") return;
        setState({ status: "ready", answer });
      },
      (error: unknown) => {
        if (request === asked.current) setState({ status: "failed", error: String(error) });
      },
    );
  }, [key]);
  return state;
}
