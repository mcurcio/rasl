# Errata

Where the code proved an approved design wrong or incomplete. Each entry: what the design says,
what the code shows, how it is resolved, and the cost.

A history log, not a map of the current code: entries written before 2026-12-20 cite the retired
Python runtime (`src/rasl/...`) and the Rust code under its old folder (`v2/rasl-*`, now
`crates/rasl-*`). The Python files are in git history (alpha at `4e77b87`).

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

## E3. Palette split (slice A): the noise distance the design measured is frame-to-shown, and it falls with cell count

- **Design** (slice A acceptance 4): "the distance between two frames of the same picture is about 0.003 (the
  design measured 0.0032), and at 576 cells it is within 50% of that".
- **Code**: on the still noisy gradient (noise 2/255), `distance` from a frame to what is shown (the average of
  the frames, as smoothing makes it) is 0.0032 at 144 cells: the design's 0.0032 was measured that way
  (`drift_probe.py`: `distance(m, self._state)`). Two raw frames each carry their own noise, so they read
  sqrt(2) times that, 0.0043. At 576 cells both fall by half (0.0016 and 0.0021): the noise per cell averages
  out as 1 / sqrt(cells), so "within 50%" sits on the edge (49.5% to 51%) and is not a stable bar.
- **Resolved**: `tests/color/test_hue_table.py` checks frame-to-shown at 0.0032 (15%), two frames at sqrt(2)
  times that, and at 576 cells "never more than at 144, about half". The design's own invariant (§2: "does not
  grow with frame rate or cell count") holds as written.
- **Cost**: none in code. HueSmooth's `response 40` was tuned on the 144-cell figure; at more cells the noise
  floor of drift is lower, so a still picture is held a little more steadily, never less.

## E4. Palette split (slice D): the graph tests cannot write pictures into `tv/cells`

- **Design** (slice D, how the tests run): tests write pictures into the `in` port of the plan node `tv/cells`.
- **Code**: an input of a graph type that nothing feeds has no outgoing edges in the plan (`tv/cells` and
  `tv/palette/cells` lead nowhere), so a frame written there reaches no node. The tests write into the input
  ports of `tv/palette/hist` and `tv/palette/accent` instead, so none of them ran the path from the graph type's
  `cells` input to `hist` and `accent`.
- **Resolved**: the tests keep writing into `hist` and `accent` (pictures at exact times, at every pull rate), and
  one more test (`tests/nodes/test_palette_graph.py`, a picture from a node) feeds `cells` from a `literal` node,
  checks the edges `tv/palette/cells` -> `hist` and `accent`, and the shares and lights that come out.
- **Cost**: none in code.

## E5. Palette split: the brightness part of `distance` is weighted by the smaller lit part

- **Design** (§2): `distance(x, y)` = hue earth mover's distance / 180 x the smaller coloured part + half the
  change of the kinds + the change of lit brightness, and "for a still picture it sees only capture noise".
- **Code**: lit brightness is a mean over the lit cells, so in a dim picture whose few lit cells sit at the dark
  limit (0.11), a cell crossing it moves that mean by the whole difference: one lit cell at 0.5 against none, of
  1000 cells, read 0.501. On a dim noisy still picture drift rose to pan level (median 0.018, max 0.055, against
  0.003 for a still and 0.035 for a pan), HueSmooth followed fast and lights moved. The design's hue part already
  weights by the smaller coloured part; the brightness part did not.
- **Resolved**: the brightness change is multiplied by the smaller lit part (`src/rasl/color/hue_table.py`), as the
  hue part is by the coloured part. A few cells crossing the dark limit now cost their share. A picture that is
  wholly lit is unchanged, so every graph target the design measured (lit pictures) holds as measured.
- **Measured** (144 cells, noise 2/255, 40 Hz, 530 lights, mostly black with cells whose largest channel is 0.11):
  3 such cells, drift median 0.0193 (max 0.0507) before, 0.0052 (max 0.0079) after. 30 such cells: 0.0176 before,
  0.0167 after; what is left there is the change of kinds, since a tenth of the picture really flips between lit
  and dark from frame to frame. That part is not changed here.
