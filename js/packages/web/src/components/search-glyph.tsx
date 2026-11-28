// A magnifier on patchbay's glyph grid (patchbay has no search glyph): the top bar's Commands button, which opens the
// whole command palette on a screen with no keyboard for Mod+K.
import { Glyph } from "@mcurcio/patchbay/primitives";
import type { ReactElement } from "react";

export function SearchGlyph(): ReactElement {
  return (
    <Glyph>
      <circle cx="7" cy="7" r="4.25" />
      <path d="M10.25 10.25 13.5 13.5" />
    </Glyph>
  );
}
