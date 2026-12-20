import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe as group, expect, it } from "vitest";

import type { ViewEdge, ViewNode } from "../model";
import { Inspector, type InspectorProps } from "./inspector";

const NODE: ViewNode = {
  id: "hue",
  type: "HueSource",
  status: "saved",
  renamedFrom: null,
  inputs: [{ name: "speed", types: ["number"], minCount: null, maxCount: null, components: 1, default: true, refuses: [], requiredComponents: null }],
  outputs: [{ name: "color", types: ["color"], minCount: null, maxCount: null, components: 3, default: true, refuses: [], requiredComponents: null }],
  values: "",
  use: "rainbow",
  settings: [
    {
      key: "rate",
      index: 0,
      values: "2",
      written: "$rate",
      locked: null,
      definition: null,
      hasBlock: false,
      queued: null,
      removed: false,
    },
  ],
  locked: null,
  error: null,
  place: { path: "/config/rasl.conf", line: 3 },
  planNodes: ["hue"],
  frame: null,
  within: null,
  expandable: false,
};

const EDGE: ViewEdge = {
  key: "console|hue|dmx",
  target: "console",
  source: "hue",
  port: "dmx",
  sourceNode: "hue",
  sourcePort: "color",
  targetPort: "dmx",
  repeat: null,
  repeatUntil: null,
  status: "saved",
  locked: null,
  place: { path: "/config/rasl.conf", line: 7 },
};

function render(props: Partial<InspectorProps>): string {
  const none = (): void => undefined;
  return renderToStaticMarkup(
    createElement(Inspector, {
      node: null,
      edge: null,
      metrics: undefined,
      editable: false,
      onRename: none,
      onRemove: none,
      onDisconnect: none,
      connectTargets: () => [],
      onConnectTo: none,
      schema: null,
      onSetSetting: none,
      onRemoveSetting: none,
      onSetValues: none,
      onDetach: none,
      editType: null,
      onEditType: none,
      ...props,
    }),
  );
}

// Anything a person could use to queue a change
const CONTROLS = /<(button|input|select|textarea)\b/;

group("Inspector on a read-only graph (patchbay U60)", () => {
  it("shows a node's facts, settings and ports with no control at all", () => {
    const html = render({ node: NODE });
    expect(html).not.toMatch(CONTROLS);
    for (const text of ["hue", "rasl.conf:3", "@use rainbow", "rate", "$rate", "speed", "color"])
      expect(html).toContain(text);
    expect(html).not.toContain("Rename");
    expect(html).not.toContain("Remove node and its connections");
    expect(html).not.toContain("Connect to");
    expect(html).not.toContain("detach");
  });

  it("shows a connection's ends with no Disconnect", () => {
    const html = render({ edge: EDGE });
    expect(html).not.toMatch(CONTROLS);
    expect(html).toContain("rasl.conf:7");
  });

  it("does not offer adding with nothing selected", () => {
    const html = render({});
    expect(html).toContain("Select a node or a connection to see it.");
    expect(html).not.toContain("Double-click");
  });

  it("still offers the edits while the graph is editable", () => {
    const html = render({ node: NODE, editable: true });
    expect(html).toMatch(CONTROLS);
    expect(html).toContain("Remove node and its connections");
    expect(render({ editable: true })).toContain("Double-click the canvas, or drop a wire on it, to add a node.");
  });
});

group("Inspector settings editor (rasl-e1a.13)", () => {
  it("marks a setting its type requires, and no other", () => {
    const schema = { properties: { rate: {}, depth: {} }, required: ["rate"] };
    const html = render({ node: NODE, editable: true, schema });
    expect(html).toMatch(/rate<span class="required-mark[^"]*">required<\/span>/);
    expect(render({ node: NODE, editable: true, schema: { ...schema, required: [] } })).not.toContain("required-mark");
  });
});
