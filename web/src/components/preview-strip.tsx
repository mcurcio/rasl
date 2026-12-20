// The selected node's preview in the inspector: one patchbay FrameStrip per output over the first seconds of show time
// from a fresh start, for the saved files plus the queued changes, or the reason an output cannot be previewed. The
// frames, the reasons and the request are preview.ts's and use-preview.ts's; this only draws them.
import { FrameStrip } from "@mcurcio/patchbay/composites";
import { Button, SectionTitle } from "@mcurcio/patchbay/primitives";
import type { ReactElement } from "react";

import {
  DISPLACED_REASON,
  outcomeReason,
  PREVIEW_SPAN,
  type PreviewSkip,
  type PreviewTarget,
  stripFrames,
  unavailableReason,
} from "../preview";
import type { PreviewState } from "../use-preview";

export type PreviewStripsProps = {
  readonly node: string;
  readonly targets: readonly PreviewTarget[] | PreviewSkip;
  readonly state: PreviewState;
  /** How many queued changes the preview includes. */
  readonly queued: number;
  /** Ask again, after another page's preview took this one's place. */
  readonly onRetry: () => void;
};

const time = (t: number): string => `${Number(t.toFixed(2))} s`;

export function PreviewStrips({ node, targets, state, queued, onRetry }: PreviewStripsProps): ReactElement {
  const caption = `From the files${queued > 0 ? ` with your ${queued === 1 ? "unsaved change" : `${queued} unsaved changes`}` : ""}, from start`;
  const answer = state.status === "ready" ? state.answer : state.status === "loading" ? state.last : null;
  const whole =
    "reason" in targets
      ? targets.reason
      : state.status === "failed"
        ? `No preview: ${state.error}`
        : state.status === "displaced"
          ? DISPLACED_REASON
          : answer
            ? outcomeReason(answer)
            : null;
  const list = "reason" in targets ? [] : targets;
  return (
    <section
      className="live-section"
      aria-label="Preview"
      data-status={state.status}
      aria-busy={state.status === "loading"}
    >
      <SectionTitle>Preview</SectionTitle>
      {list.length === 0 && whole === null ? <p className="muted small">This node has no outputs to preview.</p> : null}
      {whole !== null ? (
        <p className="muted small" role="note">
          {whole}
          {state.status === "displaced" && !("reason" in targets) ? (
            <>
              {" "}
              <Button size="sm" onClick={onRetry}>
                Retry
              </Button>
            </>
          ) : null}
        </p>
      ) : (
        list.map((target) => {
          const output = answer?.outputs.find((o) => o.output === target.output);
          const label = `${node}.${target.name}`;
          if (!output)
            return (
              <FrameStrip
                key={target.name}
                label={label}
                frames={[]}
                start={PREVIEW_SPAN.from}
                end={PREVIEW_SPAN.to}
                caption={`${label}: working it out`}
                labels={{ time, empty: "Working it out…" }}
              />
            );
          const reason = unavailableReason(output);
          const strip = stripFrames(output);
          return (
            <FrameStrip
              key={target.name}
              className="preview-strip"
              data-output={label}
              label={label}
              frames={reason === null ? strip.frames : []}
              min={strip.min}
              max={strip.max}
              start={PREVIEW_SPAN.from}
              end={PREVIEW_SPAN.to}
              reason={reason ?? undefined}
              caption={reason === null ? `${label}, ${strip.shows}. ${caption}` : `${label}. ${caption}`}
              labels={{ time }}
            />
          );
        })
      )}
    </section>
  );
}
