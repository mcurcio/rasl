# Errata

Append-only. Each entry: date, the work item, what the spec or brief says, what the code says, and what is needed to go on.

## 2026-11-30 — rasl-e1a.13 (a param that binds a required inner setting is a required setting of the type)

Stopped before any code change. The brief has two contradictions with the code on `feat/graph-node-types` at 1dc64ca:

1. **"a param that targets two inner fields where only one is required" cannot be written.** A `param` line names exactly one
   `<inner node>.<key>` (`ParamLine` in `src/rasl/config/structure.py`), and `_read_type` refuses a second `param` line with
   the same name (`rasl/graph-type-line: graph T: param 'lvl' is given twice`, checked by running
   `graph T { input a; param lvl th.level; param lvl th2.level; ... }`). Nesting does not get around it: a param that targets
   a node of another graph type names one of that type's params, which in turn targets one field. So "any inner field it
   targets" is always exactly one field (possibly reached through nested types), and the required test case does not exist.
   Needed: drop that test case, or decide that one setting of a type may feed several inner settings (a language change:
   `param <setting> <node>.<key> <node>.<key> ...` or repeated `param` lines, plus `SetParam`/`RemoveParam`, the view and the docs).

2. **"the editor shows it the same way it already marks a built-in node type's required settings (inspector and the add-node
   dialog)" points at nothing.** The web editor marks no setting as required anywhere: the only use of the JSON Schema's
   `required` list is its type declaration (`js/packages/web/src/api.ts`); `add-node-dialog.tsx` (`fields`) and
   `settings-editor.tsx` (the inspector's settings) read only `properties`, `description` and `default`. So there is no
   existing marking to reuse, and making one up (a mark, a label, refusing to queue until it is filled, the same for
   built-in types or not) is a UI decision the owner has not made.
   Needed: say how a required setting is shown (and whether built-in types' required settings get the same mark in the same
   change), or drop the editor part from this bead and keep only the `required` flag in the view, GraphQL and the web model.

Everything else in the brief, items (1), (2), (4) and (5) and the flag itself, is workable as written.