- **Cost**: a cut from all dark to a lit picture reads 1 (the change of kinds) where it read 2, so HueSmooth adds
  half the follow rate it did for that cut; a cut between lit pictures (the design's cut test) is unchanged. The interfaces page's `distance` line needs "x the smaller lit part" on its brightness term.

## E6. Palette split round 2 (J3): a matrix coerces into a color when it is exactly 3 columns wide

- **Brief** (owner Q1, 2026-12-05, applied): a `MatrixPayload` coerces implicitly to `ColorPayload` "with the width
  checked (multiple of 3) at build or construction".
- **Code**: every concrete color type already coerces from a matrix only when its columns equal the type's
  `components` (`MatrixPayload.coerce`, `GraphBuilder._check_type`'s `COMPONENTS`). A "multiple of 3" rule would
  regroup a flat 3k x 1 matrix, which no coercion does today, and give the generic type a second width rule.
- **Resolved** (interfaces commit): the generic `ColorPayload` follows the one rule: a k x 3 matrix coerces into it,
  as an `RgbColorPayload` (sRGB); a known other width is refused at build (`COMPONENTS`), an unknown one on its
  first frame (`CoercionError`). Regrouping flat values stays `Reshape`'s job. A hue table (7 columns, not a color
  ancestor) is refused at build (`TYPE`).
- **Cost**: a flat 3k x 1 matrix into Lift, Accent or HueHistogram, which their old per-node readings refused too,
  needs a `Reshape`.

## E7. Palette split round 2 (J3): a frame built from color sources must keep their model

- **Brief**: J3 makes every generic color port take a plain matrix as sRGB.
- **Code**: a port fed by several edges, a slice or a repeat builds its frame in a plain buffer
  (`rasl.graph.routing.InputPortProgram._buffer_payload`), then retypes it as `buffer_type`. For a generic color
  port that type becomes the generic `ColorPayload`, so two HSL sources merged into a `Crossfade` or a LIFX port
  would be read as sRGB with no error (before J3 they arrived as a plain matrix, refused by Crossfade's own check).
- **Resolved**: slice A closes the class: a frame built from sources that are all colors of one model is handed on
  in that model; colors of different models, or colors mixed with plain matrices, into a color port raise
  `CoercionError` naming the port; plain sources alone keep `buffer_type`.
- **Cost**: a few lines in `routing.py`; configs that merge colors of different models into one color port now fail
  on their first frame instead of showing wrong colors.
- **Later (2026-12-11, rasl-qvv.1)**: a mix whose sources' models are known when the config loads is refused then
  (`GraphBuilder._check_fan_in_models`); only a source of the generic color type is still refused on its first frame.

## E8. Palette split round 2 (J5): HueSlice keeps the `uncounted` output

- **Panel** (J5): HueSlice's outputs are `colors` and `shares`; "the `kinds` and `centres` outputs are removed".
- **Owner** (Q2, 2026-12-05, guidance): "Port per reading": readings of one input are ports of one node, and unused
  ports cost nothing.
- **Resolved**: HueSlice keeps `uncounted` (1 x 1, the lit part counted to no slot), a reading of the same table and
  slots that only HueSlice can make. Only `kinds` and `centres` go. Palette's export list (J6) is slice D's.
- **Cost**: one more frozen port name on HueSlice.

## E9. Palette split round 2 (J17): the graph tests feed `cells` from a test-only source node

- **Slice D page** (J17): the graph tests feed the graph types through their public `cells` input, "a source node in
  the config that the test writes frames into each tick", so E4's writes into inner ports end.
- **Code**: an input of a graph type is a plan node whose element count comes from what feeds it, so its source must
  declare a count when the config loads. No built-in node is both: a `Reshape` with nothing wired has no count
  (the build refuses the connection), and a `literal` stamps every pull as a new frame (`steps frame` would then
  step on every pull, not on every picture).
- **Resolved**: `tests/nodes/test_palette_graph.py` registers `TestPictureSource` (a `cells` setting fixes its
  count; it writes the last picture the test hands it, keeping that picture's timestamp), as
  `tests/nodes/test_reshape_node.py` registers a test source. Every picture reaches `hist` and `accent` through
  `cells`; outputs are read on the public ports (`Expansion.of_type`). E4's workaround is gone. `drift`, no longer a
  Palette output (J6), is tested on a HueSmooth of its own.
- **Cost**: one test-only node type in the registry while the tests run.

## E10. Palette split round 2 (J5): HueSlice's `slots` port declares its width, which `InputPortSpec` could not

- **Judge** (J5): HueSlice's `slots` input is "MatrixPayload with components=3, so a literal coerces"; doc rule 3
  says to declare the width "(`components`, or a type that fixes it)" so a wrong wire fails when the config loads.
- **Code**: `InputPortSpec` had no `components` (only `OutputPortSpec` does), so the interfaces commit declared
  `values_multiple_of=3` and regrouped the values with `reshape(-1, 3)`. A 3 x 1 literal built and was read as one
  slot: the regrouping E6 leaves to `Reshape`.
- **Resolved** (review fix pass): `InputPortSpec` gains `components` (a plain matrix port's width; a known other
  width is refused at load with `COMPONENTS`, a buffered frame is that wide) and `known_components`, the one
  place the builder, the count resolver, the router and the editor's view read a port's width. HueSlice declares
  `components=3` and refuses a frame of another shape. In the same pass `InputPortSpec` refuses a tuple of classes
  where one is a subclass of another (rule 4: `(MatrixPayload, ColorPayload)` is `MatrixPayload`), and the twelve
  ports that declared one declare the base class alone.
- **Cost**: a new optional field on the input spec; a 3 x 1 or 1 x 4 slots source is now a load error.

## E11. Round 3 (interfaces): a node with `update_config` cannot ask to be rebuilt on a structural setting

- **Design** (round 3, §Proposed nodes): "Tuning settings are taken in place (`update_config`). Structural
  settings (`count`, `extras`, `columns`, `rows`) rebuild the node."
- **Code**: `ConfigSession.reload` (`src/rasl/config/reload.py`) hands every settings change of a node whose
  class defines `update_config` to that method; a class without it is rebuilt. A node cannot take some
  settings in place and ask to be rebuilt for others. `HueSlots` raises `ValueError` on a new `count`, which
  refuses the reload whole.
- **Resolved**: the stateless nodes (`SlotSum`, `SelectColumns`, `Shares`, `PadRows`, `HueColor`) define no
  `update_config`, so any change of theirs (`columns`, `rows`, `extras`) rebuilds them. `SlotPicker` takes
  `width`, `min_coverage` and `stickiness` in place and refuses a reload that changes `count`, `extras` or
  `circular` (`ValueError`), as `HueSlots` refuses a new `count` today.
- **Cost**: changing `count` on a running Palette still needs a restart (unchanged from today).

## E12. Round 3 (interfaces): `PadRows` keeps its input's type but not its count, which `same_as` could not express

- **Design** (round 3, PadRows): `out` keeps the input's type (`clone_payload_like`) and has `rows` more rows.
- **Code**: `rasl.graph.counts` gives a `same_as` output its input's count unless a fixed `count` wins; a node's
  `output_counts` hook is read only for outputs with neither, and `count_of` cannot join `same_as`. No node
  today has both `same_as` and an `output_counts` value for the same port.
- **Resolved** in slice 1: the precedence becomes fixed `count`, then the hook's count for that port (when not
  None), then `count_of` / `same_as`. `OutputPortSpec`'s docstring and the `counts` module docstring say so;
  `tests/graph/test_counts.py` gains a test. `PadRows` declares `same_as="input"` and returns R + `rows`.
- **Cost**: one more rule in the count resolver.

## E13. Round 3 (review dispositions): `_from_data` exists; it is the matrix type's coercion hook

- **Design** (round 3, disposition B P1-5): "`_from_data` does not exist; the hook is `coerce`
  (`signal/payload.py`), and the outline now names it."
- **Code**: `FramePayload.coerce` (`src/rasl/signal/payload.py`) is the port's entry; `MatrixPayload.coerce`
  (`src/rasl/signal/matrix.py`) checks the width and calls `_from_data`, which a matrix type overrides to check
  its invariant (`HueTablePayload._from_data` raises `PayloadCoercionError`).
- **Resolved** in slice 3: "Designing a payload type" and the payload-types skill name both: `coerce` for a
  type outside the matrix chain, `_from_data` for a matrix type with an invariant.
- **Cost**: none.

## E14. Round 3 (slice 1): a graph type's input does not carry its inner ports' width check to load time

- **Errata E10 / old HueSlice node test**: HueSlice's `slots` declares `components=3`, so "a 3 x 1 or 1 x 4
  slots source is now a load error".
- **Code**: `HueSlice` is now a graph type. Its `slots` input is a `GraphInputNode`, whose output passes on what
  feeds it (`same_as="in"`); `GraphBuilder._check_pass_through_types` checks a pass-through's type but not its
  width ("a pass-through's width follows its input, unknown here"), so the inner `SlotSum.slots` and
  `HueColor.slots` (`components=3`) never see the literal's width when the config loads.
- **Resolved** in slice 1, without touching the builder (not this slice's files): `SlotSum` and `HueColor` alone
  still refuse a slots source of another width at load (tested); through `HueSlice` the config loads and
  `SlotSum` refuses every frame (`ValueError`, logged by the runtime), so no output is ever written (tested in
  `test_hue_slice_graph.py`). The class fix, carrying a known source width through pass-through outputs in the
  builder's width check, is left for its own bead.
- **Cost**: a wrong-width slots literal into `HueSlice` (or any graph type input) fails silently at run time
  instead of on its `connect` line.

## E15. Round 3 (slice 2): a score made by `Math` crosses a port in float32, so an exact tie can break otherwise than a577c2b

- **Slice page** (round 3, slice 2): "the HueSlots node is replaced by `graph HueSlots` ... The decisions match
  a577c2b exactly"; "a new test of 16 equal hues 22.5 degrees apart at width 22/360, whose expected slots are
  recorded from a577c2b's HueSlots"; B13: "A flip means STOP and write an erratum; never loosen the tolerance and
  never special-case."
- **Code**: a577c2b scored each row in float64 (`n + vividness x chroma / 0.2` from the float32 table). The graph
  scores it with three `Math` nodes, and every `MatrixPayload` is float32 (`src/rasl/signal/matrix.py` casts its
  data), so the score reaches `SlotPicker.score` rounded to float32 whatever `Math` computes in. Window scores
  that differ by about 2e-9 in float64 become equal in float32, and `pick`'s tie-break (the triangle term, then
  the lowest bin) then orders them differently.
- **Measured**: 16 equal hues 22.5 degrees apart (9 cells each), `count 16`, default vividness 1: a577c2b ranks
  the windows at 67, 337, 157 degrees (scores 0.0875000250525773, 0.0875000250525773, 0.0875000227242708); the
  graph sees all three as 0.0875000208616257 and ranks 67, 157, 337, so rows 3 and 4 swap
  (`test_sixteen_equal_hues_22_5_degrees_apart_take_the_slots_a577c2b_took[count 16]` fails). At vividness 0
  (`count 64`, the case the old test used) the score is `n` alone, exact in float32, and the slots match. The
  parity run (`palette_parity.py compare`, P1-P9 at 40, 60, 100 Hz) passes: identical decisions on every pull,
  shares within 3e-8, colours within 6e-7. Every other ported behaviour and all of B1-B12 pass.
- **Not resolved** (slice 2 stopped here, work saved on `wip/round3-2`). Options for the owner of the design:
  (a) accept float32 scores: re-record the 16-hue `count 16` slots from the graph and restate "match a577c2b
  exactly" as "on the parity scenarios; an exact float64 tie may break otherwise"; (b) keep float64 scores:
  `SlotPicker` takes the score's parts (n, chroma, a vividness setting) itself, which undoes the generic score
  input and changes frozen ports and settings; (c) float64 matrices, a change to the payload type far outside this
  slice. (a) costs only the claim; ties this exact need equal hues of equal cells.
- **Resolved** (option a, chosen by the orchestrator; frozen ports and payload precision unchanged): the 16-hue
  `count 16` slots are re-recorded from the graph, and the claim is restated as "decisions match a577c2b on the
  parity scenarios P1-P9; an exact score tie may break differently because scores cross a float32 port". The
  re-recording shows two swapped pairs, not one: rows 3 and 4 (157 and 337 degrees) and rows 9 and 10 (112 and 269
  degrees). The `count 64, vividness 0` case stays recorded from a577c2b.

## E16. Round 3 (slice 3): Palette's tick costs about 0.45 ms, not 0.15 ms

- **Slice page** (round 3, slice 3): "Palette is now about 21 nodes, about 0.15 ms per tick; use the figures
  slice 2 measured."
- **Code**: slice 2 recorded no per-tick figure (its timing test bounds the decision alone: histogram under
  0.5 ms, slots and slice under 0.7 ms at count 4). Measured for slice 3 through the runtime (`ticking`, one
  `Palette` on a 144-cell picture, 2000 ticks, median, a development Mac): 21 working nodes and 7 graph inputs;
  about 0.45 ms a tick with a new picture every tick, about 0.27 ms with a still one.
- **Resolved**: the "Designing a node" cost note gives the measured figures (under 3% of a 60 Hz frame).
- **Cost**: none; the claim was a design estimate.

## E17. Round 3 (slice 3): the C3 probe cannot be caught by the C3 check

- **Slice page** (round 3, slice 3, C3): "`rg -n "degree" ...` finds no degree used as the unit ... Probe: put
  `slice_width 22;` back in an example; the rg check flags it."
- **Code**: `slice_width 22;` holds no word "degree", so the rg check passes with it. What catches it is the
  docs example's test: `SlotPicker`'s `width` is at most 1/3, so `test_the_docs_hue_slots_example_builds` fails
  (probe run).
- **Resolved**: C3 is checked by the rg (every remaining "degree" is a conversion beside a turn value, or the
  warning that an old slots row in degrees counts nothing), and the probe is caught by the example test.
- **Cost**: none.

## E18. Round 3 (CI): the exact-slot fixtures put cells on hue bin edges, where the CPU's float32 maths picks the bin

- **Slice page** (round 3, slice 2): "a new test of 16 equal hues 22.5 degrees apart at width 22/360, whose
  expected slots are recorded from a577c2b's HueSlots"; B10: the HueSlots graph's slots "equal values recorded
  from a577c2b on three pictures" (one of them the sunset, hue 20 to 90 degrees).
- **Code**: both fixtures put cells exactly on whole degrees: the 16 hues at 0, 22.5, 45, ... degrees (half of them
  on an edge), the sunset's first and last cells at 20 and 90 degrees (measured 20.00002). The picture crosses a
  float32 OKLab conversion, so such a cell falls in either bin by a last bit, and that bit depends on the CPU
  (numpy picks its float32 kernels by CPU). One cell moved shifts a window sum by 1/144, far more than the
  sunset's 6.5e-4 margin between windows. CI's Linux runners failed the sunset and both 16-hue cases on one leg
  and passed them on the other (PR 29, runs 47624430063 and 47625145500); the development Mac passed them. And at
  `count 16` the score adds chroma, whose last float32 bits order the tied windows (E15): that order is noise
  wherever the cells sit.
- **Resolved**: the sunset fixture is 141 cells 0.5 degrees apart from 20.25 degrees and the 16 hues start at
  0.25 degrees, so every cell sits a quarter degree from an edge; a test per fixture checks every coloured cell
  is over 0.01 degrees from one (`_edge_gap`). Re-recorded from a577c2b's HueSlots node (the parity tree): the
  sunset's slots are unchanged (31, 53, 75, 97 degrees), the 16 hues' are 0, 22, 45, 67, 90, ... 337. `count 64,
  vividness 0` is compared row by row; `count 16` is compared as a set (each hue takes one window, in any row).
- **Cost**: the `count 16` case no longer pins which tied window takes which row; nothing in the product changed.

## E19. Round 3 (verification): the fade-to-black gate is not a577c2b's, and P7 never reaches it

- **Design** (round 3, §interfaces and §gate): `pick` returns `[]` "when the sum of cover <= PART_EPS (today's lit
  gate: cover holds every row but dark)"; "A fade-to-black test: the slots empty when a577c2b's do (lit ≤ 1e-6)".
  Slice 2 freezes "Return [] when cover.sum() ≤ PART_EPS"; slice 1's A21 requires that in P7 "the slots empty on
  exactly the pulls the baseline's do".
- **Code**: `pick` follows slice 2. a577c2b's gate was `1 - dark > PART_EPS`, with `dark` read in float32, and
  then each window needed cover over 1e-9. The two are not the same gate: in float32, `1 - dark` stops at about
  1.19e-6 on a long smoothed fade, while the lit rows keep shrinking. Measured by verification (Palette count 4,
  the sunset scaled by max(0, 1 - k/80), 30 s, smoothing 1 s): at 40 Hz the graph empties the slots at pull 442
  and a577c2b at pull 679 (about 5.9 s later); at 100 Hz, pulls 1105 and 1103; with smoothing 0 both agree. P7
  lasts 3 s, so neither tree empties its slots in it and "slots empty on 0 pulls in both" passes without testing
  the gate. The lit part left at that point is about 1e-6, so the lights do not differ; the exported slots do.
- **Not resolved**: the frozen gate stays (a frozen page changes by a re-cut, not here). For the owner of the
  design: (a) keep the new gate as intended (it is the sounder one: a577c2b's could stall above PART_EPS) and
  lengthen P7 until the slots empty, with the pass rule restated; or (b) restore a577c2b's gate, which needs the
  dark row (or a lit signal) wired into SlotPicker. The PR's parity claim says P7 does not reach the gate.
- **Cost**: until decided, the parity claim covers the fade only up to 3 s.
- **Resolved** (option b, chosen by the orchestrator: Palette's measured behaviour must not change): `SlotPicker`
  takes an optional generic `part` input (1 x 1, the part of the whole its rows stand for when measured
  elsewhere); connected, it is held to `PART_EPS` in place of the cover's sum (`bins.pick(part=...)`). The
  `HueSlots` graph feeds it the lit part, `Math lit { operation subtract; constant_a 1; }` on the dark row's `n`,
  which in float32 is exactly a577c2b's `1 - dark`. Measured: on the 40 Hz fade the dark row stalls at
  1 - 1.19e-6, so neither tree's lit gate fires and both empty when no window holds over 1e-9; the frozen gate
  emptied at pull 442 instead of 679. P7 now lasts 20 s; the baseline was re-recorded from the a577c2b tree, and
  the parity run passes with the slots first empty on the same pull in both (679, 665, 1103 at 40, 60, 100 Hz).
  Tested by `test_a_fade_to_black_keeps_its_slots_while_the_lit_part_is_over_part_eps`.

- **E14 resolved** (round 3 fix pass, orchestrator's decision): the class fix is in the builder. After the counts
  resolve, `GraphBuilder._check_pass_through_widths` checks every edge from a pass-through output (a graph type's
  input, `Smooth`, `PadRows`, ...) with the width the counts carried through it (`CountResolver.components`),
  as `connect` checks a declared source's. A width that came in through graph-type inputs is refused on the edge
  that fed the outermost one: the config's own `connect` line (`Component mismatch: meter.out emits 1 columns,
  passed on by graph input slice/slots, but slice/sums.slots takes rows of 3`). Tested in `test_build.py`
  (`TestAWidthThroughAGraphTypeInput`, one and two graph-type inputs deep) and `test_hue_slice_graph.py`. Knock-on:
  a plain 1-wide matrix through `Smooth` into a color port, which loaded and failed on its first frame since
  6e890e4, is now refused at load (`test_types.py`).

## E20. PaletteString easing (2026-12-08): `level` is not OKLab, and the easing slows the scene-cut target

- **Brief**: "`level`'s output is OKLab (HueSlice colors are color:oklab, Lift, Allocate passes type, Math
  multiplies by brightness)"; insert `node Smooth ease { smooth_period 300ms; connect level input; }` between
  `level` and `lit`.
- **Code**: `Lift` turns HueSlice's OKLab into sRGB (`OutputPortSpec(RgbColorPayload)`, `nodes/color/lift.py:85`,
  written at :105); `Allocate` keeps that type (`same_as="colors"`, `nodes/effects/allocate.py:122`, written with
  `clone_payload_like` at :205); `Math` writes a plain `MatrixPayload` (`nodes/effects/math.py:73`, written at
  :127). So `level` is a plain matrix holding sRGB values times the brightness, which `Color lit rgb` reads back as
  sRGB. A Smooth wired to `level` would fade in sRGB, and `Color lab oklab` on `level` would take the sRGB values
  as OKLab (a plain matrix is taken as the target model, `nodes/color/color_node.py`, `pull`).
- **Resolved**: `level` → `Color srgb rgb` (reads the plain matrix as the sRGB it holds) → `Color lab oklab` →
  `Smooth ease` → `Color lit rgb`. The brightness stays multiplied in sRGB, before the fade, as before; the fade
  then eases brightness changes too, in OKLab. Tested by
  `test_a_light_given_a_new_colour_eases_there_in_oklab_by_the_pull_time` (a mutation that fades in sRGB fails it).
- **Cost, not resolved here**: PR 29's body states "Scene cut: time to move 90% of lights ... at most 0.25 s".
  With the default `easing 300ms` that is 0.30, 0.35 and 0.32 s at 40, 60 and 100 Hz (half the lights at 0.28
  to 0.29 s); with `easing 0ms`, 0.15 to 0.18 s as before. The scene-cut tests now set `easing 0ms` (they time
  the palette); docs/nodes.md states the added time. Whether the 0.25 s target binds the eased output is the
  owner's call.

## E21. PR 29 review (2026-12-08): supersedes E20; E11's rebuild now exists

- **Supersedes E20.** E20 describes a design that did not ship. As shipped: `Lift` keeps its input's model
  (`OutputPortSpec(ColorPayload, same_as="input")`, `nodes/color/lift.py`) and takes a `level` input; HueSlice's
  OKLab goes through `Lift level` → `Allocate place` → `Smooth ease` with no `Color` node anywhere in
  `PaletteString` (`config/shipped/palette.conf`); the fade is in OKLab; the default `easing` is 100 ms (owner's
  choice), not 300 ms. E20's 300 ms figures no longer hold.
- **Scene cut, at the shipped 100 ms** (`test_a_scene_cut_shows_on_the_lights_within_a_quarter_second_and_arrives_within_half_a_second`):
  the 0.25 s target counts a light once it is visibly on its way (lit, hue more than 40 degrees from the old
  one), about half way through the fade: 90% at 0.20 / 0.23 / 0.20 s at 40 / 60 / 100 Hz. Arrival (90% within
  0.05 OKLab of their colour) is 0.38 / 0.42 / 0.39 s; with `easing 0ms` both are 0.15 / 0.18 / 0.15 s. The
  test asserts on-the-way within 0.25 s and arrival within 0.45 s; docs/nodes.md states both.
- **E11, resolved**: a node lists the settings it cannot take in place in `restart_on_change`
  (`graph/node/base.py`); `ConfigSession.reload` compares their validated old and new values and restarts the
  node when one changed, so `update_config` never sees it (`SlotPicker`: `count`, `extras`, `circular`;
  `Allocate`: `count`, `seed`; `Bands`: `count`). Before, the node raised from `update_config`, the runtime only
  logged it, and the session committed the new config as applied while the old node ran on. Tested by
  `TestRestartOnChange` (`tests/config/test_reload.py`).

## E22. Graph-owned clocks, slice S5 (2026-12-18): "load linear" cannot pass inside S5's owned files

- **Criterion 2** (`rasl-app/tests/load_cost.rs`, 2000 nested graphs <= 2.5 x 1000) measures 2.60, 2.65, 2.60
  (release, medians of 7) after S5's expansion and checks are linear. Callgrind on the load names two quadratics
  outside S5's files (`expand.rs`, `structure.rs`):
  - `v2/rasl-config/src/load.rs:228-256` `Columns::position` counts characters from the start of the file for
    every span (`chars(0..offset)`): O(spans x file bytes). 73% of a 2000-type chain's load, 16% of the
    test's shape at 4000.
  - `v2/rasl-graph/src/plan.rs:230` `ExecutionPlan::wiring` scans every node and edge per call, and
    `v2/rasl-config/src/build.rs:157` calls it once per node: O(nodes x edges), 20% at 4000.
- **Depth is not linear in bytes**: a plan id spells its whole path (`String`), so a chain of n nested types
  holds O(n^2) bytes of ids (and `NodeOfType::inner` repeats the ids below each level). A 1000/2000-deep chain
  loads 3.19x; expansion alone 4.3x per doubling. Linear load at any depth needs a shared path
  representation: a public type change S5's page forbids ("No public signature changes").
- Needed: the owner of `load.rs` and `plan.rs`/`build.rs` to make both linear (a line-start index per file; a
  wiring index built once), and a decision on whether "load linear in the number of graphs" covers depth.
- **Point 1 resolved** (PR 49 review fix round, 2026-12-18): `Columns` indexes each file's line starts once
  (`load.rs`), and `ExecutionPlan` indexes each node's wiring once (`plan.rs`; `wiring` is a lookup). Two more
  quadratics the profile then showed are gone too: `GraphBuilder` kept every edge in one list and scanned it on
  each connect (now indexed by target port, `builder.rs`), and `Smooth`'s plan warning scanned every edge per node
  (now only for a node with smoothing off). `load_cost` (release, medians of 7): 2.54 before, 2.17-2.26 after.
- **Point 2 deferred**: the O(n^2) path-id bytes of a deep chain of types stay as they are; whether "load
  linear" covers depth is still open.
- **Point 2 resolved** (rasl-5u93, 2026-12-18): a deep chain with a node per level loaded in cubic time, not
  just quadratic bytes (1000 deep 4.1 s, 2000 deep 32 s, 4000 out of memory): `NodeOfType::inner` copied every
  id below each level (now a range into `Expansion::nodes`), the builder walked upstream once per pass-through
  edge to find type loops (now strongly connected components, once per pass), and `connect_lines` re-scanned
  every edge in a pass per level of inputs (now each waiting line is taken in its pass order from a heap).
  1000 deep now 0.28 s. The owner accepted the rest growing with id length ("Accept, keep path names");
  `tools/cost_check.py` holds twice the depth to at most 4x the instructions in CI.

## E23. Editor API slices 3a and 6a (2026-12-18): gaps in interfaces-draft.md (draft 3)

Found while implementing 3a (reload in rasl-config) and 6a (rasl-preview). Code follows the
convention-consistent choice; each point needs a decision before the page is frozen.

- **RateError has no ReloadProblem variant.** A reloaded plan whose clock rates fail
  (`RateError`) is reported as `ReloadProblem::Config(ConfigError::new(msg, 0, None))`, an
  unplaced config error (`reload/task.rs`). The page should name a variant or say this.
- **The reload task needs the running plan and nodes.** The page's `ReloadTask::new(started,
  handle, events)` takes a `Started`; nothing says who builds it. `Engine::started` and
  `Engine::next_plan` were added in rasl-app (not on the page); `plan_update` and
  `needs_restart` tests stay in rasl-app because they need an `Engine`.
- **Changes::subscribe with no writers.** Unspecified; under `Changes::fixed` (`--no-watch`)
  a subscription yields nothing (first `next` is `None`), as Python's `configChanged` without
  a watched config; STATUS is still read through `Changes::status`.
- **File check first look gives no event.** A write that lands before the file check's first
  look is never seen as SAVED (it becomes the baseline). Tests wait one `INTERVAL` before
  writing; knobly's watch (3e/K1) closes this. A timer standing in for an event (rules:global).
- **Mailbox relay close race (fixed).** `BellRelay::run` returned on close without waking a
  reader marked just before it; the handoff's relayed bell needed it, so it now wakes once more.
- **Seek cut may fail to rebuild** if an output count was inferred from a dropped downstream
  node; the page says the cut always rebuilds. Not seen in tests; it would surface as
  `PreviewError::Config`.
- **set_idle_priority is not tested** (needs Linux privileges to observe `SCHED_IDLE` reliably);
  the worker logs and continues when it fails.
- **Visibility.** `Load::paths`, `PreviewRequest::base` and `outputs` are `pub(crate)`; the page
  lists them as public.

Fix-up after the PR 52 review (2026-12-18; review 6405293243). Each changes what the page says:

- **A panic in a preview job no longer stops the worker.** The worker catches it per job
  (`catch_unwind`) and answers the new `PreviewError::Panicked { message }`; the next job runs
  as usual. `WorkerStopped` now means only that the worker thread ended (its executor could
  not be built). The page's preview test row ("every later submit, `WorkerStopped`") is
  replaced.
- **`FilesWriter::unreadable` sends STATUS** with `files: None` (a STATUS mid-stream, as after
  a lag), instead of "no event of its own": the system page has no event for the files
  version alone becoming null, and STATUS is its whole-picture event. The reload task's
  RELOAD_FAILED with `files: null` still follows, as the system page says. The page's
  maintenance risk "between `FilesWriter::unreadable` and its RELOAD_FAILED" is gone.
  Rejected: RELOAD_FAILED from the watch side at once (two writers of `last_reload`, and a
  reload still in flight could then end it as ok while the root is unreadable).
- **SUPERSEDED is sent from 3a, not 3d** (`FilesWriter::superseded`, the page's 3d
  signature). `WatchThread::hand_over` puts the load in the slot, then sends SUPERSEDED for
  the version it pushed out, then the load's own SAVED (or STATUS), all under the publisher's
  lock (`FilesWriter::hand_over`, crate-private): the system page's order ("SUPERSEDED files
  v7; then v8's own events"), and the reload task cannot report the new load first. A load
  given straight back because the reload task has ended is SUPERSEDED too (never applied),
  after its SAVED's place: SUPERSEDED v8 then SAVED v8, at shutdown only.
- **The restart baseline moves only on a load that ran**, and `config_change_needs_restart`
  is logged after RELOADED (3d's NEEDS_RESTART goes there), not before the outcome.
- **`configChanged.version` is always the files version** the subscription has seen (STATUS,
  SAVED), never RELOADED's running version. Left as before: SAVED alone yields no
  `configChanged`, where Python's poll yields on every files version change.
- **`HandoffWriter::put` when the reader is dropped during the put** gives back the value it
  pushed out and drops its own (the page: "gives `value` straight back"); before, the
  pushed-out value was dropped, so a superseded preview job answered `WorkerStopped`.
- **The runtime's stop no longer polls.** `BellRinger` (a thread waking the relay every 1 ms
  during `stop_nodes`) is deleted. `Bell::wake_at_once()` (new, rasl-graph) returns a guard
  under which every mark wakes its reader at once; `stop_nodes` holds it (the show is not
  running then). Cost on the show thread: `mark`'s store is now `SeqCst` and it adds one
  `SeqCst` load (still wait-free, no system call).
- **The relay close-race wake is tested** through a private hook (`BellRelay::run_with`).

## E24. Editor API slice 3e (2026-12-18): knobly's watch replaces the file check

knobly main 6d243f9 (PR 27) meets K1 to K4: the first event is the first load; `WatchHandle`
(`Send + Sync`) has `check()`, which loads a changed answer at once without the second look;
`WatchEvent` and `DocumentGraph` are `Send + Sync`, and a watch's version equals a plain
load's (tested); without notices a change loads once two looks agree. E23's first-look gap
is closed (a test that a probe showed timing out under the file check). Where 3e differs
from interfaces-draft.md (draft 3), each needing a word before the page is frozen:

- **Not knobly's callback form.** The page says "the knobly callback calls `hand_over`".
  `watch_each` hands its listener every event, the first too, but the composition root needs
  the first before Applying exists (`Started` is built from it). rasl-config takes the first
  with `Watch::next` (`watch_files`) and runs the rest on a thread of its own
  (`ConfigWatch::feed`, a loop like `watch_each`'s). At exit `Watching::close` closes the
  watch without joining that thread; dropping `Watching` (the tests) closes and joins it.
- **`FilesVersion` is knobly's `graph.version`**, as the page planned: the sha-256 of every
  question the load asked its source and the answer (each read's path and text, each
  include's resolved paths), no longer Python's sha-256 of path and text. Same form (64 hex
  digits), different value from Python's for the same files; it now changes exactly when the
  watch sends a new load. `sha2` is gone.
- **`Load` lost `paths`, `Engine` lost `documents`**: only the file check read them.
  `Engine::of_load(path, load)` is new (the page has only `Engine::load`).
- **The watch adapter names knobly** in `rasl-config/src/reload/watch.rs`, beside `load.rs`;
  `Load::of_files` is the one place a load of files on disk becomes a `Load` (plain or
  watched), and it classifies a root that does not exist as `NotFound`.
- **Cost: a thread blocked on a hung share is left behind at exit.** knobly reads the files
  at each look, so the watch thread can block in a read on a hung network share; exit
  closes the watch and does not wait for it (`Watching::close`), and the process ends
  with it still blocked. Its load, if it ever finishes, is not handed over.
- **A fault on the watch thread.** A panic while handling one event is logged at error
  (`config_watch_event_failed`) and the next event is fed. A panic in knobly's watch ends
  it: logged at error (`config_watch_stopped`), and STATUS `watching` becomes `None` and
  is sent (`FilesWriter::stopped`, a second writer of that field, the watch side's); the
  editor's `configGraph` then answers null, as for `--no-watch`.
- **A first event of a kind rasl does not know** (knobly's `WatchEvent` is
  `#[non_exhaustive]`) is an unreadable config naming the kind, so startup fails rather
  than waits; a later one is skipped with a warning. Untested: no such kind can be built
  outside knobly.
- **Look-now (K2) is tested in rasl-config's own tests** (`src/reload/watch/tests.rs`),
  through a crate-private `watch_files_with` and a look once an hour, so only `look_now`
  makes a save seen (a probe that made `look_now` do nothing failed all three). rasl-app's
  `tests/reload.rs` still watches with the default 0.5 s look.
- **File notices are off.** knobly's optional `watch` feature (notify) is not enabled: the
  share the config lives on sends none, and knobly's 0.5 s look is the design's one timer.

## E25. Editor API slices 3b and 3c (2026-12-18): where interfaces-3bc.md (draft 2) differs from what was built

Q1 is built as option B; `HELD_EASES` in `rasl-runtime/src/settle.rs` is the one place it is
chosen (`HeldEases::LatestUpdate` is option A; a probe switching it settled the B test's
second update at 2.625 s instead of 11.125 s). Where the build differs from the page:

- **The Waveform report test is in rasl-app** (`tests/reload.rs`), not
  `rasl-runtime/tests/update.rs`: rasl-runtime cannot depend on rasl-nodes. The runtime test
  uses probe node types for in place and restarted.
- **A literal edit is reported `restarted`**, as the runtime applied it (3b's "as the runtime
  applied it"); two 3a-era tests expected `updated_in_place` and now expect `restarted`.
- **The page's no-spin test cannot fail.** "A second task on the same current-thread runtime
  keeps making progress" holds even beside a reload task spinning on `settled() == None`:
  tokio's cooperative budget makes the spinning `select!` yield (a probe removing the guard
  passed it). Built instead: on a paused clock, an hour's sleep ends only while every task
  waits (`once_the_runtime_is_dropped_the_reload_task_waits_idle`; the probe hangs it).
  rasl-config's tokio dev-dependency gains `test-util`.
- **The page's backstop test cannot pass.** A control side with nothing else to do wakes on
  its 100 ms backstop by design, so "backstop wake-ups stay 0 between the swap and the reply"
  fails with a correct reply path. Built: a test-only count of settled replies taken after a
  backstop wait ran out (`Shared::settled_by_backstop`), with the control side's `select!`
  biased so a reply in when the wait ends counts as waking it. A probe that dropped the reply's
  mailbox mark made it 3.
- **`Live::from_update` is not added.** `ShowClocks` keeps one scalar, `release_ends_at`,
  raised only in `ShowClocks::swap` where an update's removal starts a release; `feed` never
  touches it, so no flag is needed. It carries no generation: under option A it would need one.
- **`Settle` has six scalars**: `last_wall` too, for `shown_until = now.max(last tick's wall
  time)`, since a hand-ticked run's wall time need not be its clock's.
- **Two time bases.** Fades and clock eases are judged in tick time (`TickContext::t`:
  `FadeSet::holds_settle(t, judged)`, `UpdateEases::ends_at`); nodes and sinks in
  `wall_time` (`last_invoke_time`, `ease_ends_by`), as the page's names suggest.
- **`ClockControl::end_run(shown, now, generation)`** also takes the generation, since it may
  commit.
- **The control side publishes with `send_if_modified`**, never going back, not `send_replace`.
- **`assert_fades` needs `seconds` a positive multiple of its 0.25 s step and `base` to set
  the setting**; it panics naming either.
- **Not staged deterministically:** the reload task ignoring a settled reply for an older
  generation. The stale reply exists only when the show settles generation g while the task
  is applying g+1, an interleaving a test cannot force without a hook. Covered by an
  invariant test (each SETTLED names the RELOADED before it, once) over quick successive
  saves against a running show.

## E26. Editor API unit 5 (2026-12-18): the editor in Rust, and what it found outside its files

Unit 5 ports `configGraph`, `previewEdits`, `applyEdits` and `previewNode` (Python's
`edit.py`, `view.py`, `locks.py`, `editor_api.py`) to rasl-config and rasl-app, on knobly
4afbd91. Where it differs from the design pages, and what it found that is not its to fix:

- **The saved version.** The pages say `applyEdits` answers "ok with the new version".
  knobly's `graph.version` is fixed at load, and a save does not give the new one, so
  `ConfigEditor::apply` loads the files again and answers that load's version when it reads
  every changed file as saved; when something else wrote meanwhile it answers "" (no files
  have it), so the next batch made against it is a conflict, never a lost write. A knobly
  `save()` that returned the saved graph's version would remove the second load.
- **Authoring's look-now comes from the watch.** `Watching::authoring()` builds the
  Authoring with a closure over knobly's `WatchHandle::check`; the server holds an
  `Option<Authoring>` (None under `--no-watch`) set at the composition root. Nothing in the
  pages names where Authoring is built.
- **A third knobly module.** `written.rs` (the written graph, its handles, locks, the saved
  version) names knobly beside `load.rs` and `reload/watch.rs`; `view.rs` and `edit.rs` use
  its re-exports (and `knobly::Error` for text knobly refuses).
- **Reload restarts every graph type's input node** (rasl-config `reload/diff.rs`,
  `plan_update`: a graph input has no settings, so `running.settings.get(id)` is `None` and
  the node lands in `restarted`), even for unchanged files. Python's
  `test_renaming_rewrites_every_node_line_and_restarts_nothing` fails on it; the Rust port
  compares the rename's update with the update of unchanged files instead. Needs a fix in
  the reload stream.
- **cron's output declares a width of 1** (rasl-nodes `effects/cron.rs`: `.components(1)`),
  where Python's declares none, so `configGraph` shows `components: 1` for it, not null
  (`test_the_graph_as_written` asserts Rust's value, citing this).
- **Node settings errors are worded by serde** (`missing field \`level\``, `unknown variant`)
  where Python's are pydantic's (`level: Field required`, `Input should be`), and a missing
  field's `NodeConfigError::field` is `None`. The view finds a missing field in the message,
  as `parse_node_config` does for an unknown one; two view tests assert serde's words.
- **A colour model's name.** Python lists a payload class by the name registered first; Rust's
  registrations have no order, so `type_name` prefers the model's name (`color:srgb`, not
  `color:rgb`).
- **GET's operation name.** async-graphql reads `operation_name`, not `operationName`, from a
  GET URL; the CSRF check reads the same field execution does, so a named mutation by GET is
  still refused.
- **Not ported:** three `test_shipped.py::TestEdits` tests need a shipped file with nodes of
  its own or a monkeypatched lock rule (`v2/parity/test-map/unit5.exemptions.txt`); the
  editor's own shipped-file check (`changed_shipped`) behind the lock rule has no test that
  reaches it (a probe removing it survives).
- **Correction to "A third knobly module" (review follow-up):** `edit.rs` no longer names
  `knobly::Error` or `knobly::written::Variable`; `written.rs` re-exports them
  (`WrittenError`, `Variable`), so its header ("the editor's modules reach knobly ... only
  through the names this module gives") is true.
- **Concurrent `applyEdits` lost a write (review follow-up).** Two batches against one
  version could both pass the version check and both save, the later overwriting the earlier
  (a reviewer saw a node lost in 19 of 40 rounds). `Authoring` now holds one `Mutex` across
  load, version check, apply and save, shared by its clones, and `Watching::authoring()`
  hands out clones of one Authoring, so every writer in a run is the same one. Of two
  batches on one version, one saves and the other is a conflict
  (`concurrent_batches_on_one_version_save_one_and_refuse_the_other`). `ConfigEditor::apply`
  on its own is still unserialized (its doc says so); only tests call it directly. Python
  differs: its server applies batches on its one event loop, so it needs no lock.
- **The WebSocket is subscriptions-only and same-origin (review follow-up).** The Rust
  socket answers a query or mutation sent as `subscribe` with one error and runs nothing,
  and refuses with 403 an upgrade whose `Origin` names another host and port than `Host`
  (`null` or another scheme refused; no `Origin`, as from a non-browser client, is served).
  The web UI sends only its two subscriptions over the socket (`subscribe` in
  `js/packages/web/src/api.ts`), and `pnpm dev`'s proxy keeps `Host`, so neither changes for
  it. **Python differs on both:** strawberry 0.287.3's `graphql-transport-ws` handler runs a
  query or mutation sent as `subscribe` (`schema.execute`), and `app.py` checks no `Origin`,
  so a page on another site can open a socket to Python's server and run `applyEdits`. A
  reverse proxy that rewrites `Host` without the `Origin` would be refused by Rust's check.
- **Follow-ups, not filed as beads:** `bd` is installed, but this unit's agent may not create
  beads, so they wait here for the main session to file:
  1. Every reload restarts each graph type's input node (rasl-config `reload/diff.rs`,
     `plan_update`; above), pre-existing on alpha.
  2. `changed_shipped` (the editor's own shipped-file check behind the lock rule) is
     unreachable by tests (above).
  3. knobly's `save()` does not return the saved graph's version, so `ConfigEditor::apply`
     loads the files again for it (above).
  4. Python's server runs mutations over the WebSocket and checks no `Origin` (above).

## E27. Editor API unit 4, server half (2026-12-18): where units47/design.html's interfaces differ from what was built

- **The schema parity test.** The page keeps "today's schema otherwise" but adds types and
  fields Python's SDL (`v2/parity/schema.graphql`) lacks, and `rasl-app/tests/server.rs`
  required the two to be equal. The test now requires every Python type and member to be
  served unchanged, and the added types to be exactly the listed live ones
  (`test_the_schema_serves_all_of_pythons_and_adds_only_the_live_parts`).
- **Two `ClockSource`s.** `rasl_config::structure::ClockSource` already names a live rate
  input's source; the page's files-view `ClockSource` lives in `rasl_config::view` beside it.
  Same name, two meanings, distinct modules.
- **`ClockCommand` input and `counts` are not given.** Built as a oneof
  `{ setRate: { rate, seconds }, start: { seconds }, stop: { seconds } }` (seconds required)
  and `counts: NodeCounts` with `Counter` fields.
- **`NodeState` has no CREATED.** The runtime's `Created` (a node made, never started) is
  never what an event or snapshot reports; `nodeEvents` skips one rather than invent a value.
- **`NOT_FINITE` is nearly unreachable over GraphQL.** JSON and GraphQL's Float carry no NaN
  or infinity; the refusal stays for completeness (and the runtime test covers NaN).
- **`NOWHERE` "reaches one clock" is false for a node line in a type body.** Writing a
  nested node's rate where the files say nowhere writes the type's node line when the node
  sits in a type body, which moves every instance of that type.
- **`clock_sources(view)`** is a getter: the sources are computed with the view
  (`describe_config`), as the expansion knows where each rate came from.
- **Paused parent.** "A clock under a paused parent reports its own rate" needed a fix in
  `rasl-signal`'s `ClockSchedule::step`: its closed form derived the own rate as
  `time.rate / parent.rate`, which kept a stale value while the parent's rate was 0. It now
  reads the schedule's own rate (`own_rate_at`). Behaviour change on that path only.
- **"A command ends on a rollback"** is read as: a command held while an update waits is
  dropped by its rollback (never commanded); a command before the update survives the
  rollback (the show still runs it). The system page says the same.
- **Refusal moved from the log to the caller.** `RuntimeHandle::clock` checks the name and
  numbers against the clocks the control side holds now; `rasl-app/tests/reload.rs`'s test
  of the logged refusal became `a_command_for_a_graph_a_reload_removed_is_refused`.

## E28. Editor API unit 7 (2026-12-19): where units47/design.html and the system page differ from what was built

- **Q1 is moot.** The page recommended feature detection and a second (Python) path; the
  owner's answer (2026-12-18: "once we switch to rust, I dont see us going backwards to
  python, so dont waste cycles on backward compatibilty") made the editor Rust-only. The
  browser test now starts the Rust binary (`v2/target/release/rasl`, CI builds it in the
  "Web editor (browser)" job) instead of `uv run rasl`. Two of its expectations were
  Python's: the ConsoleSink row's summary (Rust node types have none: rasl-w7a1) and 18
  handles (Rust's Waveform has a third input, `cycle`: 19).
- **`previewFrames` shape.** The system page sketched `{ outcome: EditOutcome; outputs: {
  output, seekability, frames } }`. Built with that, plus `payloadType` per output (the
  strip needs it to draw a colour), `times`, and `stopped` (`TOO_LARGE`, `CANCELLED`,
  `FAILED`) with `reason`, for the service's errors that are not about the files. A request
  out of bounds (no outputs, too many samples, a span backwards) is a GraphQL error, not an
  answer. `graphType` is not taken: the preview service previews only the running graph's
  batches (rasl-zd1p).
- **`ReloadedEvent` carries no `generation`**, and STATUS no `watching`: both are
  runtime-internal; the page lists neither.
- **The nested graph's header control** (page: "▶ speed 0.5×" on the box) has play and pause
  only, as patchbay's Transport docs ask for a node header; the rate, the note and Keep are
  in the inspector's Clock section, and the note is the small control's tooltip.
- **Clock under a paused parent.** `Clock.rate` is the own rate (the page's rule), so a
  nested graph inside a paused show reads "running" (rasl-w7a4).
- **Keep for NOWHERE inside a type body** writes the type's node line (as E27 says), which
  moves every instance of the type, not one clock.
- **`configChanged` stays on the server**, unused by the UI, because the schema parity test
  requires Python's recorded schema (rasl-w7a2).

## E29. Presses as counts, units 1-3 (2026-12-19): where event-type draft-v3 differs from what was built

- **Where the source lives.** The page says a source is "carried on the frame". Built as a
  field of `RollingCounter` (the counter payload the frame carries): a `CountSource`
  (a process-unique `NonZeroU64`, `Copy`), issued only by `RollingCounter::start()`, the one
  way to make a count at 0, so a count that starts at 0 always has a new source by
  construction. `RollingCounter::new` takes a source and `Default` is gone (it could not name
  one). Frame metadata was the alternative: a string-keyed lookup per pull, and it would have
  changed sACN frames' metadata, which parity compares. `describe()` is unchanged (value and
  modulus), so traces are unchanged; `advanced_since` now refuses two sources (Rust only).
- **sACN's source is per receiver life, per universe.** The receiver keeps a universe's count
  until it closes (it never drops it when the universe goes idle), so the source is issued
  when the receiver first subscribes that universe and lasts the receiver's life; the page's
  "per universe when it opens" read either way.
- **`pressed` pushed and readable at every pull.** The page says pushed; the brief says readable
  at every pull from the node's start. Both: the node writes the shared count at its start
  (as `ControlledNode` writes its state at start) and after every press, and a pushed slot
  keeps its latest frame. Without the start write, a reload that restarts the button loses the
  first press after it (a probe that removed it failed three of the four tracer tests).
- **The press count holds its own share of the session.** `PressCount` (resource kind
  `homeassistant.press`, keyed by component, command topic and broker) takes a session lease
  inside its open and gives it back at its close, so it never depends on which node's entity
  lease outlives it.
- **CueStack has no section in docs/nodes.md or the README** (Rust only, never documented).
  The count rules for `go`, `back` and `halt` went into a new "Counts" section of
  docs/nodes.md; a full CueStack section is a follow-up.
- **The load error for a bool into `go`** reads "Type mismatch: night.out emits BoolPayload,
  but show.go does not accept it"; it does not suggest a `Rises`. A hint would be a change to
  the graph builder's messages, outside units 1-3.
- **No bead filed.** The brief asked for a child of rasl-5fe; the implementing agent may not
  create beads, and `bd` has no local database in this checkout. The main session files it.
- **Correction to "Where the source lives" (review follow-up, 2026-12-19):** "by
  construction" overstated it. `RollingCounter::new` is public and takes any source, so a
  count at 0 can be made with an old one; new counts are made with `RollingCounter::start()`,
  which issues a new source, and every owner calls it when its count starts at 0. The
  guarantee is the owners' use of `start()` (convention, held by their tests), not a type.
- **sACN's `count` is written at the node's start (review follow-up):** as `pressed` is, so a
  reader across a make-before-break restart keeps its source. The receiver keeps each
  universe's count as last delivered to its subscribers (it runs ahead of the accepted count
  by updates still pending or held for sync), and the node writes that after subscribing, so
  no later update is behind it and a reader never sees the count go backwards.
- **A moment before a reader's first pull of a source counts 0 (review follow-up):** by rule 3
  a first reading never fires, so a press between a reader's start, restart or rewiring and
  its first pull is in that reading. Kept; docs/nodes.md (Counts) and the doc comments name
  this one-pull window instead of "every press exactly once".
