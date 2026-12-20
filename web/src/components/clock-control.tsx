// A graph's clock control, drawn by patchbay's Transport: play, pause and its rate (the commands rasl eases over a
// second), and, while a command holds a rate the files do not say, the note "set by hand · file says 2" with a Keep
// button that writes that rate into the files (disabled, its tooltip saying why, while it cannot). On the top bar it steers the show's clock at full size; on a nested
// graph's box header, small, it has play and pause only (the rate, the note and Keep are in the inspector, and the note
// is the control's tooltip). What it shows comes from clocks.ts clockView; it only draws and asks.
import { Transport, type TransportControl } from "@mcurcio/patchbay/composites";
import { Button } from "@mcurcio/patchbay/primitives";
import type { ReactElement } from "react";

import type { ClockView } from "../clocks";

export type ClockControlProps = {
  readonly view: ClockView;
  /** What it steers, its group's accessible name ("Show clock", "Clock of fade_a"). */
  readonly label: string;
  /** `sm` on a box header: play and pause only. */
  readonly size?: "md" | "sm";
  readonly onPlay: () => void;
  readonly onPause: () => void;
  readonly onRate: (rate: number) => void;
  /** Write the held rate into the files, or why it cannot now (clocks.ts keepBlocked), for the button's tooltip. */
  readonly keep: KeepAction;
};

export type KeepAction = { readonly run: () => void } | { readonly blocked: string };

const FULL: readonly TransportControl[] = ["play", "pause", "rate"];
const COMPACT: readonly TransportControl[] = ["play", "pause"];

export function ClockControl({
  view,
  label,
  size = "md",
  onPlay,
  onPause,
  onRate,
  keep,
}: ClockControlProps): ReactElement {
  const compact = size === "sm";
  return (
    <Transport
      className={compact ? "clock-control nodrag nopan nokey" : "clock-control"}
      data-commanded={view.note !== null && view.keep !== null}
      state={view.state}
      rate={view.rate}
      label={label}
      size={size}
      controls={compact ? COMPACT : FULL}
      rateMax={8}
      rateDecimals={2}
      onPlay={onPlay}
      onPause={onPause}
      onRateChange={onRate}
      title={compact ? (view.note ?? undefined) : undefined}
      note={compact ? undefined : (view.note ?? undefined)}
      actions={
        !compact && view.keep !== null ? (
          <Button
            size="sm"
            disabled={"blocked" in keep}
            title={"blocked" in keep ? keep.blocked : "Write this rate into the config files"}
            onClick={() => {
              if ("run" in keep) keep.run();
            }}
          >
            Keep
          </Button>
        ) : undefined
      }
      labels={{ buttons: `${label}: playback` }}
    />
  );
}
