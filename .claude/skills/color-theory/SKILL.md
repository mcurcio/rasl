---
name: color-theory
description: The theory behind turning a picture (a TV or screen sent as cells) into a palette and showing it on lights in rasl - what a good match is, the two ways (match the picture on many lights, main colors on a few), the named rules with the value and setting of each and how sure it is, what was tried and rejected, a table for finding why lights look wrong, and the loop that changes the theory. This is the source of truth, and configs are made from it. Use before choosing or changing palette settings, when lights look grey, orange, off in hue, too red, too plain or unlike the picture, when comparing sample palettes, or when writing a config that takes its colors from a picture.
---

# From a picture to a palette on lights

This page owns the **theory**: what the lights should show for a given picture, and why. A config carries it out.
When the two disagree, either the config is out of date or the theory is wrong. Find out which, and fix this page
if it is the theory. A config may run ahead of this page only while it says so in writing.

Three things live elsewhere:

- **How the nodes work:** [docs/nodes.md](../../../docs/nodes.md#bins-slots-and-hue-tables), from "Bins, slots and
  hue tables" to `PaletteString`.
- **One installation's values:** brightness, easing, light counts, and the correction of each kind of light. They
  belong in that installation's config.
- **How pictures are captured.** This page starts at the cells: full-range sRGB, black borders left out. Stretch
  limited-range video (16 to 235) first, or its blacks count as lit and its colors as paler than they are.

**There are two ways**, and the number of lights decides which:

- **Match the picture**, for many lights (a string of hundreds). Every light gets its own color and brightness, so
  that together they have the picture's mix.
- **Main colors**, for a few lights (a handful of bulbs). Eight lights can't carry a whole mix. Their job is to wash
  the room in the colors that dominate the scene.

Where the line between them lies is not known: about 500 lights and 8 lights have been tried, nothing in between.

## What a good match is

Someone looks from the screen to the lights and sees the same palette:

1. **Same hues.** Each light shows a hue the picture has, except for a moment while the picture changes.
2. **Color over grey.** The colors the eye goes to are on the lights, even when most of the picture is grey.
3. **As varied as the picture.** The lights differ from each other as much as the colors on the screen do, in
   brightness as well as in hue. A richly textured picture gives richly varied lights, and a plain one gives plain
   lights. Red beside gold is red and gold, not orange. There are two exceptions: black is not a color to show, and
   grey does not become white lights. This goal is for many lights. A few room lights have goal 5 in its place.
4. **Natural amounts.** A color gets lights roughly by how much of the picture it is. Small ones may be helped, but
   never until they rival the main one. On a few lights this holds among the colors shown, and the rest get none.
5. **A few room lights wash the room** in the scene's dominant colors. They lean toward those more than the small
   colors, and strongly enough that the room takes on the color.

Matching places is not a goal: a light does not stand for a spot on the screen.

*How sure:* each of the first four comes from a look that was rejected by eye for breaking it. The fifth was asked for
in words, and the look that serves it was then picked from samples, not yet on real lights. That hues come first is
inferred: looks that moved them were turned down twice, although they showed more color. How the other three rank is
not known.

## The rules

Cite a rule by its name, in a config comment or a pull request.

**How sure** says what stands behind a rule:

- **judged**: a look was picked or rejected by eye because of this rule alone
- **bundled**: it came with other changes in a look that was picked, so the pick does not single it out
- **measured**: replayed from recorded pictures, never judged
- **assumed**: this value was never tried against another

The evidence so far is one viewer, a few games and some film clips. Every pick was made on samples drawn from
replays. **Matching the picture has only been simulated**: it has not been on real lights yet. It was picked with that
string's own saturation boost (1.8) applied, and the same match with a softer one (1.2) was not picked. No look has
been judged on lights corrected against a known color.

**Both ways**

| Rule | Value | Setting | How sure |
|---|---|---|---|
| `whole-picture` | every cell | all cells, no regions | bundled |
| `fine-cells` | about 48 x 27 | the sender's grid | bundled, and measured |
| `grey-counts-little` | 0.05 of its area | a weight on grey | that grey counts less: judged; 0.05: assumed |
| `black-counts-nothing` | 0 | left out of the weights, and no off row | 0: judged; the ramp when matching: assumed, added after the pick |
| `keep-the-hue` | no change to any hue | nothing that turns a hue | judged in part, see below |
| `never-blend` | no averaging of looks or regions | one color per light | bundled, and measured |
| `dark-dims` | many lights: by 0.85 of the dark part squared, to black at the end; a few: all the way | one factor on every light, see below for its scale | assumed; many lights: measured, set after the pick |
| `follow-the-picture` | by installation | a smoothing period | assumed |

**Match the picture** (many lights). The node that does this is being built: until it is released, no config can
follow these rules.

| Rule | Value | How sure |
|---|---|---|
| `match-the-mix` | the lights' colors are spread as the picture's are | bundled, in samples |
| `own-brightness` | each light as bright as its color is on the screen | bundled, in samples |
| `count-by-area` | area alone, no help for small colors | measured |
| `move-the-least` | each light keeps its place among the colors; speed per second | keeping its place: measured; the speed: assumed |

**Main colors** (a few lights). These values were picked together, from samples for 8 room lights.
[examples/picture_palette.conf](../../../examples/picture_palette.conf) has each rule's name beside the nodes that
carry it.

| Rule | Value | Setting | How sure |
|---|---|---|---|
| `grey-is-not-a-color` | 0.04 | `Palette` `min_saturation` | measured |
| `group-by-hue` | 0.11 turn | `SlotPicker` `width` | bundled, in samples |
| `rank-by-color` | 2 colors, by color alone | `SlotPicker` `count 2`, scored by the table's chroma | color over area: judged; 2: bundled, in samples |
| `grey-comes-last` | a place only when fewer than 2 hues win one | a score near 0 for the neutral row | assumed, added after the pick |
| `worth-showing` | 0.015 of the picture | `SlotPicker` `min_coverage` | assumed |
| `hold-the-choice` | 1.5 | `SlotPicker` `stickiness` | assumed |
| `share-by-area` | area alone, no cap | the shares, after the weight on grey | bundled, in samples |
| `strong-color` | 1.7 times the picture's saturation, at most full | `Math` on OKHSV's saturation column | bundled, in samples made in OKLab |
| `one-level` | every color as bright as the picture's lit part | one `level` into `Lift` | bundled, in samples |

Several values differ from `Palette`'s defaults on purpose, and its own pick of colors is not used: it ranks partly by
area, and it ranks grey like any color.

### Both ways

**`whole-picture`.** Take colors from the whole screen, not from a few regions. A few big regions are averages, and
an average of a varied region is grey.

**`fine-cells`.** A cell is already an average, so what is smaller than a cell loses its color before any rule sees
it. Finer cells keep small vivid things: a red figure, a strip of sea. Measured on 24 stills, as how far the palette
is from the one picked from single pixels (OKLab x 100, where about 2 is visible): 2.4 at 16 x 9, 1.2 at 48 x 27,
0.6 at 160 x 90. (Mostly film frames, 6 main colors, an earlier choice of settings.) Past 48 x 27 the gain is hard to
see and the traffic grows fast.

**`grey-counts-little`.** Grey and white count for a twentieth of their area, and the colors get the rest. Most
pictures are largely grey, and grey on a light is a white light. Keep it above 0, so that an all-grey picture still
lights the lights. The cost, when matching the picture: on a grey picture, a tiny color is lifted far above its area.
In simulation, 1% red on grey took about 16% of the lights, and 3% took 38%. Main colors drop the 1%
(`worth-showing`), but with only one hue in a grey picture, grey still takes the second place (`grey-comes-last`) and
can get a light: a red over 28% of a grey picture gave 7 red lights and a white one.

**`black-counts-nothing`.** A black cell gives no light its color, and turns no single light off. It only dims them all
(`dark-dims`).

Both ways, and `dark-dims`, share one limit for black. Matching adds a ramp above it, and on grey, so that no light
changes color at once when a cell crosses a limit (`dark-dims` still counts cells by the hard limit):

| | Black | Grey |
|---|---|---|
| Main colors | largest sRGB channel under 0.11 | OKLCH chroma under 0.04 of the lightness |
| Match the picture | the same, and a cell counts in full from 0.2 | a ramp on chroma, from 0.01 under to 0.01 over 0.055 of the lightness |

The samples for matching had other ramps, both smoothsteps: black from OKLab lightness 0.12 to 0.30, and grey from 0.03
to 0.08 of chroma over lightness. Their black ramp let near-black tinted cells take lights and leave them almost off,
although those cells dim every light already. In made-up pictures, 80% near-black and 20% bright, that was up to about
60% of the lights, by tint, and with the ramp above it was none. On recorded scenes the distinct colors went from 65
to 61 on average, and in one scene from 96 to 76. Nobody has compared the two by eye.

All the lights now take their colors from the lit part, so a dark scene would leave them too bright. `dark-dims` makes
up for most of that.

**`keep-the-hue`.** Show the hue the picture has. Don't lean it toward what the eye "would call it". The tempting case
is foliage: dark yellow-green reads as green on a screen and as yellow once it is lit up. Shifting it toward green
moved grass and leaves 11 to 22 degrees. A strong version was rejected in samples as plainly manipulated. A mild one
was live in a look whose hues were judged "off", though averaging and uncorrected lights had a part in that.

**`never-blend`.** Never average several looks or regions into the color of a light: that is what turned lights grey.
Scatter the colors over the lights, because light from scattered lights mixes in the room anyway. Two things are not
blending in this sense. Easing between two colors over time is fine, if it is short. And a light that matches the
picture may sit close to a picture color and not on it (`match-the-mix`).

**`dark-dims`.** The more of the picture is dark, the lower every light goes:

    many lights:  factor = 1 - 0.85 x dark x dark, going to 0 over the last 5% of the picture that is lit
    a few lights: factor = 1 - dark

`dark` is the dark part of the picture (`HueStats` gives it). The factor does not act on the same scale in the two
ways:

- **Main colors:** it multiplies `level`, an sRGB-encoded brightness that `Lift` decodes. A factor of 0.7 leaves about
  45% of the light.
- **Match the picture:** it multiplies linear light, so 0.7 leaves 70%. In OKLab, multiply all three values by the
  factor's cube root.

So a few lights darken faster: when half the picture is dark, they keep about 22% of their light, and many lights keep
79%. Both keep the hue. Never multiply a color's encoded channels by the factor, because that changes the color.

For many lights the dark part is squared, so that a scene with a little shadow is hardly dimmed and a night scene is.
The samples took away 0.3 x dark, which with today's black limit is too bright at night. Mean linear light of the
lights, run through rasl with that string's own saturation boost:

| Scene | Picture | The samples' settings | Today's black limit with 0.3 x dark | In use |
|---|---|---|---|---|
| night 1, recorded | 0.032 | 0.027 | 0.041 | 0.030 |
| night 2, recorded | 0.030 | 0.053 | 0.062 | 0.051 |
| made up, 80% near-black blue | not noted | 0.171 | 0.325 | 0.194 |
| made up, 95% plain black with a small lit part | 0.018 | 0.307 | 0.307 | 0.097 |

With up to about 13% dark, the light stays within 5% of the samples'. In the first night scene about 20% of the lights
are still very dim, against 44% in the samples.

**`follow-the-picture`.** Something must average over time, or capture noise and cuts flicker. But the longer it is,
the more a short event is lost, and a cut passes through colors that are in neither picture. Smoothing the cells does
this too. For main colors, smoothing the hue table (`Palette` `smoothing`, `response`) averages counts and mixes no
color. Nobody has compared the two by eye.

### Matching the picture

**`match-the-mix`.** Think of the picture's cells as a cloud of points in OKLab, each weighing what it counts for, and
of the lights as a second cloud. The lights should be spread as the picture is: where the picture has many shades of
red, the lights have as many, in the same proportions. Nothing is grouped and nothing is picked, so variety inside a
color survives. That was what main colors lost on a string: giving each of four colors its own brightness barely helped.

The established method is **sliced optimal transport**. Take a direction through color space, sort both clouds along it,
and move each light toward the cell of the same rank, counting cells by their weight. Repeat with new directions. It
gets close to the picture's mix and not exactly to it, so a light can sit slightly off every color the picture has.

The samples that were picked were made like this. None of these values was compared with another by eye.
Their ramps for black and grey differed a little (see `black-counts-nothing`):

- Cells smoothed over 250 ms, as encoded RGB; the lights' colors eased over 100 ms, in OKLab, after
  `dark-dims` (then 1 - 0.3 x dark).
- 20 steps a second. Each step takes 3 random directions at right angles to each other, adds up the three moves, and
  goes half of the way. The gap halves every 50 ms, a time constant of about 72 ms.
- At the start, the lights are dealt out over the weighted cells in a shuffled order, so that neighbors differ.
- When no cell has any weight, all count the same, and `dark-dims` makes the lights black.

**`own-brightness`.** A point in OKLab has its lightness, so each light is as bright as its color is on the screen,
times `dark-dims`. Don't lift the colors to one level.

**`count-by-area`.** A cell weighs its area, times a factor for black (0 to 1), times one for grey (0.05 to 1). Weighing
vivid cells more was tried, and exaggerated small colors. Both factors change along the ramps in the table under
`black-counts-nothing`.

**`move-the-least`.** Each light keeps its place in the cloud, and moves little more than the change in the picture
needs. So a light drifts from a red to a nearby red and does not jump to any color with room for it. Random directions
come close to the least movement and do not guarantee it. Set the speed per second and not per picture, or it changes
with the frame rate. How much a light moves in a second, mean of 7 scenes (OKLab; the first two rows ran in rasl, the
others in a simulation):

| Way | Movement |
|---|---|
| four main colors | 0.084 |
| twelve main colors | 0.10 |
| **match the picture** | 0.09 |
| each light follows a cell picked at random | 0.23 |
| main colors, with texture added inside each | 0.33 |

### Main colors

`Palette` gives the picture sorted by hue (`table`) and its brightness. The colors are picked from that table. Use
only the first `count` rows of `HueSlice`'s `colors` and `shares`: the last row is the off row, which would turn
lights off for the dark part. Lit colors that won no place are left out, and the others share their lights (`uncounted
spread`).

**`grey-is-not-a-color`.** Cells are dark (largest sRGB channel under 0.11), neutral or colored. A lit cell whose
OKLCH chroma is under `min_saturation` times its lightness is neutral. All neutral cells are one candidate, so greys
can't crowd out colors as many near-grey hues. Too high a limit loses real pale colors: 0.07 took a slate-blue sea
for grey. Too low, and capture noise gets a hue (0.02 is the floor).

**`group-by-hue`.** Colors are grouped by hue only, whatever their lightness. Hues closer than the slot width become
one color, so this width decides what gets averaged:

- Too wide blends neighbors. At 0.16 turn (58 degrees), red beside gold came out orange. In replays this was the
  largest part of a hue error that had been seen on real lights.
- Too narrow splits one surface in its shades into several colors, which use up the places. With two places, both
  could go to one surface.

**`rank-by-color`.** Rank hues by how much color they hold (the sum of chroma over their cells), not by area. A small
vivid patch beats a large dull one, which is how the eye picks. This decides which colors are dominant, and
`share-by-area` then decides how many lights each gets.

Two colors wash the room in the scene. One was not picked, and neither were four. Count and width are chosen together:
with fewer colors, each can cover a wider range of hues. How far that moves hues was measured for more colors, on 8
game scenes (mean hue gap in degrees; smaller is closer, and more colors lower it by themselves). It has not been
measured for two at 0.11:

| Cells | 3 at 0.16 | 4 at 0.08 | 5 at 0.06 |
|---|---|---|---|
| 16 x 9 | 11.3 (with a lean to green) | 8.0 | not tried |
| 48 x 27 | 9.8 | 7.3 | 7.0 |

**`grey-comes-last`.** Grey takes a place only when the picture does not have two hues to show. In the samples it was
ranked like the hues, and could take one of the two places from a real color.

**`worth-showing`.** A color must cover 1.5% of the picture. Below that it is a highlight or noise, and it would
come and go. Two exceptions: a color that is already shown stays down to 1% (`hold-the-choice`), and when nothing
reaches 1.5%, the best there is gets a place.

**`hold-the-choice`.** A shown color keeps its place until another one clearly beats it. Otherwise two near-equal
hues trade places on every frame.

**`share-by-area`.** Each color gets lights by how much of the picture it covers, with nothing to hold the big one back:
a color that fills the scene should fill the room. So with few lights, **the second color can win its place and still
get no light**. In a made-up picture, a vivid red over 5.6% of the cells was picked beside a dull khaki, and all 8
lights were khaki.

There was once a cap on shares, to help small colors, and it works against goal 5. If one is ever wanted again: at
0.12 of the picture every color reached it, so they all came out equal, and skin and browns, 10% of a green scene, got
46% of the lights.

**`strong-color`.** A few lights have a whole room to color. So multiply the saturation by 1.7, and stop at full.
This belongs to the look and does not correct the lights. Many lights that match the picture do not get it.

Do it in OKHSV, where full saturation is the most a light can show at that hue. The samples multiplied OKLab's chroma
instead. That pushes vivid colors past what a light can show, and the cut turns their hue: an orange (sRGB 200, 120,
40) went 17 degrees toward red, a yellow (210, 190, 50) 8. OKHSV holds the hue, and on the recorded scenes the lights
are as saturated as in the samples (0.66 against 0.67, mean). Blues and purples come out a little deeper.

**`one-level`.** Every color is lit to the brightness of the picture's lit part (`Palette` `brightness`, the largest
sRGB channel), times `dark-dims`, so a small dark color shows as clearly as a bright one. Room lights are not turned
down below that: the looks at 0.6 of it, which were paler too, were not picked. Hue and saturation stay, but lightness
is lost, and some colors are named by it: **brown lights up as orange, and olive as yellow**. So orange lights on a
brown scene follow the theory, and are not a hue error.

