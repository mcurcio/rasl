# Errata

Where the code proved an approved design wrong or incomplete. Each entry: what the design says,
what the code shows, how it is resolved, and the cost.

## E1. Palette split (interfaces rev 2): a hue-table port takes a plain matrix by coercion

- **Design** (§2): `HueTablePayload.coerces_from(t) = false`, "a plain matrix wired in fails the build".
- **Code**: the owner's rule in `src/rasl/signal/payload.py` (`FramePayload.coerces_from`, 2026-11-16:
  "all types have an inheritance chain and should be allowed to coerce a more general type to a more
  specific type implicitly") covers every payload type; overriding it for one type breaks the rule.
- **Resolved**: `coerces_from` is not overridden. A plain matrix into a hue-table port builds; each frame
  is checked by the `HueTablePayload` constructor when the port retypes it (`_from_data` raises
  `PayloadCoercionError`), which fails the reading node on that frame.
- **Cost**: the guarantee drops from build time to frame time for a hand-wired plain matrix. The shipped
  graphs never wire one.

## E2. Palette split: a back edge's source that only the back edge reaches is never pulled

- **Design** (§4): the probe runs every node of HueSmooth every tick; the design adds only the feedback
  flag and the `find_back_edges` rule.
- **Code**: `Executor._pull_node` (`src/rasl/runtime/executor.py`) pulls a node's sources over forward
  edges only. In HueSmooth, `gain` feeds nothing but `table.rate` (the feedback edge), and nothing a sink
  pulls reads `distance`, `drift` or `gain` unless the `drift` output is wired on: the loop would never run,
  and `rate` would stay unread. `find_undriven` (`runtime/timing.py`) already counts a back-edge source
  as driven, so the two disagree today.
- **Resolved** in the engine slice (B): pulling a node also pulls, after its own pull in the same tick,
  the source of every back edge into it; and a back edge reads the frame its source published by the end
  of the previous tick even when that source ran earlier this tick. `runtime/executor.py` joins B's files.
- **Cost**: one more engine rule and its tests; every existing cycle's back-edge source now runs each tick
  its target does (it was skipped when nothing else pulled it).
