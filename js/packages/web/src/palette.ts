// The editor's commands and keys. Mod+K, or the top bar's Commands button, opens the whole palette (patchbay's
// CommandPalette), adding a node first; A, the Add node button, a double-click on empty canvas and a dropped wire open
// adding alone. Each node type is one command, its other names (aliases) its keywords, so searching one finds the type
// and its row says "also: <alias>". The config's own graph types are listed with them, first, each marked "graph type":
// placing one writes an ordinary node line of that type. Mod+S runs Save, as the Save button does.
import type { Command, ShortcutLine } from "@mcurcio/patchbay/composites";
import type { ThemeChoice } from "@mcurcio/patchbay/hooks";

import type { GraphType, NodeType } from "./api";

/** One row of the node list: a registered node type, or a node type the config writes as a graph. */
export type PaletteEntry = { readonly name: string; readonly kind: "node type" | "graph type"; readonly summary: string };

/** What adding a node picked from the list: a registered node type, or a graph type. */
export type Choice =
  | { readonly kind: "node type"; readonly name: string; readonly nodeType: NodeType }
  | { readonly kind: "graph type"; readonly name: string; readonly graphType: GraphType };

/** A graph type's line in the node list: its ports, as a node of the type has them. */
function graphTypeSummary(type: GraphType): string {
  const names = (ports: readonly { readonly name: string }[]): string => ports.map((p) => p.name).join(", ") || "none";
  return `in: ${names(type.inputs)} · out: ${names(type.outputs)}`;
}

/** The node list's rows: the config's graph types first, in reading order, then the registered node types, as given. */
export function paletteEntries(
  nodeTypes: readonly NodeType[],
  graphTypes: readonly GraphType[],
): readonly PaletteEntry[] {
  return [
    ...graphTypes.map((type) => ({ name: type.name, kind: "graph type" as const, summary: graphTypeSummary(type) })),
    ...nodeTypes.map((type) => ({ name: type.name, kind: "node type" as const, summary: type.summary })),
  ];
}

/** The adding palette's one group: the node types. */
export const TYPE_GROUP = "Node types";

/** The whole palette's groups, in the order it lists them: adding a node first. */
export const ADD_GROUP = "Add a node";
export const CHANGES_GROUP = "Changes";
export const VIEW_GROUP = "View";
export const HELP_GROUP = "Help";

/** The editor's keys (patchbay ux-rules U18). Mod is ⌘ on Apple platforms and Ctrl elsewhere. */
export const KEYS = {
  palette: "Mod+K",
  add: "A",
  fit: "F",
  shortcuts: "?",
  remove: ["Delete", "Backspace"],
  undo: "Mod+Z",
  save: "Mod+S",
} as const;

/**
 * The commands for the node list (paletteEntries): one per type, under its name with its summary as the hint and, for a
 * registered type, its aliases as its keywords (those that are not the name in another case, since the palette's
 * matching ignores case already). A graph type's hint starts "graph type". Picking one, whether found by its name or an
 * alias, chooses the type itself.
 */
export function typeCommands(
  types: readonly NodeType[],
  graphTypes: readonly GraphType[],
  choose: (choice: Choice) => void,
  group: string = TYPE_GROUP,
): Command[] {
  const nodeTypes = new Map(types.map((type) => [type.name, type]));
  const graphs = new Map(graphTypes.map((type) => [type.name, type]));
  return paletteEntries(types, graphTypes).flatMap((entry): Command[] => {
    const graphType = entry.kind === "graph type" ? graphs.get(entry.name) : undefined;
    if (graphType)
      return [
        {
          id: `graph:${entry.name}`,
          label: entry.name,
          group,
          hint: `graph type · ${entry.summary}`,
          run: () => choose({ kind: "graph type", name: entry.name, graphType }),
        },
      ];
    const nodeType = nodeTypes.get(entry.name);
    if (!nodeType) return [];
    return [
      {
        id: `type:${entry.name}`,
        label: entry.name,
        keywords: nodeType.aliases.filter((alias) => alias.toLowerCase() !== entry.name.toLowerCase()),
        group,
        hint: entry.summary,
        run: () => choose({ kind: "node type", name: entry.name, nodeType }),
      },
    ];
  });
}