### Where the theory stops

The result is a color **as it should look**. Making a given kind of light look that way is correction: its gamma, its
white point, a boost for lights that wash out. It comes after the palette, it is set per kind of light, and it
is judged against a known color, not against a film. Three consequences:

- A boost that makes up for weak lights is not a rule here. Don't raise saturation in the palette to fix a light
  (`strong-color` is there for the room, and would stay on perfect lights).
- Before blaming a rule for a wrong hue, compare the color the palette picked with what the light was sent. A
  saturation boost followed by a gamma curve can move an orange by about 20 degrees.
- A rule judged only on uncorrected lights should be looked at again once they are corrected.

## Tried and rejected

| Tried | What was seen | Rule it led to |
|---|---|---|
| Averaging each region of the screen | muted, mostly white and grey | `whole-picture` |
| Mixing several looks on each light | pale lights: it halves what color is left | `never-blend` |
| Ranking partly by area | oranges and browns beside the main color took the places of the red, green and blue the eye goes to | `rank-by-color` |
| A cap of 0.12, so that small colors show | an unnatural amount of red | `share-by-area` |
| Leaning dark yellow to green, together with a stronger saturation | hues plainly manipulated; which of the two did it was not separated | `keep-the-hue` |
| Three colors, 0.16 turn apart | hues off from the screen; reds next to gold turned orange | `group-by-hue` |
| Four main colors on hundreds of lights | too homogenous and too bright beside a richly textured screen, on real lights. The same look had been liked in samples | `match-the-mix` |
| Those four, each at its own brightness | almost no change, measured | `match-the-mix` |
| Twelve main colors, each at its own brightness | more varied, but not picked: 8 distinct colors where the picture has about 43, and matching it gives 63 with the saturation boost | `match-the-mix` |
| Matching the picture with a softer saturation boost, 1.2 and not 1.8 | not picked; 52 distinct colors | none: the boost is correction |
| Four main colors on a few room lights, capped at 0.4, at the picture's own strength and 0.6 of its brightness | asked to lean more toward the dominant colors, to wash the room | `share-by-area`, `strong-color`, `one-level` |
| One color on them, at the picture's strength or 1.7 times it | not picked | `rank-by-color` |
| Four colors at 1.7 times the strength, no cap | not picked | `rank-by-color` |
| Lights that each follow one cell, or texture added to main colors | too restless, measured: see `move-the-least` | `move-the-least` |

