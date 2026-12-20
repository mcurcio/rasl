// The latest save's steps on the top bar, from the change events (save-steps.ts): Saved, then Reloaded, then Settled as
// each happens, or "Reload failed" (its reason is the page's banner, which says the show keeps the last version). A save
// a newer one overtook shows nothing. Drawn by patchbay's StatusWords, one polite live region.
import { StatusWords } from "@mcurcio/patchbay/composites";
import type { ReactElement } from "react";

import { type SaveSteps, stepWords } from "../save-steps";

export function SaveStatus({ steps }: { readonly steps: SaveSteps | null }): ReactElement {
  const items =
    steps === null
      ? []
      : stepWords(steps).map((word) => ({
          tone: word.failed ? "err" : "ok",
          label: word.label,
          title: word.failed ? (steps.failure ?? undefined) : undefined,
        }));
  return <StatusWords className="save-status" aria-label="Save" data-step={steps?.step ?? "none"} items={items} />;
}
