---
name: color-theory
description: The theory behind turning a picture (a TV or screen sent as cells) into a palette and showing it on lights in rasl - what a good match is, the named rules (whole picture, finer cells, grey is not a color, group by hue, rank by amount of color, keep the hue, natural amounts, one color per light, dark dims), the value each rule recommends and the node setting that carries it, how sure each rule is, what was tried and rejected, and the loop that changes the theory. This skill is the source of truth and a config is made from it. Use before choosing or changing palette settings, when lights look grey, off in hue, too red, too plain or unlike the picture, when comparing sample palettes, or when writing a config that takes its colors from a picture.
---

# From a picture to a palette on lights

This page owns the **theory**: what the lights should show for a given picture, and why. A config carries it out.
When the two disagree, either the config is out of date or the theory is wrong. Find out which, and fix this page
first if it is the theory. Never tune a value in a config alone.

Three things live elsewhere:

- **How the nodes work:** [docs/nodes.md](../../../docs/nodes.md#bins-slots-and-hue-tables), from "Bins, slots and
  hue tables" to `PaletteString`.
- **One installation's values:** brightness, easing, light counts, and the correction of each kind of light. They
  belong in that installation's config.
- **How pictures are captured.** This page starts at the cells.

## What a good match is

Someone looks from the screen to the lights and sees the same palette. In order, when two of these pull apart:

1. **Same hues.** Each light shows a hue the picture has.
2. **Color over grey.** The colors the eye goes to are on the lights, even when most of the picture is grey.
3. **Distinct colors stay distinct.** Red beside gold is red and gold, not orange.
4. **Natural amounts.** A color gets lights roughly by how much of the picture it is. Small ones may be helped, but
   never until they rival the main one.

Matching places is not a goal: a light does not stand for a spot on the screen.

*How sure:* each of the four comes from a look that was rejected by eye for breaking it. Their order is inferred:
looks that moved hues were turned down twice, although they showed more color.

## The rules

A picture goes through these in order. Cite a rule by its name, in a config comment or a pull request.

**How sure** says what stands behind a rule:
- **judged**: a look was picked or rejected by eye because of it, on real lights or, where it says so, in samples
- **measured**: replayed from recorded pictures
- **assumed**: part of a look that was picked, but this value was never tried against another

| Rule | Value | Setting | How sure |
|---|---|---|---|
| `whole-picture` | every cell | `cells` into `Palette` | judged |
| `fine-cells` | about 48 x 27 | the sender's grid | judged, in samples |
| `grey-is-not-a-color` | 0.04 | `Palette` `min_saturation` | measured |
| `group-by-hue` | 0.08 turn | `Palette` `slice_width` | judged, in samples |
| `rank-by-color` | 4 colors, by color alone | `Palette` `count 4`, `vividness 100000` | judged, in samples |
| `worth-showing` | 0.015 of the picture | `Palette` `min_coverage` | assumed |
| `hold-the-choice` | 1.5 | `Palette` `stickiness` | assumed |
| `keep-the-hue` | no change to any hue | nothing between `HueSlice` and `Lift` | judged |
| `grey-counts-little` | 0.05 of its share | a weight on the neutral slot's share | assumed; the rule is judged, in samples |
| `natural-amounts` | at most 0.4 of the picture | `Math` `min` on the shares | judged, in samples |
| `one-color-per-light` | no mixing | `Lift`, then `Allocate` | judged |
| `dark-dims` | by installation | `HueStats` `dark` into `Lift`'s `level` | measured |

Several values differ from `Palette`'s defaults on purpose. The defaults rank partly by area.

### Reading the picture

**`whole-picture`.** Take colors from the whole screen, not from a few regions. A few big regions are averages, and
an average of a varied region is grey.

**`fine-cells`.** A cell is already an average, so what is smaller than a cell loses its color before any rule
sees it. Finer cells keep small vivid things: a red figure, a strip of sea. Measured on 24 stills, as how far the
palette is from the one picked from single pixels (OKLab x 100, where about 2 is visible): 2.4 at 16 x 9, 1.2 at
48 x 27, 0.6 at 160 x 90. Past 48 x 27 the gain is hard to see and the traffic grows fast.

**`grey-is-not-a-color`.** A lit cell whose OKLCH chroma is under `min_saturation` times its lightness is neutral.
All neutral cells are one candidate, so greys can't crowd out colors as many near-grey hues. Too high a limit
loses real pale colors: 0.07 took a slate-blue sea for grey. Too low, and capture noise gets a hue (0.02 is the floor).

### Choosing the colors

**`group-by-hue`.** Colors are grouped by hue only, whatever their lightness, because a light shows a hue and its
brightness is set later. Hues closer than `slice_width` become one color, so this width decides what gets averaged:

- Too wide blends neighbors. At 0.16 turn (58 degrees), red beside gold came out orange.
- Too narrow splits one surface in its shades into several colors, which use up the places.

**`rank-by-color`.** Rank hues by how much color they hold (the sum of chroma over their cells), not by area. A small
vivid patch beats a large dull one, which is how the eye picks. A large `vividness` makes area drop out of the
score. Four colors at the narrower width replaced three at 0.16: narrower groups need more places.

**`worth-showing`.** A color must cover 1.5% of the picture. Below that it is a highlight or noise, and it would
come and go.

**`hold-the-choice`.** A shown color keeps its place until another one clearly beats it. Otherwise two near-equal
hues trade places on every frame.

**`keep-the-hue`.** Show the hue the picture has. Don't lean it toward what the eye "would call it".
The tempting case is foliage: dark yellow-green reads as green on a screen and as yellow once it is lit up.
Shifting it toward green moved grass and leaves 11 to 22 degrees, in a look whose hues were then judged "off" on
the real lights. (Averaging too wide a group of hues was the larger part of that error.)

### Giving the colors to lights

**`grey-counts-little`.** Grey and white keep a twentieth of their share, and the colors get the rest. Keep it above 0,
so that an all-grey picture still lights the lights.

**`natural-amounts`.** Shares follow area, with one help for small colors: none counts for more than 0.4 of the
picture before the shares are divided up. The cap is a trade between two failures:

- At 0.12 every color reaches the cap, so they all come out equal. Skin and browns, 10% of a green scene, got 46%
  of the lights.
- With no cap, one big color takes nearly everything, and a blue sea beside it all but disappears. That sample
  was shown and not picked.

**`one-color-per-light`.** Each light shows one of the colors, as many lights per color as its share, scattered.
Never blend colors to fill a light: blending is what turned lights grey. Light from scattered lights mixes in the
room anyway. Easing between two colors over time is fine, if it is short.

**`dark-dims`.** Dark parts of the picture lower the lights' level. They are not a color, and
they turn no single light off. Scale brightness in linear light (`Lift`), because scaling encoded values changes
the color. A black picture turns everything off.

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
| Averaging each region's cells | muted, mostly white and grey | `whole-picture`, `rank-by-color` |
| Mixing several looks on each light | halves what color is left | `one-color-per-light` |
| Ranking partly by area | oranges and browns beside the main color took the places of the red, green and blue the eye goes to | `rank-by-color` |
| A cap of 0.12 | an unnatural amount of red | `natural-amounts` |
| Leaning dark yellow to green, and a stronger saturation in the palette | hues plainly manipulated | `keep-the-hue` |
| Three colors, 0.16 turn apart | hues off from the screen; reds next to gold turned orange | `group-by-hue` |

## Open questions

- **Short, bright events.** A mint-green explosion filling the middle of the screen is barely caught by any version.
  Is that the smoothing, or the grouping?
- **Lit foliage.** With `keep-the-hue`, leaves look yellower on lights than on the screen. Is there a fix that keeps the hue?
- **Finer is not better everywhere.** In one sports scene the finer grid's hues were further off than the coarse one's. Cause unknown.
- **Little evidence outside games.** Faces, dark films and films with borders have not been judged.
- **The cap in dark pictures.** Shares are of the whole picture, so a mostly dark one never reaches the cap. Should they be of its lit part?

## Changing the theory

1. **Write down what was seen**, in the viewer's own words, and the scene. Keep it apart from your explanation.
2. **Find the stage that causes it.** Replay that scene and compare the color after each step: cells, picked colors,
   shares, what the light is sent. If the picked color is right, it is a correction problem, not theory.
3. **Name the rule it touches**, or write a new one. Change one rule per sample, so that a pick says something.
4. **Show samples.** One row per scene: the real picture, today's look, then each candidate under a short label.
   - Use scenes whose palettes clearly differ. Similar scenes hide a hue error.
   - Always include the scenes earlier looks failed on, and scenes the change could make worse.
   - Say what is simulated. Levels drawn on a screen are not the light a fixture gives.
5. **The viewer picks.** The measures below explain a pick and catch regressions. They never overrule the eye.
6. **Change this page**, in one pull request: the value, why, how sure, and the loser under "Tried and rejected".
7. **Then change the config**, in a pull request that names the rules and links that one. The config brings no
   value of its own for a setting in the table above.
8. **Look at the real lights.** Update "How sure", or start again at step 1.

Settings tried for samples are experiments. They become theory at step 6 and not before.

| Measure | What it tells |
|---|---|
| Mean hue gap, from the picture's colored cells to the nearest light, weighted by chroma | goal 1 |
| Share of lit lights that are near white, and the mean chroma of lit lights | goal 2 |
| Each color's share of lights beside its share of the picture | goal 4 |
| Lights that change and change back within a second | flicker |
