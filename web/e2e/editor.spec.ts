// The graph editor end to end, against the Rust server: edits made in the page are written to the config file, the
// running graph reloads them and the page shows each step, the show's clock is steered live, and the inspector
// previews an output with the queued changes.
import { readFileSync, writeFileSync } from "node:fs";

import { expect, type Page, test } from "@playwright/test";

import { CONFIG } from "../playwright.config";

const FIXTURE = readFileSync("e2e/fixture.conf", "utf8");
const ROOM = readFileSync("e2e/fixture-room.conf", "utf8");
const ROOM_FILE = "e2e/.run/fixture-room.conf";

/** The ids of the nodes the running graph has now (GraphQL `graph`). */
async function runningNodes(page: Page): Promise<string[]> {
  const response = await page.request.post("/graphql", { data: { query: "{ graph { nodes { id } } }" } });
  const body = (await response.json()) as { data: { graph: { nodes: { id: string }[] } } };
  return body.data.graph.nodes.map((n) => n.id);
}

/**
 * Wait until the page has laid out and fitted the graph it now shows (the canvas's
 * data-layout), and the view has stopped moving.
 */
async function settle(page: Page): Promise<void> {
  await expect(page.locator(".canvas")).toHaveAttribute("data-layout", "ready");
  const viewport = page.locator(".react-flow__viewport");
  let last = "";
  await expect
    .poll(
      async () => {
        const now = (await viewport.getAttribute("style")) ?? "";
        const still = now === last;
        last = now;
        return still;
      },
      { intervals: [300] },
    )
    .toBe(true);
}

/**
 * The fixture's eight cards in the root file (three of them nodes of the graph type Fade), and the open frame of the
 * file it includes (fixture-room.conf).
 */
const OPENED = 10;

async function open(page: Page): Promise<void> {
  await page.goto("/");
  await expect(page.locator(".react-flow__node")).toHaveCount(OPENED);
  await expect(page.getByText("live", { exact: true })).toBeVisible();
  await settle(page);
}

function node(page: Page, id: string) {
  return page.locator(`.react-flow__node[data-id="${id}"]`);
}

/** A node's card: the group its id names, which says a queued change in data-change. */
function card(page: Page, id: string) {
  return node(page, id).getByRole("group", { name: id, exact: true });
}

/** The queued changes' rows (patchbay's ChangeList, a region named "Queued changes"). */
function queued(page: Page) {
  return page.getByRole("region", { name: "Queued changes" }).getByRole("listitem");
}

/** The add-node palette's option for a node type, by its label (its name). */
function typeOption(page: Page, label: string) {
  return page.getByRole("option").filter({ has: page.getByText(label, { exact: true }) });
}

async function save(page: Page): Promise<void> {
  await expect(page.getByRole("button", { name: "Save" })).toBeEnabled();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("status").filter({ hasText: "Saved rasl.conf" })).toBeVisible();
}

/**
 * Watch the page's Mod+S presses and its applyEdits requests: `prevented` holds, per press, whether the page kept the
 * browser's own "Save page" away (read once the press has been handled), `applies` how many saves were sent.
 */
async function watchSaves(page: Page): Promise<{ prevented: () => Promise<boolean[]>; applies: () => number }> {
  let applies = 0;
  page.on("request", (request) => {
    if (request.url().endsWith("/graphql") && (request.postData() ?? "").includes("applyEdits")) applies += 1;
  });
  await page.evaluate(() => {
    const pressed: boolean[] = [];
    (window as unknown as { savePresses: boolean[] }).savePresses = pressed;
    window.addEventListener("keydown", (event) => {
      if (event.key.toLowerCase() === "s" && (event.ctrlKey || event.metaKey))
        window.setTimeout(() => pressed.push(event.defaultPrevented));
    });
  });
  return {
    prevented: () => page.evaluate(() => [...(window as unknown as { savePresses: boolean[] }).savePresses]),
    applies: () => applies,
  };
}

test.beforeEach(async ({ page }) => {
  // The included file too: its nodes are drawn, since its frame opens expanded
  if (readFileSync(CONFIG, "utf8") !== FIXTURE || readFileSync(ROOM_FILE, "utf8") !== ROOM) {
    writeFileSync(ROOM_FILE, ROOM);
    writeFileSync(CONFIG, FIXTURE);
    // The watcher reloads the restored file before the next test looks at the graph
    await expect
      .poll(async () => (await runningNodes(page)).sort(), { timeout: 10_000 })
      .toEqual([
        "console",
        "fade_a/level",
        "fade_a/smooth",
        "fade_b/level",
        "fade_b/smooth",
        "fade_c/level",
        "fade_c/smooth",
        "hsl",
        "hue",
        "probe",
        "rgb",
        "shelf",
      ]);
  }
});

test("a node added and wired in the page is saved to the file and runs", async ({ page }) => {
  await open(page);
  await page.getByRole("button", { name: /Add node/ }).click();
  const palette = page.getByRole("dialog", { name: "Add a node" });
  await palette.getByRole("combobox", { name: "Add a node" }).fill("console");
  const option = typeOption(page, "ConsoleSink");
  // The Rust server's node types carry no summary yet (docs/architecture.md, App), so the row is the type's name alone
  await expect(option).toBeVisible();
  await option.click();
  await expect(palette).toHaveCount(0);
  const dialog = page.getByRole("dialog");
  await expect(dialog).toHaveAccessibleName("New ConsoleSink");
  await dialog.getByLabel("fps", { exact: true }).fill("1");
  await expect(dialog.getByRole("status")).toContainText("in: dmx");
  await dialog.getByRole("button", { name: "Queue" }).click();
  await expect(dialog).toHaveCount(0);
  await settle(page);

  await node(page, "rgb")
    .locator(".react-flow__handle.source")
    .dragTo(node(page, "console_sink_1").locator(".react-flow__handle.target"));
  await expect(queued(page)).toHaveCount(2);
  // The queued connection is drawn as patchbay's Wire in the added tone, dashed until saved
  const wire = page.getByRole("group", { name: "Edge from rgb to console_sink_1" }).locator("[data-tone]");
  await expect(wire).toHaveAttribute("data-tone", "added");
  await expect(wire).toHaveAttribute("data-dashed", "");
  const diff = page.getByRole("region", { name: "What Save writes" });
  await expect(diff.getByRole("button", { name: "rasl.conf" })).toHaveAttribute("aria-expanded", "true");
  await expect(diff).toContainText("+    node ConsoleSink console_sink_1 {");
  // A file's section folds from its heading, and opens again
  await diff.getByRole("button", { name: "rasl.conf" }).click();
  await expect(diff.getByText("+    node ConsoleSink console_sink_1 {")).toBeHidden();
  await diff.getByRole("button", { name: "rasl.conf" }).click();
  await expect(diff.getByText("+    node ConsoleSink console_sink_1 {")).toBeVisible();
  await expect(card(page, "console_sink_1")).toHaveAttribute("data-change", "added");

  await save(page);
  const text = readFileSync(CONFIG, "utf8");
  expect(text).toContain("    node ConsoleSink console_sink_1 {\n        fps 1;\n        connect rgb;\n    }");
  expect(text).toContain("# a slow rainbow");
  await expect.poll(() => runningNodes(page)).toContain("console_sink_1");
});

