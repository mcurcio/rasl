// A frame on the canvas (frames.ts): a dashed box labelled with its file's name, so it never reads as a node. Open, it
// is drawn behind the nodes it holds and lets presses through to them and their wires, all but its title row. Folded,
// it is one box that says how many nodes it holds, and the wires of those nodes end on it (handles that start none).
import { Handle, type NodeProps, Position } from "@xyflow/react";
import type { ReactElement } from "react";

export type FrameBoxData = {
  readonly label: string;
  /** Its file's path, shown as the label's title. */
  readonly path: string;
  readonly folded: boolean;
  /** The nodes it holds, in its file and the files it includes. */
  readonly count: number;
  readonly onToggle: () => void;
};

export function FrameBox({ data }: NodeProps & { data: FrameBoxData }): ReactElement {
  const { label, path, folded, count, onToggle } = data;
  return (
    <div className="frame-box" data-folded={folded} role="group" aria-label={label}>
      <div className="frame-title">
        <button
          type="button"
          className="frame-toggle nodrag nopan"
          aria-expanded={!folded}
          aria-label={`${folded ? "Unfold" : "Fold"} ${label}`}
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
