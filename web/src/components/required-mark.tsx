// The mark beside the name of a setting a node must write (the schema's `required` list, `requiredSettings`): the
// settings editor's rows and the add-node dialog's fields show it alike, for built-in types and graph types.
import type { ReactElement } from "react";

export function RequiredMark(): ReactElement {
  return <span className="required-mark small muted">required</span>;
}
