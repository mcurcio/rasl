import { describe as group, expect, it } from "vitest";

import type { Clock, ClockSource } from "./api";
import { CLOCK_EASE_SECONDS, clockCommands, clockView, keepBlocked, rateText } from "./clocks";

const clock = (over: Partial<Clock> = {}): Clock => ({
  graph: "",
  parent: null,
  rate: 1,
  planRate: 1,
  commanded: false,
  live: false,
  ...over,
});

const source = (over: Partial<ClockSource> = {}): ClockSource => ({
  graph: "",
  rate: 2,
  writtenAt: "GRAPH",
  type: null,
  node: null,
  ...over,
});

group("clockView", () => {
  it("plays at its rate, paused at 0, with no note while the files say the rate", () => {
    expect(clockView(clock({ rate: 0.5 }), source())).toEqual({ state: "running", rate: 0.5, note: null, keep: null });
    expect(clockView(clock({ rate: 0 }), source()).state).toBe("paused");
  });

  it("while commanded says what the files say, and Keep writes the rate where it is written", () => {
    const view = clockView(clock({ rate: 0, commanded: true, planRate: 2 }), source());
    expect(view.note).toBe("set by hand · file says 2");
    expect(view.keep).toEqual({ edit: { setClockRate: { node: null, rate: "0" } }, graphType: null });
    // A nested graph's node line, in a type's body
    const nested = clockView(
      clock({ graph: "left/inner", rate: 0.25, commanded: true }),
      source({ graph: "left/inner", writtenAt: "NODE", type: "Look", node: "inner", rate: 1.5 }),
    );
    expect(nested.note).toBe("set by hand · file says 1.5");
    expect(nested.keep).toEqual({ edit: { setClockRate: { node: "inner", rate: "0.25" } }, graphType: "Look" });
    // The type's default reaches every node of the type
    const typed = clockView(
      clock({ graph: "fast", rate: 3, commanded: true }),
      source({ graph: "fast", writtenAt: "TYPE", type: "Look", node: null }),
    );
    expect(typed.keep).toEqual({ edit: { setClockRate: { node: null, rate: "3" } }, graphType: "Look" });
  });

  it("written nowhere, Keep writes the nested graph's own node line", () => {
    const view = clockView(
      clock({ graph: "fade_a", rate: 0.5, commanded: true }),
      source({ graph: "fade_a", writtenAt: "NOWHERE", rate: 1, node: "fade_a" }),
    );
    expect(view.note).toBe("set by hand · file says 1");
    expect(view.keep).toEqual({ edit: { setClockRate: { node: "fade_a", rate: "0.5" } }, graphType: null });
  });

  it("a live clock shows its state and offers no Keep, its commands waiting for the input to go", () => {
    const view = clockView(clock({ graph: "x", rate: 0.7, live: true }), undefined);
    expect(view).toEqual({ state: "running", rate: 0.7, note: "follows a live input", keep: null });
  });

  it("without a source (the files do not read) says the plan's rate, with nothing to keep", () => {
    const view = clockView(clock({ rate: 0, commanded: true, planRate: 1 }), undefined);
    expect(view.note).toBe("set by hand · file says 1");
    expect(view.keep).toBeNull();
  });
});

group("clock commands and rates", () => {
  it("ease over the editor's one ease time", () => {
    expect(clockCommands.play()).toEqual({ start: { seconds: CLOCK_EASE_SECONDS } });
    expect(clockCommands.pause()).toEqual({ stop: { seconds: CLOCK_EASE_SECONDS } });
    expect(clockCommands.rate(0.5)).toEqual({ setRate: { rate: 0.5, seconds: CLOCK_EASE_SECONDS } });
  });

  it("writes a rate as short config text", () => {
    expect(rateText(2)).toBe("2");
    expect(rateText(0.333333)).toBe("0.333");
    expect(rateText(1.5)).toBe("1.5");
  });
});

group("keepBlocked", () => {
  it("lets Keep save only on an editable graph with no Keep on its way and no edit queued", () => {
    expect(keepBlocked({ editable: true, saving: false, queued: 0 })).toBeNull();
    expect(keepBlocked({ editable: false, saving: false, queued: 0 })).toBe("The config files cannot be edited here");
    expect(keepBlocked({ editable: true, saving: true, queued: 0 })).toBe("Saving the rate…");
    expect(keepBlocked({ editable: true, saving: false, queued: 2 })).toBe(
      "Save or discard the queued changes first: Keep saves at once",
    );
  });
});
