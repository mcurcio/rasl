// A frame on the canvas (frames.ts): a dashed box labelled with its file's name, so it never reads as a node. Open, it
// is drawn behind the nodes it holds and lets presses through to them and their wires, all but its title row. Folded,
// it is one box that says how many nodes it holds, and the wires of those nodes end on it (handles that start none).
// A node of a graph type expanded in place (model.ts expandInPlace) is drawn by the same box, open, its toggle collapsing
// the node back into its card, and its title row ends with that nested graph's clock control.
import { Handle, type NodeProps, Position } from "@xyflow/react";
import type { ReactElement, ReactNode } from "react";

export type FrameBoxData = {
  readonly label: string;
  /** Its file's path, shown as the label's title. */
  readonly path: string;
  readonly folded: boolean;
  /** The nodes it holds, in its file and the files it includes. */
  readonly count: number;
  readonly onToggle: () => void;
  /** The toggle's words, open and folded: "Fold" and "Unfold" unless given ("Collapse" and "Expand" for a node). */
  readonly toggleWords?: { readonly open: string; readonly folded: string };
  /** An expanded nested graph's clock control (components/clock-control.tsx, small), at the title row's end. */
  readonly clock?: ReactNode;
};

export function FrameBox({ data }: NodeProps & { data: FrameBoxData }): ReactElement {
  const { label, path, folded, count, onToggle, toggleWords = { open: "Fold", folded: "Unfold" }, clock } = data;
  return (
    <div className="frame-box" data-folded={folded} role="group" aria-label={label}>
      <div className="frame-title">
        <button
          type="button"
          className="frame-toggle nodrag nopan"
          aria-expanded={!folded}
          aria-label={`${folded ? toggleWords.folded : toggleWords.open} ${label}`}
          onClick={(event) => {
            event.stopPropagation();
            onToggle();
          }}
        >
          {folded ? "▸" : "▾"}
        </button>
        <span className="frame-label mono small" title={path}>
          {label}
        </span>
        {clock ? <span className="frame-clock">{clock}</span> : null}
      </div>
      {folded ? (
        <>
          <span className="frame-count muted small">{count === 1 ? "1 node" : `${count} nodes`}</span>
          <Handle type="target" position={Position.Left} isConnectable={false} />
          <Handle type="source" position={Position.Right} isConnectable={false} />
        </>
      ) : null}
    </div>
  );
}