## Open questions

Matching the picture:

- **On real lights.** Does it still look like the picture there, and is it calm enough?
- **Night scenes.** Nobody has judged one by eye. With 95% of the picture dark, the lights still give about 5 times its
  light. Is that too bright?
- **Small colors on grey.** Is 16% of the lights for 1% of red too much? It is the price of `grey-counts-little`.
- **A small color beside a big one.** With no cap, does a strip of blue sea get enough lights?
- **Cuts.** The lights pass through in-between colors for 0.35 to 0.5 seconds, on cuts between made-up pictures. Most
  of it is the smoothing: without that it is 0.1 seconds. Should a cut be told apart and jumped, or smoothed less?
- **How many lights it needs.** Between 8 and about 500, where does it start to work?

Main colors:

- **On real lights.** Do two strong colors wash the room there, or are they too much?
- **Two places.** When the second color changes, anything from no light to most of the room changes with it. Is
  `hold-the-choice` enough?
- **A small vivid second color.** Should it always get at least one light (`share-by-area`)?
- **Grass.** In a sports scene all the grass is averaged to one yellow, and a wider group does not help that.
- **Pale but striking colors.** A mint-green explosion filling the middle of the screen shows as brown and olive
  lights, with four colors and with two. Probably it is pale, so it scores low by amount of color, and its hue is
  averaged with the foliage's. Matching the picture does catch it, in samples.

