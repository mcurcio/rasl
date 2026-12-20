// What the editor shows of the config's reload, from the server's change events (`changeEvents`): the steps of the
// latest save (Saved, Reloaded, Settled, or the reload's failure), the last reload's failure, the settings waiting for a
// restart, and the files version on disk (a newer one makes the editor read the graph again). Pure: `changesAfter`
// folds one event into the state; the hook in live.ts holds it.
import type { ChangeEvent, ReloadProblem } from "./api";

/** The steps a save reaches, in order; `failed` ends it instead of `reloaded`. */
export const SaveStepKinds = { Saved: "saved", Reloaded: "reloaded", Settled: "settled", Failed: "failed" } as const;
export type SaveStepKind = (typeof SaveStepKinds)[keyof typeof SaveStepKinds];

/** The latest save's steps: the files version it wrote, how far it got, and why it failed. */
export type SaveSteps = {
  readonly files: string;
  readonly step: SaveStepKind;
  /** The reload's problem, in words, once it failed. */
  readonly failure: string | null;
};

export type ChangeState = {
  /** Whether STATUS has come: until then nothing is known (the server sends it first). */
  readonly known: boolean;
  /** The files version on disk; null when the root file cannot be read. */
  readonly files: string | null;
  /** The files version the show runs. */
  readonly running: string | null;
  /** The latest save's steps; null with none to show (none yet, or a newer save overtook it). */
  readonly steps: SaveSteps | null;
  /** Why the last reload failed, in words; null once one succeeds. */
  readonly reloadError: string | null;
  /** The settings changed since rasl started that apply only when it starts again. */
  readonly restartChanges: readonly string[];
};

export const NO_CHANGES: ChangeState = {
  known: false,
  files: null,
  running: null,
  steps: null,
  reloadError: null,
  restartChanges: [],
};

/** A reload problem in words: a problem placed in the files says where. */
export function problemWords(problem: ReloadProblem): string {
  if (problem.__typename === "ConfigProblem") {
    const where = problem.path ? `${problem.path.split("/").pop() ?? problem.path}:${problem.line}: ` : "";
    return `${where}${problem.message}`;
  }
  return problem.message;
}

/** The steps after a fresh STATUS: kept while that save is still the one on disk, moved on to what STATUS says ran. */
function stepsAfterStatus(
  steps: SaveSteps | null,
  status: Extract<ChangeEvent, { __typename: "StatusEvent" }>,
): SaveSteps | null {
  if (steps === null) return null;
  if (status.running === steps.files)
    return { ...steps, step: status.settled ? SaveStepKinds.Settled : SaveStepKinds.Reloaded, failure: null };
  return status.files === steps.files ? steps : null;
}

/** The state after `event`. */
export function changesAfter(state: ChangeState, event: ChangeEvent): ChangeState {
  const steps = state.steps;
  switch (event.__typename) {
    case "StatusEvent":
      return {
        known: true,
        files: event.files,
        running: event.running,
        steps: stepsAfterStatus(steps, event),
        reloadError: event.lastFailure ? problemWords(event.lastFailure) : null,
        restartChanges: event.restartChanges,
      };
    case "SavedEvent":
      return {
        ...state,
        files: event.files,
        steps: { files: event.files, step: SaveStepKinds.Saved, failure: null },
      };
    case "ReloadedEvent":
      return {
        ...state,
        running: event.running,
        reloadError: null,
        steps: steps?.files === event.running ? { ...steps, step: SaveStepKinds.Reloaded } : steps,
      };
    case "ReloadFailedEvent": {
      const words = problemWords(event.problem);
      const ours = steps !== null && (event.files === null || event.files === steps.files);
      return {
        ...state,
        running: event.running,
        reloadError: words,
        steps: ours ? { ...steps, step: SaveStepKinds.Failed, failure: words } : steps,
      };
    }
    case "SupersededEvent":
      // A save a newer one overtook never runs: it shows nothing
      return steps?.files === event.files ? { ...state, steps: null } : state;
    case "NeedsRestartEvent":
      return { ...state, restartChanges: event.changes };
    case "SettledEvent":
      return {
        ...state,
        steps:
          steps?.files === event.running && steps.step === SaveStepKinds.Reloaded
            ? { ...steps, step: SaveStepKinds.Settled }
            : steps,
      };
  }
}

/** The words of each step a save has reached, in order, with whether it went wrong. */
export function stepWords(steps: SaveSteps): readonly { readonly label: string; readonly failed: boolean }[] {
  const reached = (kinds: readonly SaveStepKind[]): boolean => kinds.includes(steps.step);
  return [
    { label: "Saved", failed: false },
    ...(reached([SaveStepKinds.Reloaded, SaveStepKinds.Settled]) ? [{ label: "Reloaded", failed: false }] : []),
    ...(reached([SaveStepKinds.Settled]) ? [{ label: "Settled", failed: false }] : []),
    ...(reached([SaveStepKinds.Failed]) ? [{ label: "Reload failed", failed: true }] : []),
  ];
}
