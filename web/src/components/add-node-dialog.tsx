// The add-node dialog, the second step of adding a node (the first, picking its type, is patchbay's
// CommandPalette in app.tsx): give the new node an id and settings, and see its ports before it is
// queued. Ports can depend on settings (an sACN source's universes), so they come from the
// server's previewNode, asked again as the settings change. Drawn on patchbay's Dialog (Escape,
// the Close button and a press outside close it; focus stays inside and returns after), with
// Field, TextInput and Button; Back returns to the palette.
// A graph type (a node type the config writes as a graph) needs no previewNode: its ports are the GraphType's, its
// fields its settings (param lines), and it takes no values after its id. It is placed as an ordinary node line,
// `node <Type> <id> { <setting> <value>; }`, like any other node.
import { Button, Dialog, Field, TextInput } from "@mcurcio/patchbay/primitives";
import { type ReactElement, useEffect, useMemo, useRef, useState } from "react";

import { type ConfigNode, type GraphType, type JsonSchema, previewNode, type Setting } from "../api";
import { graphTypeSchema, nextId, requiredSettings } from "../model";
import { RequiredMark } from "./required-mark";
import type { Choice } from "../palette";

export type AddNodeRequest = {
  readonly type: string;
  readonly id: string;
  readonly values: string;
  readonly settings: readonly Setting[];
  readonly preview: ConfigNode;
};

export type AddNodeDialogProps = {
  /** The type chosen in the palette: a node type, or a graph type. */
  readonly type: Choice;
  readonly takenIds: ReadonlySet<string>;
  /** Set when the dialog was opened by dropping a wire: the new node is connected to it. */
  readonly from: { readonly node: string; readonly port: string } | null;
  readonly onAdd: (request: AddNodeRequest) => void;
  /** Back to the palette, to choose another type. */
  readonly onBack: () => void;
  readonly onClose: () => void;
};

const HIDDEN_FIELDS = new Set(["id", "type", "connect", "edge"]);

function fields(schema: JsonSchema | null): readonly [string, JsonSchema][] {
  return Object.entries(schema?.properties ?? {}).filter(([key]) => !HIDDEN_FIELDS.has(key));
}

/** A new node of a graph type as it will be: the type's ports and error, read from the type itself. */
function graphTypeNode(type: GraphType, id: string): ConfigNode {
  return {
    id,
    type: type.name,
    place: { path: "", line: 0 },
    locked: null,
    values: "",
    use: null,
    settings: [],
    inputs: type.inputs,
    outputs: type.outputs,
    error: type.error,
    planNodes: [id],
    frame: null,
    within: null,
    inner: null,
  };
}

export function AddNodeDialog({ type, takenIds, from, onAdd, onBack, onClose }: AddNodeDialogProps): ReactElement {
  const graphType = type.kind === "graph type" ? type.graphType : null;
  const schema = type.kind === "graph type" ? graphTypeSchema(type.graphType) : type.nodeType.schema;
  const required = requiredSettings(schema);
  const [id, setId] = useState(() => nextId(type.name, takenIds));
  const [values, setValues] = useState("");
  const [settings, setSettings] = useState<Record<string, string>>({});
  const [preview, setPreview] = useState<ConfigNode | null>(null);
  // The new node's id takes focus. Set here rather than by autoFocus, which would take focus before the Dialog notes
  // where it came from, and so where to return it.
  const idRef = useRef<HTMLInputElement>(null);
  useEffect(() => {
    idRef.current?.focus();
  }, []);

  const filled: readonly Setting[] = useMemo(
    () =>
      Object.entries(settings)
        .filter(([, v]) => v.trim() !== "")
        .map(([key, v]) => ({ key, values: v.trim() })),
    [settings],
  );

  useEffect(() => {
    if (graphType) {
      setPreview(graphTypeNode(graphType, id));
      return;
    }
    const timer = window.setTimeout(() => {
      previewNode(type.name, values.trim(), filled).then(setPreview, (e: unknown) =>
        setPreview({
          id,
          type: type.name,
          place: { path: "", line: 0 },
          locked: null,
          values: "",
          use: null,
          settings: [],
          inputs: [],
          outputs: [],
          error: String(e),
          planNodes: [id],
          frame: null,
          within: null,
          inner: null,
        }),
      );
    }, 250);
    return () => window.clearTimeout(timer);
  }, [type, graphType, values, filled, id]);

  const idProblem = !/^[A-Za-z_][A-Za-z0-9_]*$/.test(id)
    ? "letters, digits and _, not first a digit"
    : takenIds.has(id)
      ? "already taken"
      : null;
  const canAdd = preview !== null && idProblem === null;

  return (
    <Dialog
      open
      onClose={onClose}
      title={
        <>
          {`New ${type.name}`}
          {graphType ? <span className="muted"> (graph type)</span> : null}
          {from ? (
            <span className="muted">
              {" "}
              fed by {from.node}.{from.port}
            </span>
          ) : null}
        </>
      }
      actions={
        <>
          <Button onClick={onBack}>Back</Button>
          <Button
            tone="primary"
            disabled={!canAdd}
            onClick={() => preview && onAdd({ type: type.name, id, values: values.trim(), settings: filled, preview })}
          >
            Queue
          </Button>
        </>
      }
    >
      <div className="add-form">
        <Field label="id" layout="inline" error={idProblem ?? undefined}>
          <TextInput ref={idRef} font="code" value={id} onChange={(e) => setId(e.target.value)} />
        </Field>
        {graphType ? null : (
          <Field
            label={<span title="Values written after the id on the node line, as config text">values</span>}
            layout="inline"
          >
            <TextInput font="code" placeholder="(none)" value={values} onChange={(e) => setValues(e.target.value)} />
          </Field>
        )}
        {fields(schema).map(([key, field]) => (
          <Field
            label={
              <>
                {key}
                {required.has(key) ? <RequiredMark /> : null}
              </>
            }
            layout="inline"
            key={key}
            title={field.description}
          >
            <TextInput
              font="code"
              placeholder={field.default === undefined || field.default === null ? "" : JSON.stringify(field.default)}
              value={settings[key] ?? ""}
              onChange={(e) => setSettings({ ...settings, [key]: e.target.value })}
            />
          </Field>
        ))}
        <div className="preview" role="status">
          {preview === null ? (
            <span className="muted">Building…</span>
          ) : preview.error ? (
            <span className="field-error">{preview.error}</span>
          ) : (
            <span className="muted">
              in: {preview.inputs.map((p) => p.name).join(", ") || "none"} · out:{" "}
              {preview.outputs.map((p) => p.name).join(", ") || "none"}
            </span>
          )}
        </div>
      </div>
    </Dialog>
  );
}