Both:

- **Foliage, brown and olive.** They are named by being darker than what is around them. Does a light at their own
  brightness keep the name, or does it still read as yellow and orange?
- **Little evidence outside the scenes tried.** Dark films and films with borders have not been judged.

## When the lights look wrong

Work from the picture to the light and stop at the first stage that is wrong. Each stage is a node's output, which
the web UI previews and a `ConsoleSink` prints. For a scene that has passed, replay a recording of its cells.

Main colors:

| Seen | Look at | Likely rule |
|---|---|---|
| Too orange | the slots: one slot over both red and gold | `group-by-hue` |
| | the slot's `HueSlice` color: a dark brown | `one-level`, as designed |
| | the color is right there, and the light's levels are not | correction of the lights |
| Grey or white | `HueStats` `neutral` is high, and no slot holds a color | the picture is grey, or `grey-is-not-a-color` |
| | the slots hold colors | `grey-counts-little`, `never-blend`, then correction |
| | one light is white, and the picture has one hue and grey | `grey-comes-last`, as designed |
| A color the eye goes to is missing | a slot has it, and its share is too small for a light | `share-by-area` |
| | the hue table has it, and no slot does | `rank-by-color`, `group-by-hue` |
| | the hue table does not | `fine-cells`, `follow-the-picture` |
| Too much of one color | its share beside its part of the picture | `share-by-area`, as designed |
| A vivid color has the wrong hue | its color before and after `strong-color` | `strong-color`: done in OKLab, or no stop at full |
| All alike, or flatter than the screen | how many lights there are | too many for main colors: match the picture |
| The room does not take on the scene's color | how many lights the biggest color got, and how strong it is | `share-by-area`, `strong-color`, `dark-dims` |
| Colors jump about | `slots` from one picture to the next | `hold-the-choice`, `follow-the-picture` |