test("a type found by another name is one row that says so, and picking it adds the type by its name", async ({
  page,
}) => {
  await open(page);
  await page.keyboard.press("a");
  const palette = page.getByRole("dialog", { name: "Add a node" });
  const search = palette.getByRole("combobox", { name: "Add a node" });
  // With no query each type is listed once, its other names not as rows of their own
  await expect(palette.getByRole("group")).toHaveCount(1);
  await expect(typeOption(page, "ConsoleSink")).toHaveCount(1);
  await expect(palette.getByText("ConsoleSinkNode")).toHaveCount(0);
  await expect(palette.getByText(/^also:/)).toHaveCount(0);

  // Searched by its alias, the type's own row is found, its alias on a quieter line
  await search.fill("ConsoleSinkNode");
  const option = typeOption(page, "ConsoleSink");
  await expect(page.getByRole("option")).toHaveCount(1);
  await expect(option).toHaveAccessibleName(/^ConsoleSink\s*also: ConsoleSinkNode/);
  await expect(option.getByText("also: ConsoleSinkNode")).toBeVisible();
  await expect(option.locator("mark").first()).toBeVisible();
  // A row found by its name says no "also:"
  await search.fill("console");
  await expect(option).toBeVisible();
  await expect(option).not.toContainText("also:");

  await search.fill("ConsoleSinkNode");
  await option.click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toHaveAccessibleName("New ConsoleSink");
  await dialog.getByLabel("fps", { exact: true }).fill("1");
  await dialog.getByRole("button", { name: "Queue" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByRole("region", { name: "What Save writes" })).toContainText(
    "+    node ConsoleSink console_sink_1 {",
  );
  await save(page);
  const text = readFileSync(CONFIG, "utf8");
  expect(text).toContain("    node ConsoleSink console_sink_1 {\n        fps 1;\n    }");
  expect(text).not.toContain("ConsoleSinkNode");
  await expect.poll(() => runningNodes(page)).toContain("console_sink_1");
});

test("while a wire is dragged, ports that cannot take it are marked", async ({ page }) => {
  await open(page);
  const handle = node(page, "rgb").locator(".react-flow__handle.source");
  const box = await handle.boundingBox();
  if (!box) throw new Error("no handle");
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.down();
  await page.mouse.move(box.x + 120, box.y + 80, { steps: 5 });
  // rgb emits a color: the sink's dmx input takes it; rgb's own input is marked as not a
  // place to drop it
  await expect(node(page, "console").locator('.react-flow__handle[data-hint="ok"]')).toHaveCount(1);
  await expect(node(page, "rgb").locator('.react-flow__handle[data-hint="no"]')).toHaveCount(1);
  // Over the refusing port, the canvas's status line says why; dropped there, it keeps saying why once the drag has
  // ended, and nothing is queued
  const own = await node(page, "rgb").locator(".react-flow__handle.target").boundingBox();
  if (!own) throw new Error("no handle");
  await page.mouse.move(own.x + own.width / 2, own.y + own.height / 2, { steps: 5 });
  const status = page.getByRole("status").filter({ hasText: "wired to itself" });
  await expect(status).toHaveText("A node is not wired to itself");
  await page.mouse.up();
  await expect(page.locator(".react-flow__handle[data-hint]")).toHaveCount(0);
  await expect(status).toHaveText("A node is not wired to itself");
  await expect(queued(page)).toHaveCount(0);
});

test("a port is wired from the keyboard by its Connect to choice in the inspector", async ({ page }) => {
  await open(page);
  await page.getByRole("button", { name: /Add node/ }).click();
  await page.getByRole("dialog", { name: "Add a node" }).getByRole("combobox", { name: "Add a node" }).fill("console");
  await typeOption(page, "ConsoleSink").click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("fps", { exact: true }).fill("1");
  await dialog.getByRole("button", { name: "Queue" }).click();
  await settle(page);

  // The new node is selected: its input lists the outputs that take it, by the canvas's own rule, and no input
  const choice = page.getByRole("combobox", { name: "Connect input dmx to" });
  const handle = await node(page, "rgb").locator(".react-flow__handle.source").getAttribute("data-handleid");
  const output = `rgb.${(handle ?? "").replace(/^out:/, "")}`;
  await expect(choice.getByRole("option", { name: output, exact: true })).toHaveCount(1);
  await expect(choice.getByRole("option", { name: "console.dmx", exact: true })).toHaveCount(0);
  await choice.selectOption({ label: output });
  await expect(queued(page)).toHaveCount(2);
  await expect(queued(page).nth(1)).toContainText(`rgb → console_sink_1`);
  await expect(choice).toHaveValue("");
  const wire = page.getByRole("group", { name: "Edge from rgb to console_sink_1" }).locator("[data-tone]");
  await expect(wire).toHaveAttribute("data-tone", "added");
  await expect(wire).toHaveAttribute("data-dashed", "");
});

/**
 * Press a port's handle and move off it, then say whether a wire drag began: its line is drawn, or the ports are
 * marked for it (React Flow draws no line while the graph is not connectable, but a drag that began still marks
 * them). The pointer goes back before it is let go, so a press that pans the view instead leaves it where it was.
 */
async function dragsWire(page: Page, handle: ReturnType<Page["locator"]>): Promise<boolean> {
  const box = await handle.boundingBox();
  if (!box) throw new Error("no handle");
  const from = { x: box.x + box.width / 2, y: box.y + box.height / 2 };
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  await page.mouse.move(from.x + 60, from.y + 40, { steps: 6 });
  const drawn =
    (await page.locator(".react-flow__connectionline").count()) > 0 ||
    (await page.locator(".react-flow__handle[data-hint]").count()) > 0;
  await page.mouse.move(from.x, from.y, { steps: 6 });
  await page.mouse.up();
  return drawn;
}

test("ports on a node queued for removal, and every port of a read-only graph, start no wire", async ({ page }) => {
  await open(page);
  const palette = page.getByRole("dialog", { name: "Add a node" });
  // A port of a node that stays starts a wire (dropped on empty canvas from an input, it adds nothing)
  expect(await dragsWire(page, node(page, "console").locator(".react-flow__handle.target"))).toBe(true);
  await expect(palette).toHaveCount(0);

  await node(page, "console").click();
  await page.keyboard.press("Delete");
  await expect(card(page, "console")).toHaveAttribute("data-change", "removed");
  expect(await dragsWire(page, node(page, "console").locator(".react-flow__handle.target"))).toBe(false);
  await expect(palette).toHaveCount(0);
  await expect(queued(page)).toHaveCount(1);

  // A graph the server cannot save (editable false) starts no wire from any port
  await page.route("**/graphql", async (route) => {
    const body = route.request().postData() ?? "";
    if (!body.includes("configGraph")) return route.continue();
    const response = await route.fetch();
    const json = (await response.json()) as { data: { configGraph: { editable: boolean } | null } };
    if (json.data.configGraph) json.data.configGraph.editable = false;
    return route.fulfill({ response, json });
  });
  await open(page);
  await expect(page.getByRole("button", { name: /^Add node/ })).toHaveCount(0);
  // The cards' 18 ports (the Waveform's inputs phase, speed and cycle) and the frame's one node's port: a frame has no
  // ports of its own while open
  const handles = page.locator(".react-flow__handle");
  await expect(handles).toHaveCount(19);
  for (let i = 0; i < 19; i++) expect(await dragsWire(page, handles.nth(i)), `port ${i}`).toBe(false);
  await expect(palette).toHaveCount(0);
});

test("a connection the graph refuses names its ports and cannot be saved", async ({ page }) => {
  await open(page);
  await node(page, "hue")
    .locator(".react-flow__handle.source")
    .dragTo(node(page, "console").locator(".react-flow__handle.target"));
  await expect(page.locator('[data-outcome="error"]')).toContainText("Overlapping connections into console.dmx");
  // The two ports it names carry a warning mark with its words: hue's output and console's input
  const problem = /Overlapping connections into console\.dmx/;
  await expect(page.locator(".react-flow__node").getByText(problem)).toHaveCount(2);
  await expect(node(page, "hue").getByText(problem)).toHaveCount(1);
  await expect(node(page, "console").getByText(problem)).toHaveCount(1);
  await expect(page.getByRole("button", { name: "Save" })).toBeDisabled();
  // Mod+S saves nothing either, as the disabled button does not
  const saves = await watchSaves(page);
  await page.keyboard.press("ControlOrMeta+s");
  await expect.poll(saves.prevented).toEqual([true]);
  expect(saves.applies()).toBe(0);
  expect(readFileSync(CONFIG, "utf8")).toBe(FIXTURE);
});

test("a setting that reads a $variable is changed at its definition or only on its line", async ({ page }) => {
  await open(page);
  await node(page, "hue").click();
  const fps = page.getByRole("group", { name: "fps", exact: true });
  await expect(fps).toContainText("$rate (2 uses)");
  await fps.getByLabel("fps", { exact: true }).fill("4");
  await fps.getByRole("button", { name: "Set" }).click();
  await save(page);
  let text = readFileSync(CONFIG, "utf8");
  expect(text).toContain("@set $rate 4;");
  expect(text.match(/fps \$rate;/g)).toHaveLength(2);

  await node(page, "console").click();
  const line = page.getByRole("group", { name: "fps", exact: true });
  await line.getByLabel("only here").check();
  await line.getByLabel("fps", { exact: true }).fill("1");
  await line.getByRole("button", { name: "Set" }).click();
  await save(page);
  text = readFileSync(CONFIG, "utf8");
  expect(text).toContain("@set $rate 4;");
  expect(text.match(/fps \$rate;/g)).toHaveLength(1);
});

test("a node made by @use takes its argument, and detaches into its own lines", async ({ page }) => {
  await open(page);
  await node(page, "probe").click();
  await expect(page.getByRole("note")).toContainText("@use tap");
  const fps = page.getByRole("group", { name: "fps", exact: true });
  await expect(fps).toContainText("@use argument $fps");
  await fps.getByLabel("fps", { exact: true }).fill("3");
  await fps.getByRole("button", { name: "Set" }).click();
  await save(page);
  expect(readFileSync(CONFIG, "utf8")).toContain("    @use tap probe 3;");

  await node(page, "probe").click();
  await page.getByRole("button", { name: "Detach" }).click();
  await save(page);
  const text = readFileSync(CONFIG, "utf8");
  expect(text).not.toContain("@use tap probe");
  expect(text).toContain(
    "    node ConsoleSink probe {\n        fps 3;\n        max_channels 3;\n        connect rgb;\n    }",
  );
});

test("the queue keeps the net change: a rename back drops the rename, and each row can be dropped", async ({
  page,
}) => {
  await open(page);
  await node(page, "console").click();
  const id = page.getByLabel("id", { exact: true });
  await id.fill("console2");
  await page.getByRole("button", { name: "Rename" }).click();
  await expect(queued(page)).toHaveCount(1);
  await expect(queued(page).first()).toContainText("renamed");
  await expect(queued(page).first()).toContainText("console → console2");
  await expect(card(page, "console2")).toHaveAttribute("data-change", "renamed");
  // Renamed back to the name the file gives it, the node has no change left
  await node(page, "console2").click();
  await id.fill("console");
  await page.getByRole("button", { name: "Rename" }).click();
  await expect(queued(page)).toHaveCount(0);
  await expect(page.getByRole("region", { name: "Queued changes" }).getByRole("status")).toHaveText(
    "No changes queued",
  );
  await expect(card(page, "console")).not.toHaveAttribute("data-change");

  await node(page, "console").click();
  await page.keyboard.press("Delete");
  await expect(queued(page)).toHaveCount(1);
  await expect(queued(page).first()).toContainText("removed");
  await queued(page).first().getByRole("button", { name: "Drop" }).click();
  await expect(queued(page)).toHaveCount(0);
  await expect(card(page, "console")).not.toHaveAttribute("data-change");
});

test("removing a node removes its connections, and the running graph drops it", async ({ page }) => {
  await open(page);
  await node(page, "console").click();
  await page.keyboard.press("Delete");
  await expect(card(page, "console")).toHaveAttribute("data-change", "removed");
  await save(page);
  expect(readFileSync(CONFIG, "utf8")).not.toContain("node ConsoleSink console");
  await expect.poll(() => runningNodes(page)).not.toContain("console");
});

test("the side panel is resized from its splitter, hidden from the top bar, and both are kept", async ({ page }) => {
  await open(page);
  const side = page.getByRole("complementary", { name: "Side panel" });
  const before = (await side.boundingBox())?.width ?? 0;
  const splitter = page.getByRole("separator", { name: "Resize the side panel" });
  await splitter.focus();
  // On the panel's left edge, the left arrow widens it
  await page.keyboard.press("ArrowLeft");
  await page.keyboard.press("ArrowLeft");
  await expect.poll(async () => (await side.boundingBox())?.width ?? 0).toBeGreaterThan(before + 20);
  await page.keyboard.press("Home");
  await expect(splitter).toHaveAttribute("aria-valuenow", "280");
  // Its width is kept across a reload
  await page.reload();
  await expect(splitter).toHaveAttribute("aria-valuenow", "280");

  // The top bar's button hides it, which is kept too; a selection shows it again
  const toggle = page.getByRole("button", { name: "Side panel" });
  await expect(toggle).toHaveAttribute("aria-expanded", "true");
  await toggle.click();
  await expect(side).toHaveCount(0);
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  await page.reload();
  await expect(page.locator(".react-flow__node")).toHaveCount(OPENED);
  await expect(side).toHaveCount(0);
  await node(page, "console").click();
  await expect(side.getByRole("heading", { name: "ConsoleSink" })).toBeVisible();
  await expect(splitter).toHaveAttribute("aria-valuenow", "280");
});

test("a double-click on empty canvas, or a wire dropped there, opens the palette at that point", async ({ page }) => {
  await open(page);
  const pane = await page.locator(".react-flow__pane").boundingBox();
  if (!pane) throw new Error("no pane");
  // Near the canvas's top-left corner: inside the fit's padding, so empty canvas
  const at = { x: pane.x + 30, y: pane.y + 30 };
  const palette = page.getByRole("dialog", { name: "Add a node" });
  await page.mouse.dblclick(at.x, at.y);
  await expect(palette).toBeVisible();
  const placed = await palette.boundingBox();
  expect(placed && [Math.round(placed.x), Math.round(placed.y)]).toEqual([Math.round(at.x), Math.round(at.y)]);
  await page.keyboard.press("Escape");
  await expect(palette).toHaveCount(0);

  // A wire from rgb's output dropped there: the new node is fed by it
  const handle = await node(page, "rgb").locator(".react-flow__handle.source").boundingBox();
  if (!handle) throw new Error("no handle");
  await page.mouse.move(handle.x + handle.width / 2, handle.y + handle.height / 2);
  await page.mouse.down();
  await page.mouse.move(at.x, at.y, { steps: 8 });
  await page.mouse.up();
  await expect(palette).toBeVisible();
  const dropped = await palette.boundingBox();
  expect(dropped && [Math.round(dropped.x), Math.round(dropped.y)]).toEqual([Math.round(at.x), Math.round(at.y)]);
  await palette.getByRole("combobox", { name: "Add a node" }).fill("console");
  await typeOption(page, "ConsoleSink").click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toHaveAccessibleName(/^New ConsoleSink fed by rgb\./);
  await dialog.getByLabel("fps", { exact: true }).fill("1");
  await dialog.getByRole("button", { name: "Queue" }).click();
  await expect(queued(page)).toHaveCount(2);
  await settle(page);
  await expect(card(page, "console_sink_1")).toHaveAttribute("data-change", "added");
  // The canvas's tools are patchbay's: once the view is panned away, their fit tool brings the whole graph back
  const tools = page.getByRole("toolbar", { name: "Canvas" });
  const fit = tools.getByRole("button", { name: "Fit the view" });
  const viewport = page.locator(".react-flow__viewport");
  await fit.click();
  await settle(page);
  const fitted = await viewport.getAttribute("style");
  await page.mouse.move(at.x, at.y);
  await page.mouse.down();
  await page.mouse.move(at.x + 150, at.y + 100, { steps: 8 });
  await page.mouse.up();
  await settle(page);
  expect(await viewport.getAttribute("style")).not.toBe(fitted);
  await fit.click();
  await settle(page);
  expect(await viewport.getAttribute("style")).toBe(fitted);
});

test("a zoom from the canvas tools stops the view following, until the fit tool", async ({ page }) => {
  await open(page);
  const viewport = page.locator(".react-flow__viewport");
  const tools = page.getByRole("toolbar", { name: "Canvas" });
  await tools.getByRole("button", { name: "Zoom out" }).click();
  await settle(page);
  const zoomed = await viewport.getAttribute("style");
  await page.getByRole("button", { name: /Add node/ }).click();
  await page.getByRole("dialog", { name: "Add a node" }).getByRole("combobox", { name: "Add a node" }).fill("console");
  await typeOption(page, "ConsoleSink").click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("fps", { exact: true }).fill("1");
  await dialog.getByRole("button", { name: "Queue" }).click();
  await expect(card(page, "console_sink_1")).toHaveAttribute("data-change", "added");
  await settle(page);
  // The new layout was not fitted: the view stays where the zoom left it
  expect(await viewport.getAttribute("style")).toBe(zoomed);
  await tools.getByRole("button", { name: "Fit the view" }).click();
  await settle(page);
  expect(await viewport.getAttribute("style")).not.toBe(zoomed);
});

test("an empty graph says so on the canvas, with the add gestures only while it can be edited", async ({ page }) => {
  let editable = true;
  await page.route("**/graphql", async (route) => {
    const body = route.request().postData() ?? "";
    if (!body.includes("configGraph")) return route.continue();
    const response = await route.fetch();
    const json = (await response.json()) as {
      data: { configGraph: { editable: boolean; nodes: unknown[]; edges: unknown[] } | null };
    };
    if (json.data.configGraph) Object.assign(json.data.configGraph, { nodes: [], edges: [], editable });
    return route.fulfill({ response, json });
  });
  await page.goto("/");
  const hint = page.getByText("The config has no nodes yet.");
  await expect(hint).toBeVisible();
  await expect(page.getByText(/^Double-click to add a node, or press /)).toBeVisible();
  await expect(page.locator(".react-flow__node")).toHaveCount(0);

  editable = false;
  await page.reload();
  await expect(hint).toBeVisible();
  await expect(page.getByText(/^Double-click to add a node/)).toHaveCount(0);
  // A configGraph request still on its way must not outlive this test and fail the next one
  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("a click on empty canvas keeps the view following: the next layout is fitted", async ({ page }) => {
  await open(page);
  const viewport = page.locator(".react-flow__viewport");
  const before = await viewport.getAttribute("style");
  // A click that deselects does not move the view, so the view still follows the layout
  await page.locator(".react-flow__pane").click({ position: { x: 10, y: 10 } });
  // A new layout whose bounds differ: expanding a node in place grows it into a box around its inner nodes (a node
  // added with no wires can land inside the old bounds, where the fitted view is the same)
  await card(page, "fade_b").getByRole("button", { name: "Expand fade_b" }).click();
  await expect(card(page, "fade_b/smooth")).toBeVisible();
  await settle(page);
  // The new layout was fitted: the view moved, and the fit tool leaves it where it is
  const followed = await viewport.getAttribute("style");
  expect(followed).not.toBe(before);
  await page.getByRole("toolbar", { name: "Canvas" }).getByRole("button", { name: "Fit the view" }).click();
  await settle(page);
  expect(await viewport.getAttribute("style")).toBe(followed);
});

test("adding a node: the palette and the dialog close on Escape and give focus back", async ({ page }) => {
  await open(page);
  const opener = page.getByRole("button", { name: /Add node/ });
  await opener.click();
  const palette = page.getByRole("dialog", { name: "Add a node" });
  const search = palette.getByRole("combobox", { name: "Add a node" });
  await expect(search).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(palette).toHaveCount(0);
  await expect(opener).toBeFocused();

  // A type is found by another name it is registered under; Enter picks the first match
  await opener.click();
  await search.fill("consolesinknode");
  await expect(page.getByRole("option")).toHaveCount(1);
  await expect(typeOption(page, "ConsoleSink")).toContainText("also: ConsoleSinkNode");
  await page.keyboard.press("Enter");
  const dialog = page.getByRole("dialog");
  await expect(dialog).toHaveAccessibleName("New ConsoleSink");
  await dialog.getByRole("button", { name: "Back" }).click();
  await expect(search).toBeFocused();
  await expect(search).toHaveValue("");
  await search.fill("console");
  await typeOption(page, "ConsoleSink").click();
  await expect(dialog).toHaveAccessibleName("New ConsoleSink");
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(opener).toBeFocused();

  await opener.click();
  await typeOption(page, "ConsoleSink").click();
  await dialog.getByRole("button", { name: "Close" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(opener).toBeFocused();
  await expect(queued(page)).toHaveCount(0);
});

test("the editor's keys: Mod+Z drops the last change, a text field keeps Delete and the single keys", async ({
  page,
}) => {
  await open(page);
  // Delete in the rename field edits the text; the node stays
  await node(page, "console").click();
  const rename = page.getByLabel("id", { exact: true });
  await rename.focus();
  await page.keyboard.press("Delete");
  await expect(queued(page)).toHaveCount(0);
  // A, F and ? type into the field: no palette, no sheet; Mod+K still opens the palette there
  await rename.fill("");
  await page.keyboard.type("af?");
  await expect(rename).toHaveValue("af?");
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await page.keyboard.press("ControlOrMeta+k");
  await expect(page.getByRole("dialog", { name: "Commands" })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).toHaveCount(0);

  await node(page, "console").click();
  await page.keyboard.press("Delete");
  await expect(queued(page)).toHaveCount(1);
  await page.keyboard.press("ControlOrMeta+z");
  await expect(queued(page)).toHaveCount(0);
});

test("Mod+K opens the whole palette, adding a node its first group, and its commands run", async ({ page }) => {
  await open(page);
  await page.keyboard.press("ControlOrMeta+k");
  const palette = page.getByRole("dialog", { name: "Commands" });
  const search = palette.getByRole("combobox", { name: "Commands" });
  await expect(search).toBeFocused();
  const groups = palette.getByRole("group");
  await expect(groups.first()).toHaveAccessibleName("Add a node");
  await expect(groups).toHaveText([/^Add a node/, /^Changes/, /^View/, /^Help/]);
  // With nothing queued, the changes cannot act: listed, but disabled
  const option = (name: string) => palette.getByRole("option", { name: new RegExp(`^${name}`) });
  await expect(option("Save the changes")).toHaveAttribute("aria-disabled", "true");
  await expect(option("Fit the view")).toHaveAttribute("aria-keyshortcuts", /F/);

  // A type picked there goes on to the add-node dialog, and Back returns to the whole palette
  await search.fill("console");
  await expect(groups.first()).toHaveAccessibleName("Add a node");
  await typeOption(page, "ConsoleSink").click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toHaveAccessibleName("New ConsoleSink");
  await dialog.getByRole("button", { name: "Back" }).click();
  await expect(search).toBeFocused();
  await typeOption(page, "ConsoleSink").click();
  await dialog.getByLabel("fps", { exact: true }).fill("1");
  await dialog.getByRole("button", { name: "Queue" }).click();
  await expect(queued(page)).toHaveCount(1);

  // Now the queue can be discarded from the palette
  await page.keyboard.press("ControlOrMeta+k");
  await expect(option("Discard the changes")).not.toHaveAttribute("aria-disabled", "true");
  await search.fill("discard");
  await page.keyboard.press("Enter");
  await expect(palette).toHaveCount(0);
  await expect(queued(page)).toHaveCount(0);

  // The side panel and the theme are there too
  const side = page.getByRole("button", { name: "Side panel", exact: true });
  await expect(side).toHaveAttribute("aria-expanded", "true");
  await page.keyboard.press("ControlOrMeta+k");
  await option("Hide the side panel").click();
  await expect(side).toHaveAttribute("aria-expanded", "false");
  await page.keyboard.press("ControlOrMeta+k");
  await option("Dark theme").click();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await page.keyboard.press("ControlOrMeta+k");
  await option("Keyboard shortcuts").click();
  await expect(page.getByRole("dialog", { name: "Keyboard shortcuts" })).toBeVisible();
});

test("Mod+S saves the queued changes as Save does, in a text field too, and never opens the browser's Save page", async ({
  page,
}) => {
  await open(page);
  const saves = await watchSaves(page);
  // With nothing queued it does nothing, but the browser's "Save page" stays away
  await page.keyboard.press("ControlOrMeta+s");
  await expect.poll(saves.prevented).toEqual([true]);
  // ...also while the palette is open, where it saves nothing
  await page.keyboard.press("ControlOrMeta+k");
  await expect(page.getByRole("dialog", { name: "Commands" })).toBeVisible();
  await page.keyboard.press("ControlOrMeta+s");
  await expect.poll(saves.prevented).toEqual([true, true]);
  await page.keyboard.press("Escape");
  expect(saves.applies()).toBe(0);
  expect(readFileSync(CONFIG, "utf8")).toBe(FIXTURE);

  // A queued change is checked and saved, as the Save button does
  await node(page, "console").click();
  await page.keyboard.press("Delete");
  await expect(card(page, "console")).toHaveAttribute("data-change", "removed");
  await page.keyboard.press("ControlOrMeta+s");
  await expect(page.getByRole("status").filter({ hasText: "Saved rasl.conf" })).toBeVisible();
  expect(readFileSync(CONFIG, "utf8")).not.toContain("node ConsoleSink console");
  expect(saves.applies()).toBe(1);
  await expect.poll(() => runningNodes(page)).not.toContain("console");

  // It is a chord, so it acts while a text field has the focus too
  await settle(page);
  await node(page, "probe").click();
  await page.getByRole("button", { name: "Detach" }).click();
  await expect(queued(page)).toHaveCount(1);
  await node(page, "hue").click();
  await page.getByLabel("id", { exact: true }).focus();
  await page.keyboard.press("ControlOrMeta+s");
  await expect(page.getByRole("status").filter({ hasText: "Saved rasl.conf" })).toBeVisible();
  await expect(queued(page)).toHaveCount(0);
  expect(readFileSync(CONFIG, "utf8")).not.toContain("@use tap probe 1;");
  expect(saves.applies()).toBe(2);
  expect(await saves.prevented()).toEqual([true, true, true, true]);
});

test("the top bar's Commands button opens the whole palette", async ({ page }) => {
  await open(page);
  const button = page.getByRole("banner").getByRole("button", { name: "Commands", exact: true });
  await expect(button).toHaveAttribute("aria-keyshortcuts", /^(Control|Meta)\+K$/);
  await button.click();
  const palette = page.getByRole("dialog", { name: "Commands" });
  await expect(palette.getByRole("combobox", { name: "Commands" })).toBeFocused();
  await expect(palette.getByRole("group")).toHaveText([/^Add a node/, /^Changes/, /^View/, /^Help/]);
  await page.keyboard.press("Escape");
  await expect(palette).toHaveCount(0);
  await expect(button).toBeFocused();
});

test("A opens adding, F fits the view, and ? lists the keys", async ({ page }) => {
  await open(page);
  await page.keyboard.press("a");
  const adding = page.getByRole("dialog", { name: "Add a node" });
  await expect(adding.getByRole("combobox", { name: "Add a node" })).toBeFocused();
  await expect(adding.getByRole("group").first()).toHaveAccessibleName("Node types");
  await page.keyboard.press("Escape");
  await expect(adding).toHaveCount(0);

  // F fits the view as the fit tool does, and the view follows again
  const viewport = page.locator(".react-flow__viewport");
  const fitted = await viewport.getAttribute("style");
  const tools = page.getByRole("toolbar", { name: "Canvas" });
  await expect(tools.getByRole("button", { name: "Fit the view" })).toHaveAttribute("aria-keyshortcuts", "F");
  await tools.getByRole("button", { name: "Zoom out" }).click();
  await settle(page);
  expect(await viewport.getAttribute("style")).not.toBe(fitted);
  await page.locator(".react-flow__pane").click({ position: { x: 10, y: 10 } });
  await page.keyboard.press("f");
  await settle(page);
  expect(await viewport.getAttribute("style")).toBe(fitted);

  await page.keyboard.press("?");
  const sheet = page.getByRole("dialog", { name: "Keyboard shortcuts" });
  await expect(sheet).toBeVisible();
  for (const label of [
    "Open the command palette",
    "Show the keyboard shortcuts",
    "Add a node",
    "Remove the selection",
    "Drop the last change",
    "Save the changes",
    "Fit the view",
  ])
    await expect(sheet.getByRole("term").filter({ hasText: label })).toHaveCount(1);
  await page.keyboard.press("Escape");
  await expect(sheet).toHaveCount(0);
});

test("a read-only graph says so in a banner, its inspector offers no edit, A, Delete, Mod+Z and Mod+S change nothing, and the palette and the sheet offer no adding or changes", async ({
  page,
}) => {
  await page.route("**/graphql", async (route) => {
    const body = route.request().postData() ?? "";
    if (!body.includes("configGraph")) return route.continue();
    const response = await route.fetch();
    const json = (await response.json()) as { data: { configGraph: { editable: boolean } | null } };
    if (json.data.configGraph) json.data.configGraph.editable = false;
    return route.fulfill({ response, json });
  });
  await open(page);
  // A quiet banner over the canvas says why the graph is read-only and where it is written (patchbay U60)
  // (its words as read: the status region the banner gives a quiet tone)
  const banner = page
    .locator(".banners")
    .getByRole("status")
    .filter({ hasText: /^Read-only/ });
  await expect(banner).toHaveText(
    /^Read-only: rasl cannot save changes made here\. The graph is written in .+\.conf; change it there\.$/,
  );
  // With nothing selected the inspector offers no adding
  const inspector = page.getByRole("complementary", { name: "Side panel" }).locator(".inspector");
  await expect(inspector).toHaveText("Select a node or a connection to see it.");
  // A selected node's facts, settings and ports are shown, and nothing that would queue a change
  const controls = inspector.locator("button, input, select, textarea");
  for (const [id, facts] of [
    ["console", ["console", "fps", "$rate", "max_channels", "6"]],
    ["probe", ["@use tap", "fps"]],
  ] as const) {
    await node(page, id).click();
    for (const fact of facts) await expect(inspector).toContainText(fact);
    await expect(controls).toHaveCount(0);
    for (const word of ["Rename", "Set", "Remove node and its connections", "Connect to", "Detach", "Double-click"])
      await expect(inspector.getByText(word, { exact: true })).toHaveCount(0);
  }
  await page.locator(".react-flow__pane").click({ position: { x: 10, y: 10 } });
  await expect(inspector).toHaveText("Select a node or a connection to see it.");
  await page.keyboard.press("a");
  await page.keyboard.press("ControlOrMeta+k");
  const palette = page.getByRole("dialog", { name: "Commands" });
  await expect(palette).toBeVisible();
  await expect(page.getByRole("dialog", { name: "Add a node" })).toHaveCount(0);
  await expect(palette.getByRole("group")).toHaveText([/^View/, /^Help/]);
  await page.keyboard.press("Escape");
  await page.keyboard.press("?");
  const sheet = page.getByRole("dialog", { name: "Keyboard shortcuts" });
  await expect(sheet.getByRole("term")).toHaveText([
    "Open the command palette",
    "Show the keyboard shortcuts",
    "Fit the view",
  ]);
  await page.keyboard.press("Escape");
  await expect(sheet).toHaveCount(0);
  // Delete and Mod+Z queue nothing on a graph that cannot be saved
  await node(page, "console").click();
  // Each key is checked after a later key the editor surely handles: once its palette is up, the key before it
  // has been handled
  await page.keyboard.press("Delete");
  await page.keyboard.press("ControlOrMeta+k");
  await expect(palette).toBeVisible();
  await expect(card(page, "console")).not.toHaveAttribute("data-change");
  await page.keyboard.press("Escape");
  await page.keyboard.press("ControlOrMeta+z");
  await page.keyboard.press("ControlOrMeta+k");
  await expect(palette).toBeVisible();
  await expect(card(page, "console")).not.toHaveAttribute("data-change");
  await page.keyboard.press("Escape");
  // Mod+S sends no save, and still keeps the browser's "Save page" away; the Commands button opens what Mod+K does
  const saves = await watchSaves(page);
  await page.keyboard.press("ControlOrMeta+s");
  await expect.poll(saves.prevented).toEqual([true]);
  expect(saves.applies()).toBe(0);
  await page.getByRole("button", { name: "Commands", exact: true }).click();
  await expect(palette.getByRole("group")).toHaveText([/^View/, /^Help/]);
});

test("the theme switch cycles system, light and dark, and the choice is kept across a reload", async ({ page }) => {
  await open(page);
  const html = page.locator("html");
  const theme = page.getByRole("button", { name: /^Theme:/ });
  await expect(theme).toHaveAccessibleName("Theme: system");
  await expect(html).not.toHaveAttribute("data-theme");
  await theme.click();
  await expect(theme).toHaveAccessibleName("Theme: light");
  await expect(html).toHaveAttribute("data-theme", "light");
  await theme.click();
  await expect(theme).toHaveAccessibleName("Theme: dark");
  await expect(html).toHaveAttribute("data-theme", "dark");

  await page.reload();
  await expect(html).toHaveAttribute("data-theme", "dark");
  await expect(theme).toHaveAccessibleName("Theme: dark");
  await theme.click();
  await expect(html).not.toHaveAttribute("data-theme");
});

test("in a narrow window the side panel is a sheet that a selection opens, from the bottom on a phone", async ({
  page,
}) => {
  await page.setViewportSize({ width: 700, height: 800 });
  await open(page);
  await expect(page.getByRole("complementary", { name: "Side panel" })).toHaveCount(0);
  // The sheet is named by its title, the selection's (the node's type), or "Side panel" with nothing selected
  const sheet = page.getByRole("dialog", { name: "ConsoleSink" });
  await expect(page.getByRole("dialog")).toHaveCount(0);

  await node(page, "console").click();
  await expect(sheet).toBeVisible();
  await expect(sheet).toHaveAttribute("data-side", "end");
  // One header row: the title beside the Close button, and no other heading at its level
  await expect(sheet.getByRole("heading", { level: 2 })).toHaveText(["ConsoleSink"]);
  await expect(sheet.getByRole("heading", { name: "ConsoleSink" })).toBeVisible();
  await sheet.getByRole("button", { name: "Close" }).click();
  await expect(sheet).toHaveCount(0);

  const toggle = page.getByRole("button", { name: "Side panel" });
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  await toggle.click();
  await expect(sheet).toBeVisible();
  await expect(toggle).toHaveAttribute("aria-expanded", "true");
  await sheet.getByLabel("id", { exact: true }).focus();
  await page.keyboard.press("Escape");
  await expect(sheet).toHaveCount(0);

  // With nothing selected the top bar's button opens it under the column's own name
  await page.locator(".react-flow__pane").click({ position: { x: 10, y: 10 } });
  await toggle.click();
  const empty = page.getByRole("dialog", { name: "Side panel" });
  await expect(empty.getByRole("heading", { level: 2 })).toHaveText(["Side panel"]);
  await empty.getByRole("button", { name: "Close" }).click();
  await expect(empty).toHaveCount(0);

  await page.setViewportSize({ width: 500, height: 800 });
  await node(page, "console").click();
  await expect(sheet).toHaveAttribute("data-side", "bottom");
  // A press on the canvas closes it
  await page.locator(".react-flow__pane").click({ position: { x: 10, y: 10 } });
  await expect(sheet).toHaveCount(0);
});

test("include files are frames, open when the editor opens; a folded one stays folded in this browser", async ({
  page,
  browser,
}, testInfo) => {
  const response = await page.request.post("/graphql", { data: { query: "{ configGraph { frames { id label } } }" } });
  const body = (await response.json()) as { data: { configGraph: { frames: { id: string; label: string }[] } } };
  const [room] = body.data.configGraph.frames;
  expect(body.data.configGraph.frames).toEqual([{ id: room?.id, label: "fixture-room.conf" }]);
  const roomId = room?.id ?? "";

  await open(page);
  const frame = node(page, roomId);
  const fold = frame.getByRole("button", { name: "Fold fixture-room.conf" });
  await expect(fold).toHaveAttribute("aria-expanded", "true");
  await expect(card(page, "shelf")).toBeVisible();
  await expect(page.locator(`[data-testid^="rf__edge-frame:"]`)).toHaveCount(0);

  await fold.click();
  await settle(page);
  const unfold = frame.getByRole("button", { name: "Unfold fixture-room.conf" });
  await expect(unfold).toHaveAttribute("aria-expanded", "false");
  await expect(frame).toContainText("1 node");
  await expect(node(page, "shelf")).toHaveCount(0);
  // rgb's wire into the folded frame ends on its box
  const wire = page.locator(`[data-testid^="rf__edge-frame:rgb."]`);
  await expect(wire).toHaveCount(1);
  const end = await frame.locator(".react-flow__handle.target").boundingBox();
  const path = await wire.locator(".react-flow__edge-path").boundingBox();
  if (!end || !path) throw new Error("no frame end or wire");
  // The wire's right end (its top or bottom, rising or falling) is the box's target end
  const middle = end.y + end.height / 2;
  expect(Math.abs(path.x + path.width - (end.x + end.width / 2))).toBeLessThan(3);
  expect(Math.min(Math.abs(path.y - middle), Math.abs(path.y + path.height - middle))).toBeLessThan(3);

  // Kept across a reload, in this browser only
  await page.reload();
  await settle(page);
  await expect(node(page, roomId).getByRole("button", { name: "Unfold fixture-room.conf" })).toBeVisible();
  await expect(node(page, "shelf")).toHaveCount(0);
  const other = await browser.newContext({
    baseURL: testInfo.project.use.baseURL,
    viewport: { width: 1400, height: 860 },
  });
  try {
    const elsewhere = await other.newPage();
    await open(elsewhere);
    await expect(node(elsewhere, roomId).getByRole("button", { name: "Fold fixture-room.conf" })).toBeVisible();
    await expect(card(elsewhere, "shelf")).toBeVisible();
  } finally {
    await other.close();
  }
});

/** The settings each running node of a graph type gives its inner node `inner`, by node id (`configGraph`). */
async function innerValues(page: Page, inner: string, key: string): Promise<Record<string, string | undefined>> {
  const response = await page.request.post("/graphql", {
    data: { query: "{ configGraph { nodes { id inner { nodes { id settings { key values } } } } } }" },
  });
  type Node = { id: string; inner: { nodes: { id: string; settings: { key: string; values: string }[] }[] } | null };
  const body = (await response.json()) as { data: { configGraph: { nodes: Node[] } } };
  return Object.fromEntries(
    body.data.configGraph.nodes
      .filter((n) => n.inner !== null)
      .map((n) => [
        n.id,
        n.inner?.nodes.find((m) => m.id === `${n.id}/${inner}`)?.settings.find((s) => s.key === key)?.values,
      ]),
  );
}

test("each node of a graph type is its own card; expanding one shows its own inner nodes and wires in place", async ({
  page,
}) => {
  await open(page);
  for (const id of ["fade_a", "fade_b", "fade_c"]) {
    await expect(card(page, id)).toBeVisible();
    await expect(page.getByRole("group", { name: `Edge from hue to ${id}` })).toHaveCount(1);
  }

  await card(page, "fade_b").getByRole("button", { name: "Expand fade_b" }).click();
  await settle(page);
  // Its own inner nodes, by path id, in a box that stands where its card was
  await expect(card(page, "fade_b/level")).toBeVisible();
  await expect(card(page, "fade_b/smooth")).toBeVisible();
  await expect(page.locator('.react-flow__node-card[data-id="fade_b"]')).toHaveCount(0);
  await expect(page.locator('.react-flow__node-frame[data-id="fade_b"]')).toBeVisible();
  // hue's wire into it now ends on the inner node its input goes through, and its inner wire is drawn
  await expect(page.getByRole("group", { name: "Edge from hue to fade_b/level" })).toHaveCount(1);
  await expect(page.getByRole("group", { name: "Edge from fade_b/level to fade_b/smooth" })).toHaveCount(1);
  // The other two nodes of the type stay cards with their own wires
  for (const id of ["fade_a", "fade_c"]) {
    await expect(card(page, id)).toBeVisible();
    await expect(node(page, `${id}/smooth`)).toHaveCount(0);
    await expect(page.getByRole("group", { name: `Edge from hue to ${id}` })).toHaveCount(1);
  }
  // An inner node shows its values and is changed only through its type's graph
  await node(page, "fade_b/smooth").click();
  const inspector = page.getByRole("complementary", { name: "Side panel" }).locator(".inspector");
  await expect(inspector).toContainText("is inside fade_b (graph type Fade): edit the type's graph");
  await expect(
    page.getByRole("group", { name: "smooth_period", exact: true }).getByLabel("smooth_period", { exact: true }),
  ).toHaveValue("1s");
  await expect(inspector.getByRole("button", { name: "Edit graph type Fade" })).toBeVisible();

  await node(page, "fade_b").getByRole("button", { name: "Collapse fade_b" }).click();
  await settle(page);
  await expect(card(page, "fade_b")).toBeVisible();
  await expect(node(page, "fade_b/smooth")).toHaveCount(0);
  await expect(page.getByRole("group", { name: "Edge from hue to fade_b" })).toHaveCount(1);
  await expect(page.locator(".react-flow__node")).toHaveCount(OPENED);
});

test("the node list offers a graph type; placing it saves one ordinary node line of that type", async ({ page }) => {
  await open(page);
  await page.keyboard.press("a");
  const palette = page.getByRole("dialog", { name: "Add a node" });
  await palette.getByRole("combobox", { name: "Add a node" }).fill("fade");
  const option = typeOption(page, "Fade");
  await expect(option).toContainText("graph type");
  await option.click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toHaveAccessibleName("New Fade (graph type)");
  await expect(dialog.getByRole("status")).toContainText("in: level · out: out");
  await dialog.getByLabel("period", { exact: true }).fill("2s");
  await dialog.getByRole("button", { name: "Queue" }).click();
  await expect(dialog).toHaveCount(0);
  await settle(page);
  const added = card(page, "fade_1");
  await expect(added).toHaveAttribute("data-change", "added");
  await expect(added).toContainText("level");
  await expect(added).toContainText("out");

  await save(page);
  const text = readFileSync(CONFIG, "utf8");
  expect(text).toContain("    node Fade fade_1 {\n        period 2s;\n    }");
  // One node line: the type's inner lines are written once, in the type
  expect(text.match(/node Smooth /g)).toHaveLength(1);
  await expect.poll(() => runningNodes(page)).toContain("fade_1/smooth");
  await expect(card(page, "fade_1")).toContainText("level");
  await expect.poll(async () => (await innerValues(page, "smooth", "smooth_period")).fade_1).toBe("2s");
});

test("Edit graph type opens the type's graph; a setting changed there reaches every node of the type", async ({
  page,
}) => {
  await open(page);
  await node(page, "fade_a").click();
  const inspector = page.getByRole("complementary", { name: "Side panel" }).locator(".inspector");
  await inspector.getByRole("button", { name: "Edit graph type Fade" }).click();
  await settle(page);
  await expect(page.locator(".banners")).toContainText("Editing graph type Fade");
  // The type's graph by local id: its input and its inner node, not the running graph
  await expect(card(page, "smooth")).toBeVisible();
  await expect(card(page, "level")).toBeVisible();
  await expect(node(page, "hue")).toHaveCount(0);
  await expect(page.getByRole("group", { name: "Edge from level to smooth" })).toHaveCount(1);

  await node(page, "smooth").click();
  const period = page.getByRole("group", { name: "smooth_period", exact: true });
  await period.getByLabel("smooth_period", { exact: true }).fill("2s");
  await period.getByRole("button", { name: "Set" }).click();
  const diff = page.getByRole("region", { name: "What Save writes" });
  await expect(diff.getByRole("button", { name: "rasl.conf" })).toBeVisible();
  await expect(diff).toContainText("+        smooth_period 2s;");
  await expect(page.getByRole("note", { name: "Nodes of the type" })).toContainText("fade_a, fade_b, fade_c");
  await expect(page.getByRole("button", { name: "Back to the graph" })).toBeDisabled();

  await save(page);
  expect(readFileSync(CONFIG, "utf8")).toContain("    node Smooth smooth {\n        smooth_period 2s;");
  await expect
    .poll(() => innerValues(page, "smooth", "smooth_period"))
    .toEqual({ fade_a: "2s", fade_b: "2s", fade_c: "2s" });

  await page.getByRole("button", { name: "Back to the graph" }).click();
  await settle(page);
  await expect(card(page, "fade_c")).toBeVisible();
  await card(page, "fade_c").getByRole("button", { name: "Expand fade_c" }).click();
  await settle(page);
  await node(page, "fade_c/smooth").click();
  await expect(
    page.getByRole("group", { name: "smooth_period", exact: true }).getByLabel("smooth_period", { exact: true }),
  ).toHaveValue("2s");
});

test("a node added with no wire goes in the frame it is added in, and is saved in that frame's file", async ({
  page,
}) => {
  await open(page);
  const response = await page.request.post("/graphql", { data: { query: "{ configGraph { frames { id } } }" } });
  const body = (await response.json()) as { data: { configGraph: { frames: { id: string }[] } } };
  const roomId = body.data.configGraph.frames[0]?.id ?? "";
  const frame = node(page, roomId);
  await expect(frame.getByRole("button", { name: "Fold fixture-room.conf" })).toBeVisible();
  const palette = page.getByRole("dialog", { name: "Add a node" });
  const dialog = page.getByRole("dialog");

  // The A key with a node of the frame selected
  await node(page, "shelf").click();
  await page.keyboard.press("a");
  await palette.getByRole("combobox", { name: "Add a node" }).fill("console");
  await typeOption(page, "ConsoleSink").click();
  await dialog.getByLabel("fps", { exact: true }).fill("1");
  await dialog.getByRole("button", { name: "Queue" }).click();
  await expect(card(page, "console_sink_1")).toHaveAttribute("data-change", "added");
  await settle(page);

  // A double-click on empty canvas inside the open frame's box
  const box = await frame.boundingBox();
  if (!box) throw new Error("no frame box");
  await page.mouse.dblclick(box.x + 6, box.y + box.height - 6);
  await palette.getByRole("combobox", { name: "Add a node" }).fill("waveform");
  await typeOption(page, "Waveform").click();
  await dialog.getByRole("button", { name: "Queue" }).click();
  await expect(card(page, "waveform_1")).toHaveAttribute("data-change", "added");

  await page.getByRole("button", { name: "Save" }).click();
  // Both lines are written in the frame's file, and only there
  await expect(page.getByRole("status").filter({ hasText: "Saved fixture-room.conf;" })).toBeVisible();
  const room = readFileSync(ROOM_FILE, "utf8");
  expect(room).toContain("    node ConsoleSink console_sink_1 {\n        fps 1;\n    }\n");
  expect(room).toContain("    node Waveform waveform_1;\n");
  const root = readFileSync(CONFIG, "utf8");
  expect(root).not.toContain("console_sink_1");
  expect(root).not.toContain("waveform_1");
  await expect.poll(() => runningNodes(page)).toEqual(expect.arrayContaining(["console_sink_1", "waveform_1"]));
});

test("the add-node dialog marks each setting the new node must write, of a built-in type and of a graph type", async ({
  page,
}) => {
  await open(page);
  const palette = page.getByRole("dialog", { name: "Add a node" });
  const search = palette.getByRole("combobox", { name: "Add a node" });
  const dialog = page.getByRole("dialog");
  /** The names of the dialog's fields that carry the required mark. */
  const marked = async (): Promise<string[]> =>
    (await dialog.locator(".required-mark").evaluateAll((marks) => marks.map((m) => m.parentElement?.textContent))).map(
      (text) => (text ?? "").replace(/required$/, ""),
    );

  await page.keyboard.press("a");
  await search.fill("threshold");
  await typeOption(page, "Threshold").click();
  await expect(dialog).toHaveAccessibleName("New Threshold");
  expect(await marked()).toEqual(["level"]);
  await dialog.getByRole("button", { name: "Back" }).click();

  // A graph type's setting is required when it feeds a required inner setting its graph leaves empty
  await search.fill("gate");
  await typeOption(page, "Gate").click();
  await expect(dialog).toHaveAccessibleName("New Gate (graph type)");
  expect(await marked()).toEqual(["level"]);
});

// -- the live parts: save steps, the show's clock, the preview ------------------------------------------------------

/** The top bar's steps of the latest save (patchbay's StatusWords, a list named "Save"). */
function saveSteps(page: Page) {
  return page.getByRole("list", { name: "Save" });
}

test("a save shows Saved, Reloaded and Settled as each happens", async ({ page }) => {
  await open(page);
  await expect(saveSteps(page).getByRole("listitem")).toHaveCount(0);
  await node(page, "hue").click();
  const fps = page.getByRole("group", { name: "fps", exact: true });
  await fps.getByLabel("only here").check();
  await fps.getByLabel("fps", { exact: true }).fill("1");
  await fps.getByRole("button", { name: "Set" }).click();
  await save(page);
  await expect(saveSteps(page)).toHaveAttribute("data-step", "settled");
  await expect(saveSteps(page).getByRole("listitem")).toHaveText(["Saved", "Reloaded", "Settled"]);
});

test("a save that does not load says why, and that the show keeps the last version", async ({ page }) => {
  await open(page);
  // Written on disk, as a text editor would: the change events report it like a save made in the page
  writeFileSync(CONFIG, FIXTURE.replace("node Waveform hue {", "node Nonesuch hue {"));
  await expect(saveSteps(page)).toHaveAttribute("data-step", "failed");
  await expect(saveSteps(page).getByRole("listitem")).toHaveText(["Saved", "Reload failed"]);
  await expect(page.getByRole("alert").filter({ hasText: "did not reload" })).toContainText(
    /The running graph did not reload: .*Nonesuch.*The show keeps the last version/,
  );
  expect((await runningNodes(page)).sort()).toContain("hue");
});

test("pause on the top bar pauses the show's clock, and Keep writes the held rate into the file", async ({ page }) => {
  await open(page);
  const show = page.getByRole("group", { name: "Show clock", exact: true });
  await expect(show).toHaveAttribute("data-state", "running");
  await show.getByRole("button", { name: "Pause", exact: true }).click();
  await expect(show).toHaveAttribute("data-state", "paused");
  await expect(show.getByRole("status")).toHaveText("set by hand · file says 1");
  // Each nested graph's box steers its own clock, small
  await expect(node(page, "fade_a").getByRole("group", { name: "Clock of fade_a" })).toHaveAttribute(
    "data-state",
    "running",
  );
  await show.getByRole("button", { name: "Keep" }).click();
  await expect.poll(() => readFileSync(CONFIG, "utf8")).toMatch(/clock \{\s*rate 0;\s*\}/);
  // The reload that writes the rate ends the hold: the files say it now
  await expect(show.getByRole("status")).toHaveText("");
  await expect(show).toHaveAttribute("data-state", "paused");
});

test("the inspector previews the selected output, and the strip changes with an unsaved change", async ({ page }) => {
  await open(page);
  await node(page, "hue").click();
  const strip = page.getByRole("figure", { name: "hue.out" });
  await expect(strip).toHaveAttribute("data-status", "frames");
  const cells = strip.getByRole("img");
  const before = await cells.innerHTML();
  const add = page.getByRole("group", { name: "new setting", exact: true });
  await add.getByLabel("new setting", { exact: true }).fill("frequency_hz");
  await add.getByLabel("new setting values").fill("0.7");
  await add.getByRole("button", { name: "Add" }).click();
  await expect(queued(page)).toHaveCount(1);
  await expect(strip).toContainText("with your unsaved change");
  await expect.poll(() => cells.innerHTML()).not.toBe(before);
  expect(readFileSync(CONFIG, "utf8")).toBe(FIXTURE);
  // An output that depends on what came before says why it has no preview
  await node(page, "fade_a").click();
  await expect(page.getByRole("figure", { name: "fade_a.out" })).toContainText("depends on what came before");
});
