---
name: color-theory
description: The theory behind turning a picture (a TV or screen sent as cells) into a palette and showing it on lights in rasl - what a good match is, the named rules with the value and setting of each and how sure it is, what was tried and rejected, a table for finding why lights look wrong, and the loop that changes the theory. This is the source of truth, and configs are made from it. Use before choosing or changing palette settings, when lights look grey, orange, off in hue, too red, too plain or unlike the picture, when comparing sample palettes, or when writing a config that takes its colors from a picture.
---

# From a picture to a palette on lights

This page owns the **theory**: what the lights should show for a given picture, and why. A config carries it out.
When the two disagree, either the config is out of date or the theory is wrong. Find out which, and fix this page
if it is the theory. A config may run ahead of this page only while it says so in writing.

[examples/picture_palette.conf](../../../examples/picture_palette.conf) is the whole theory as a config that loads,
with each rule's name beside the nodes that carry it. Start a new config from it, and change it with this page.

Three things live elsewhere:

- **How the nodes work:** [docs/nodes.md](../../../docs/nodes.md#bins-slots-and-hue-tables), from "Bins, slots and
  hue tables" to `PaletteString`.
- **One installation's values:** brightness, easing, light counts, and the correction of each kind of light. They
  belong in that installation's config.
- **How pictures are captured.** This page starts at the cells: full-range sRGB, black borders left out. Stretch
  limited-range video (16 to 235) first, or its blacks count as lit and its colors as paler than they are.

**The strategy is open.** The rules below reduce a picture to a few main colors at one brightness. On real lights
that was judged too uniform and too bright beside a richly textured screen. The goals now say so, but the rules have not been
replaced yet: see [the first open question](#open-questions). Until then, treat the rules marked
**in question** as what was last tried, not as what to build.

## What a good match is

Someone looks from the screen to the lights and sees the same palette. In order, when two of these pull apart:

1. **Same hues.** Each light shows a hue the picture has.
2. **Color over grey.** The colors the eye goes to are on the lights, even when most of the picture is grey.
3. **As varied as the picture.** The lights differ from each other as much as the colors on the screen do, in
   brightness as well as in hue. A richly textured picture gives richly varied lights, and a plain one gives plain
   lights. Red beside gold is red and gold, not orange. There are two exceptions: black is not a color to show, and
   grey does not become white lights.
4. **Natural amounts.** A color gets lights roughly by how much of the picture it is. Small ones may be helped, but
   never until they rival the main one.

Matching places is not a goal: a light does not stand for a spot on the screen.

*How sure:* each of the four comes from a look that was rejected by eye for breaking it. Their order is inferred:
looks that moved hues were turned down twice, although they showed more color. Where variety ranks against the
others is not known.

## The rules

A picture goes through these in order. Cite a rule by its name, in a config comment or a pull request.

**How sure** says what stands behind a rule:
- **judged**: a look was picked or rejected by eye because of this rule alone
- **bundled**: it came with other changes in a look that was picked, so the pick does not single it out
- **measured**: replayed from recorded pictures, never judged
- **assumed**: this value was never tried against another
- **in question**: judged on real lights as part of a look that fell short of goal 3

The evidence so far is one viewer, a few games and some film clips. Every pick was made on samples drawn from
replays. Nothing in this version has been judged on corrected lights.

| Rule | Value | Setting | How sure |
|---|---|---|---|
| `whole-picture` | every cell | `cells` into `Palette` | bundled |
| `fine-cells` | about 48 x 27 | the sender's grid | bundled, and measured |
| `grey-is-not-a-color` | 0.04 | `Palette` `min_saturation` | measured |
| `group-by-hue` | 0.08 turn | `Palette` `slice_width` | in question; was bundled, and measured |
| `rank-by-color` | 4 colors, by color alone | `Palette` `count 4`, `vividness 100000` | color over area: judged; so few colors: in question |
| `worth-showing` | 0.015 of the picture | `Palette` `min_coverage` | assumed |
| `hold-the-choice` | 1.5 | `Palette` `stickiness` | assumed |
| `keep-the-hue` | no change to any hue | nothing between `Palette`'s `colors` and the light | judged in part, see below |
| `grey-counts-little` | 0.05 of its share | a weight on the neutral slot's share | that grey counts less: judged; 0.05: assumed |
| `natural-amounts` | at most 0.4 of the picture | `Math` `min` on the shares | judged, for a few colors |
| `one-color-per-light` | no mixing | `Lift`, then `Allocate` | not mixing: bundled, and measured; drawing from so few: in question |
| `one-level` | every color equally bright | one `level` into `Lift` | in question |
| `dark-dims` | by up to 0.3 | that `level`, and no off row | assumed |
| `follow-the-picture` | by installation | `Palette` `smoothing`, or a `Smooth` on the cells | assumed |

Several values differ from `Palette`'s defaults on purpose. The defaults rank partly by area.

### Reading the picture

**`whole-picture`.** Take colors from the whole screen, not from a few regions. A few big regions are averages, and
an average of a varied region is grey.

**`fine-cells`.** A cell is already an average, so what is smaller than a cell loses its color before any rule sees
it. Finer cells keep small vivid things: a red figure, a strip of sea. Measured on 24 stills, as how far the palette
is from the one picked from single pixels (OKLab x 100, where about 2 is visible): 2.4 at 16 x 9, 1.2 at 48 x 27,
0.6 at 160 x 90. (Mostly film frames, 6 colors, an earlier choice of settings.) Past 48 x 27 the gain is hard to see
and the traffic grows fast.

**`grey-is-not-a-color`.** Cells are dark (largest sRGB channel under 0.11), neutral or colored. A lit cell whose
OKLCH chroma is under `min_saturation` times its lightness is neutral. All neutral cells are one candidate, so greys
can't crowd out colors as many near-grey hues. Too high a limit loses real pale colors: 0.07 took a slate-blue sea
for grey. Too low, and capture noise gets a hue (0.02 is the floor).

### Choosing the colors

**`group-by-hue`.** Colors are grouped by hue only, whatever their lightness, because a light shows a hue and its
brightness is set later. Hues closer than `slice_width` become one color, so this width decides what gets averaged:

- Too wide blends neighbors. At 0.16 turn (58 degrees), red beside gold came out orange. In replays this was the
  largest part of a hue error that had been seen on real lights.
- Too narrow splits one surface in its shades into several colors, which use up the places.

**`rank-by-color`.** Rank hues by how much color they hold (the sum of chroma over their cells), not by area. A small
vivid patch beats a large dull one, which is how the eye picks. A large `vividness` makes area drop out of the
score. Narrower groups need more places, so count and width are chosen together.
**In question:** four colors were too few for a richly textured picture, and the hue gap below does not show it, because
it never asks how varied the lights are.
Mean hue gap on 8 game scenes, in degrees (smaller is closer; more colors lower it by themselves):

| Cells | 3 at 0.16 | 4 at 0.08 | 5 at 0.06 |
|---|---|---|---|
| 16 x 9 | 11.3 (with a lean to green) | 8.0 | not tried |
| 48 x 27 | 9.8 | **7.3, picked in samples** | 7.0, not shown to anyone yet |

**`worth-showing`.** A color must cover 1.5% of the picture. Below that it is a highlight or noise, and it would
come and go.

**`hold-the-choice`.** A shown color keeps its place until another one clearly beats it. Otherwise two near-equal
hues trade places on every frame.

**`keep-the-hue`.** Show the hue the picture has. Don't lean it toward what the eye "would call it".
The tempting case is foliage: dark yellow-green reads as green on a screen and as yellow once it is lit up.
Shifting it toward green moved grass and leaves 11 to 22 degrees. A strong version was rejected in samples as
plainly manipulated. A mild one was live in a look whose hues were judged "off", though averaging and uncorrected
lights had a part in that. This rule has a cost: see `one-level`.

### Giving the colors to lights

Use only `Palette`'s first `count` rows of `colors` and `shares`. The last row is its off row, which would turn lights
off for the dark part. Lit colors that won no place are left out, and the others share their lights (`uncounted
spread`).

**`grey-counts-little`.** Grey and white keep a twentieth of their share, and the colors get the rest. Keep it above
0, so that an all-grey picture still lights the lights.

**`natural-amounts`.** Shares follow area, with one help for small colors: none counts for more than 0.4 of the
picture before the shares are divided up. The cap is a trade between two failures:

- At 0.12 every color reaches the cap, so they all come out equal. Skin and browns, 10% of a green scene, got 46%
  of the lights.
- With no cap, one big color takes nearly everything, and a blue sea beside it all but disappears. That sample
  was shown and not picked.

**`one-color-per-light`.** Each light shows one of the colors, as many lights per color as its share, scattered.
Never blend colors to fill a light: blending is what turned lights grey. Light from scattered lights mixes in the
room anyway. Easing between two colors over time is fine, if it is short.

**`one-level`.** Every color is lit to the same level (its largest sRGB channel), so a small dark color shows as
clearly as a bright one. Hue and saturation stay, but lightness is lost, and some colors are named by it: **brown
lights up as orange, and olive as yellow**. So orange lights on a brown scene follow the theory, and are not a hue
error. **In question:** it also takes away every difference in brightness between one color and the next, which goal 3
asks for.

**`dark-dims`.** That level is the brightness of the picture's lit part, lowered as more of the picture is dark:

    level = brightness x (1 - 0.3 x dark), going to 0 over the last 5% of the picture that is lit

`brightness` and `dark` are `HueStats`' (`Palette` gives `brightness` too). 0.3 suits many small lights; a few room
lights may take 1. Scale in linear light (`Lift`), because scaling encoded values changes the color.

**`follow-the-picture`.** Something must average over time, or capture noise and cuts flicker. But the longer it is,
the more a short event is lost, and averaging cells mixes their colors as they change. Smoothing the hue table
(`Palette` `smoothing`, `response`) averages counts and mixes no color; smoothing the cells does mix. Nobody has
compared the two by eye.

### Where the theory stops

The result is a color **as it should look**. Making a given kind of light look that way is correction: its gamma, its
white point, a boost for lights that wash out. It comes after the palette, it is set per kind of light, and it
is judged against a known color, not against a film. Three consequences:

- A boost that makes up for weak lights is not a rule here. Don't raise saturation in the palette to fix a light.
- Before blaming a rule for a wrong hue, compare the color the palette picked with what the light was sent. A
  saturation boost followed by a gamma curve can move an orange by about 20 degrees.
- A rule judged only on uncorrected lights should be looked at again once they are corrected.

## Tried and rejected

| Tried | What was seen | Rule it led to |
|---|---|---|
| Averaging each region of the screen | muted, mostly white and grey | `whole-picture`, `rank-by-color` |
| Mixing several looks on each light | pale lights: it halves what color is left | `one-color-per-light` |
| Ranking partly by area | oranges and browns beside the main color took the places of the red, green and blue the eye goes to | `rank-by-color` |
| A cap of 0.12, so that small colors show | an unnatural amount of red | `natural-amounts` |
| Leaning dark yellow to green, and a stronger saturation in the palette | hues plainly manipulated | `keep-the-hue` |
| A few main colors (four), all at one brightness | too homogenous and too bright beside a richly textured screen, on real lights. The same look had been liked in samples | goal 3 |
| Three colors, 0.16 turn apart | hues off from the screen; reds next to gold turned orange | `group-by-hue` |

## Open questions

- **How to simplify a rich picture.** What is the general strategy for taking a rich composition of colors down to what
  the lights show? It is being worked out with samples, and this page records the one that is picked. Any candidate has
  to answer to every goal at once, and these findings still stand:
  - Averaging a region or blending looks gives grey.
  - Greys and browns, left to their area, crowd out the colors the eye goes to.
  - Small colors raised to equal the main one look unnatural.
  - Hues that are moved get noticed.
- **Pale but striking colors.** A mint-green explosion filling the middle of the screen shows as a few olive lights,
  and the earlier look with the lean to green caught it better. Probably it is pale, so it scores low by amount of
  color, and its hue is averaged with the foliage's. Smoothing may lose some of it too.
- **Five colors at 0.06.** It measured best on hue and fixes the sports scene below (3 degrees against 10). Nobody
  has seen it, its flicker is not checked, and one more color may not be variety enough.
- **Lit foliage.** With `keep-the-hue`, leaves look yellower on lights than on the screen. Is there a fix that keeps
  the hue?
- **Finer is not better everywhere.** In one sports scene the finer grid's hues were further off than the coarse
  one's. Probably small blue and orange areas win places, and all the grass is left with one averaged yellow.
- **Brown and olive.** If colors keep their own brightness, do they keep their names on a light?
- **Little evidence outside the scenes tried.** Faces, dark films and films with borders have not been judged.
- **The cap in dark pictures.** Shares are of the whole picture, so a mostly dark one never reaches the cap. Should
  they be of its lit part?

## When the lights look wrong

Work from the picture to the light and stop at the first stage that is wrong. Each stage is a node's output, which
the web UI previews and a `ConsoleSink` prints. For a scene that has passed, replay a recording of its cells.

| Seen | Look at | Likely rule |
|---|---|---|
| Too orange | `Palette` `slots`: one slot over both red and gold | `group-by-hue` |
| | the slot's `HueSlice` color: a dark brown | `one-level`, as designed |
| | the color is right there, and the light's levels are not | correction of the lights |
| Grey or white | `HueStats` `neutral` is high, and no slot holds a color | the picture is grey, or `grey-is-not-a-color` |
| | the slots hold colors | `grey-counts-little`, `one-color-per-light`, then correction |
| A color the eye goes to is missing | the hue table has it, and no slot does | `rank-by-color`, `group-by-hue` |
| | the hue table does not | `fine-cells`, `follow-the-picture` |
| Too much of one color | its share beside its part of the picture | `natural-amounts` |
| All alike, or flatter than the screen | how many slots hold a color, and the one `level` they share | `rank-by-color`, `one-level`: in question |
| Colors jump about | `slots` from one picture to the next | `hold-the-choice`, `follow-the-picture` |

## Changing the theory

1. **Write down what was seen**, in the viewer's own words, and the scene. Keep it apart from your explanation.
2. **Find the stage that causes it**, with the table above. If the picked color is right, it is correction, not
   theory.
3. **Name the rule it touches**, or write a new one. Change one rule per sample, or the pick does not say which
   change did it.
4. **Show samples.** One row per scene: the real picture, today's look, then each candidate under a short label.
   - Use scenes whose palettes clearly differ. Similar scenes hide a hue error.
   - Always include the scenes earlier looks failed on, and scenes the change could make worse.
   - Say what is simulated. Levels drawn on a screen are not the light a fixture gives, and a pick made on samples can
     fail on the lights.
5. **The viewer picks.** The measures below explain a pick and catch regressions. They never overrule the eye.
6. **Change this page and its example config**, in one pull request: the value, why, how sure, and the loser under
   "Tried and rejected".
7. **Then change the config**, in a pull request that names the rules and links that one. The config brings no value
   of its own for a setting in the table above.
8. **Look at the real lights.** Update "How sure", or start again at step 1.

Settings tried for samples are experiments. They become theory at step 6 and not before.

| Measure | What it tells |
|---|---|
| Mean hue gap, from the picture's colored cells to the nearest light, weighted by chroma | goal 1 |
| Share of lit lights that are near white, and the mean chroma of lit lights | goal 2 |
| None yet: how varied the lights are beside the picture's cells, in hue and in brightness | goal 3 |
| Each color's share of lights beside its share of the picture | goal 4 |
| Lights that change and change back within a second | flicker |
