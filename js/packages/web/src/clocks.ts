// What a graph's clock control shows and sends, from the running show's clocks (`clocks`) and where the files write
// each rate (`configGraph.clockSources`): playing or paused, its rate, the note when a command holds a rate the files
// do not say ("set by hand · file says 2") with the edit that keeps it, and the commands its buttons send. Pure.
import type { Clock, ClockCommand, ClockSource, Edit } from "./api";

/** How long a command eases its clock's rate, in wall seconds: a performance move, not a jump. */
export const CLOCK_EASE_SECONDS = 1;

/** A rate as config text: at most three decimals, no trailing zeros. */
export function rateText(rate: number): string {
  return String(Number(rate.toFixed(3)));
}

/** A rate edit and the graph it is sent with (its graphType; null: the running graph). */
export type RateEdit = { readonly edit: Edit; readonly graphType: string | null };

/**
 * The edit that writes `rate` where `source` says the clock's rate is written: its own block, its nested graph's node
 * line, its type's body; written nowhere, the nested graph's node line (its own block, which reaches only that clock).
 */
export function rateEdit(source: ClockSource, rate: number): RateEdit {
  const node = source.writtenAt === "NODE" || source.writtenAt === "NOWHERE" ? source.node : null;
  return { edit: { setClockRate: { node, rate: rateText(rate) } }, graphType: source.type };
}

export type ClockView = {
  /** The Transport's state: paused at rate 0. */
  readonly state: "running" | "paused";
  readonly rate: number;
  /** How the rate is set, when the files do not say it: a command's hold, or a live input. */
  readonly note: string | null;
  /** The edit "Keep" applies: writes the commanded rate into the files. Null when nothing is held. */
  readonly keep: RateEdit | null;
};

/** What the control of `clock` shows; `source` is where the files write its rate (none while they do not read). */
export function clockView(clock: Clock, source: ClockSource | undefined): ClockView {
  const state = clock.rate === 0 ? "paused" : "running";
  const filesRate = source?.rate ?? clock.planRate;
  if (clock.live)
    return {
      state,
      rate: clock.rate,
      note: clock.commanded ? "follows a live input · set by hand when it stops" : "follows a live input",
      keep: null,
    };
  if (!clock.commanded) return { state, rate: clock.rate, note: null, keep: null };
  return {
    state,
    rate: clock.rate,
    note: `set by hand · file says ${rateText(filesRate)}`,
    keep: source ? rateEdit(source, clock.rate) : null,
  };
}

/** What Keep depends on besides a held rate. */
export type KeepConditions = {
  /** The canvas shows a graph the server can save. */
  readonly editable: boolean;
  /** A Keep is on its way. */
  readonly saving: boolean;
  /** How many edits are queued. */
  readonly queued: number;
};

/**
 * Why Keep cannot write the held rate now, in words for its tooltip; null when it can. Keep saves at once, so with
 * edits queued it would change the files under them and leave their batch checked against files that are gone.
 */
export function keepBlocked({ editable, saving, queued }: KeepConditions): string | null {
  if (!editable) return "The config files cannot be edited here";
  if (saving) return "Saving the rate…";
  if (queued > 0) return "Save or discard the queued changes first: Keep saves at once";
  return null;
}

/** The commands a clock control sends: play eases back to the last rate set, pause to 0, a rate to that rate. */
export const clockCommands = {
  play: (): ClockCommand => ({ start: { seconds: CLOCK_EASE_SECONDS } }),
  pause: (): ClockCommand => ({ stop: { seconds: CLOCK_EASE_SECONDS } }),
  rate: (rate: number): ClockCommand => ({ setRate: { rate, seconds: CLOCK_EASE_SECONDS } }),
} as const;