Matching the picture (reasoned from the rules, not yet met on real lights):

| Seen | Look at | Likely rule |
|---|---|---|
| Grey or white | how much of the picture is grey, and the weight it got | `grey-counts-little`, then correction |
| Too bright on a dark scene | how much of the picture is dark | `dark-dims`, `black-counts-nothing` |
| A tiny color on too many lights | whether the rest of the picture is grey | `grey-counts-little` |
| A color is missing | whether the cells have it | `fine-cells`, `count-by-area` |
| Flatter than the screen | the lights' spread beside the cells' | `match-the-mix`: the lights have not caught up, or smoothing |
| Restless on a still picture | how far the lights move in a second | `move-the-least`, `follow-the-picture` |
| Colors that are in no picture, at a cut | the lights in the half second after it | `follow-the-picture` |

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
   of its own for a setting in the tables above.
8. **Look at the real lights.** Update "How sure", or start again at step 1.

Settings tried for samples are experiments. They become theory at step 6 and not before.

| Measure | What it tells |
|---|---|
| Mean hue gap, from the picture's colored cells to the nearest light, weighted by chroma | goal 1 |
| Share of lit lights that are near white, and the mean chroma of lit lights | goal 2 |
| Number of distinct colors (the effective number, e to the entropy, of OKLab boxes 0.05 wide that are in use), and the spread of lightness and of hue and chroma, each beside the picture's. Above the picture's is no better: a saturation boost raises it | goal 3 |
| Each color's share of lights beside its share of the picture | goal 4 |
| Mean saturation and brightness (HSV) of the lights, and the share of them with the biggest color. The look that was picked: 0.67 and 0.51, against 0.42 and 0.31 before, mean of 7 scenes | goal 5 |
| How far the lights move in a second; lights that change and change back within one | calm |