/** What the whole palette needs of the editor: its state now, and the actions its commands run. */
export type EditorState = {
  readonly types: readonly NodeType[];
  /** The config's graph types, listed with the node types. */
  readonly graphTypes: readonly GraphType[];
  /** Whether the graph can be edited: a read-only graph has no adding and no changes commands. */
  readonly editable: boolean;
  /** Whether the selection is one that Delete would queue removing. */
  readonly removable: boolean;
  /** How many changes are queued. */
  readonly queued: number;
  readonly busy: "check" | "save" | null;
  /** Whether the last check refused the queue, so it cannot be saved. */
  readonly refused: boolean;
  readonly sideOpen: boolean;
  readonly theme: ThemeChoice;
};

export type EditorActions = {
  readonly add: (choice: Choice) => void;
  readonly remove: () => void;
  readonly undo: () => void;
  readonly check: () => void;
  readonly save: () => void;
  readonly discard: () => void;
  readonly fit: () => void;
  readonly toggleSide: () => void;
  readonly setTheme: (choice: ThemeChoice) => void;
  readonly shortcuts: () => void;
};

const THEMES: readonly { readonly choice: ThemeChoice; readonly label: string }[] = [
  { choice: "system", label: "Follow the system's theme" },
  { choice: "light", label: "Light theme" },
  { choice: "dark", label: "Dark theme" },
];

/**
 * The whole palette's commands, the editor's existing actions only: adding a node (each type), then
 * the changes (remove the selection, drop the last change, check, save, discard), the view (fit, the side panel, the
 * theme) and the shortcut sheet. A command that cannot act now is listed disabled, as the button it stands for is; a
 * read-only graph lists no adding and no changes.
 */
export function editorCommands(state: EditorState, actions: EditorActions): Command[] {
  const edit: Command[] = state.editable
    ? [
        ...typeCommands(state.types, state.graphTypes, actions.add, ADD_GROUP),
        {
          id: "remove",
          label: "Remove the selection",
          group: CHANGES_GROUP,
          keys: KEYS.remove,
          run: actions.remove,
          disabled: !state.removable,
        },
        {
          id: "undo",
          label: "Drop the last change",
          group: CHANGES_GROUP,
          keys: KEYS.undo,
          run: actions.undo,
          disabled: state.queued === 0,
        },
        {
          id: "check",
          label: "Check the changes",
          group: CHANGES_GROUP,
          hint: "Whether the queued changes build",
          run: actions.check,
          disabled: state.busy !== null || state.queued === 0,
        },
        {
          id: "save",
          label: "Save the changes",
          group: CHANGES_GROUP,
          hint: "Write the queued changes to the config files",
          keys: KEYS.save,
          run: actions.save,
          disabled: state.busy !== null || state.queued === 0 || state.refused,
        },
        {
          id: "discard",
          label: "Discard the changes",
          group: CHANGES_GROUP,
          hint: "Drop every queued change",
          run: actions.discard,
          disabled: state.busy !== null || state.queued === 0,
        },
      ]
    : [];
  return [
    ...edit,
    { id: "fit", label: "Fit the view", group: VIEW_GROUP, keys: KEYS.fit, run: actions.fit },
    {
      id: "side",
      label: state.sideOpen ? "Hide the side panel" : "Show the side panel",
      group: VIEW_GROUP,
      run: actions.toggleSide,
    },
    ...THEMES.map(({ choice, label }) => ({
      id: `theme:${choice}`,
      label,
      group: VIEW_GROUP,
      hint: state.theme === choice ? "The theme now" : undefined,
      run: () => actions.setTheme(choice),
      disabled: state.theme === choice,
    })),
    { id: "shortcuts", label: "Keyboard shortcuts", group: HELP_GROUP, keys: KEYS.shortcuts, run: actions.shortcuts },
  ];
}

/** The shortcut sheet's lines: the keys the editor binds (app.tsx), adding and the changes only while it can edit. */
export function shortcutLines(editable: boolean): ShortcutLine[] {
  return [
    { keys: KEYS.palette, label: "Open the command palette", group: "General" },
    { keys: KEYS.shortcuts, label: "Show the keyboard shortcuts", group: "General" },
    ...(editable
      ? [
          { keys: KEYS.add, label: "Add a node", group: "Editing" },
          { keys: KEYS.remove, label: "Remove the selection", group: "Editing" },
          { keys: KEYS.undo, label: "Drop the last change", group: "Editing" },
          { keys: KEYS.save, label: "Save the changes", group: "Editing" },
        ]
      : []),
    { keys: KEYS.fit, label: "Fit the view", group: "View" },
  ];
}
