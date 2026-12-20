//! Draw rasl's pixel-art logo on a grid and write it as SVG.
//!
//! The logo is a pixel light bulb next to the word "rasl" in a chunky pixel font, with a strip
//! of LEDs under the word whose colours step through a hue sweep. The icon is the bulb on its
//! own, square, with a short LED strip under it. Each SVG has one `<path>` per colour, one
//! rectangle per horizontal run of pixels, a viewBox in grid units and
//! `shape-rendering="crispEdges"`: no fonts, no external references, no raster data.
//!
//! The SVGs in `docs/assets/` are this task's output. Change the logo here, then run
//! `cargo xtask logo`. The output is deterministic.
//!
//! - `docs/assets/logo.svg`: the README header, for light backgrounds
//! - `docs/assets/logo-dark.svg`: the same, for dark backgrounds (only the ink colour changes)
//! - `docs/assets/icon.svg`: a square mark, for a favicon or avatar

use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Letters, outlines and the bulb's base on a light background.
const INK: &str = "#1b1f2a";
/// The same on a dark background.
const INK_DARK: &str = "#e6edf3";
/// The lit bulb.
const GLASS: &str = "#ffd23f";
/// The bulb's highlight.
const GLASS_HI: &str = "#fff4b8";
/// The bulb's shaded side.
const GLASS_LO: &str = "#f29e1f";
/// The glowing filament.
const FILAMENT: &str = "#d2541b";
/// The base's threads; reads on white and on #0d1117.
const METAL: &str = "#8b93a1";

/// Each painted pixel's colour, by (x, y).
type Grid = BTreeMap<(i32, i32), String>;

/// `n` colours stepping evenly through hue from red to violet (HSV, s=0.85, v=0.95), as hex.
fn hue_sweep(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| {
            let (r, g, b) = hsv_to_rgb(i as f64 * 0.8 / (n - 1) as f64, 0.85, 0.95);
            let byte = |c: f64| (c * 255.0).round_ties_even() as u8;
            format!("#{:02x}{:02x}{:02x}", byte(r), byte(g), byte(b))
        })
        .collect()
}

/// HSV to RGB, each in 0..1, as Python's `colorsys.hsv_to_rgb` computes it.
fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (f64, f64, f64) {
    if s == 0.0 {
        return (v, v, v);
    }
    let i = (h * 6.0).floor();
    let f = h * 6.0 - i;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    match (i as i64).rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    }
}

/// Lowercase glyphs: three-pixel stems, two-pixel bars. `#` is ink. x-height 9 rows; "l"
/// rises 4 rows above it.
fn glyph(ch: char) -> Vec<&'static str> {
    match ch {
        'r' => vec![
            "###.#####.",
            "##########",
            "#####..###",
            "####......",
            "###.......",
            "###.......",
            "###.......",
            "###.......",
            "###.......",
        ],
        'a' => vec![
            ".########.",
            "##########",
            ".......###",
            "..########",
            ".#########",
            "###....###",
            "###....###",
            "##########",
            ".#####.###",
        ],
        's' => vec![
            ".#########",
            "##########",
            "###.......",
            "#########.",
            ".#########",
            ".......###",
            ".......###",
            "##########",
            "#########.",
        ],
        'l' => {
            let mut rows = vec!["####.", "####."];
            rows.extend([".###."; 10]);
            rows.push(".####");
            rows
        }
        _ => unreachable!("no glyph for {ch:?}"),
    }
}

/// Columns between letters.
const GAP: i32 = 2;

/// Paint the `#` cells of `rows` into `g` with their top-left corner at (x0, y0).
fn blit(g: &mut Grid, rows: &[&str], x0: i32, y0: i32, colour: &str) {
    for (dy, row) in rows.iter().enumerate() {
        for (dx, cell) in row.chars().enumerate() {
            if cell == '#' {
                g.insert((x0 + dx as i32, y0 + dy as i32), colour.to_string());
            }
        }
    }
}

/// The bulb, 11 wide by 15 tall. g: glass, h: highlight, s: shade, f: filament, o: outline
/// (ink), m: metal thread, b: base (ink).
const BULB: [&str; 15] = [
    "...ooooo...",
    "..oggggso..",
    ".ohhggggso.",
    "ohhggggggso",
    "ohggfffggso",
    "oggfgggfgso",
    "ogggfgfggso",
    ".oggfgfgso.",
    "..oggfgso..",
    "...ogfgo...",
    "...obbbo...",
    "...mmmmm...",
    "...bbbbb...",
    "...mmmmm...",
    "....bbb....",
];

/// The rays around the bulb, from its top-left corner.
const RAYS: [(i32, i32); 10] = [
    (-2, 4),
    (-3, 4),
    (12, 4),
    (13, 4),
    (5, -2),
    (5, -3),
    (0, 0),
    (-1, -1),
    (10, 0),
    (11, -1),
];

/// Paint the bulb with its top-left corner at (x0, y0), with short rays around it.
fn bulb(g: &mut Grid, x0: i32, y0: i32, ink: &str) {
    for (dy, row) in BULB.iter().enumerate() {
        for (dx, cell) in row.chars().enumerate() {
            let colour = match cell {
                'g' => GLASS,
                'h' => GLASS_HI,
                's' => GLASS_LO,
                'f' => FILAMENT,
                'm' => METAL,
                'o' | 'b' => ink,
                _ => continue,
            };
            g.insert((x0 + dx as i32, y0 + dy as i32), colour.to_string());
        }
    }
    for (dx, dy) in RAYS {
        g.insert((x0 + dx, y0 + dy), GLASS_LO.to_string());
    }
}

/// Paint `count` 2x2 LEDs, 1 column apart, on a 1-pixel wire under them.
fn led_strip(g: &mut Grid, x0: i32, y: i32, count: usize) {
    let width = count as i32 * 3 - 1;
    for x in x0..x0 + width {
        g.insert((x, y + 2), METAL.to_string());
    }
    for (i, colour) in hue_sweep(count).into_iter().enumerate() {
        for dx in 0..2 {
            for dy in 0..2 {
                g.insert((x0 + i as i32 * 3 + dx, y + dy), colour.clone());
            }
        }
    }
}

/// The bulb, the word "rasl" to its right, and an LED strip as wide as the word under it.
/// The bulb's last row sits on the letters' baseline.
fn logo(ink: &str) -> Grid {
    let mut g = Grid::new();
    let bulb_top = 3;
    bulb(&mut g, 3, bulb_top, ink);
    let baseline = bulb_top + BULB.len() as i32 - 1;
    let left = 21;
    let mut x = left;
    for ch in "rasl".chars() {
        let rows = glyph(ch);
        blit(&mut g, &rows, x, baseline - rows.len() as i32 + 1, ink);
        x += rows.iter().map(|r| r.len() as i32).max().unwrap_or(0) + GAP;
    }
    let word_w = x - GAP - left;
    let count = (word_w + 1) / 3;
    led_strip(
        &mut g,
        left + (word_w - (count * 3 - 1)) / 2,
        baseline + 2,
        count as usize,
    );
    g
}

/// The bulb alone with a four-LED strip as wide as the bulb under it, centred in a 25 x 25
/// square. With its rays the bulb is 17 pixels wide; with the strip the drawing is 23 tall.
fn icon(ink: &str) -> Grid {
    let mut g = Grid::new();
    let (x0, y0) = (7, 4);
    bulb(&mut g, x0, y0, ink);
    led_strip(&mut g, x0, y0 + BULB.len() as i32 + 2, 4);
    g
}

/// The grid as SVG: one `<path>` per colour, one rectangle per horizontal run.
///
/// The viewBox starts at (0, 0) and is w by h grid units; by default it fits the drawn pixels
/// plus a one-pixel margin. The width and height attributes are the viewBox times `scale`, in
/// CSS pixels.
fn svg(grid: &Grid, size: Option<(i32, i32)>, scale: i32) -> String {
    let (w, h) = size.unwrap_or_else(|| {
        let w = grid.keys().map(|&(x, _)| x).max().unwrap_or(0) + 2;
        let h = grid.keys().map(|&(_, y)| y).max().unwrap_or(0) + 2;
        (w, h)
    });
    let mut by_colour: BTreeMap<&str, Vec<(i32, i32)>> = BTreeMap::new();
    for (&(x, y), c) in grid {
        by_colour.entry(c).or_default().push((x, y));
    }
    let mut out = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" width="{}" height="{}" shape-rendering="crispEdges">"#,
        w * scale,
        h * scale
    );
    for (c, mut pts) in by_colour {
        pts.sort_by_key(|&(x, y)| (y, x));
        let mut d = String::new();
        let mut i = 0;
        while i < pts.len() {
            let (x, y) = pts[i];
            let mut j = i;
            while j + 1 < pts.len() && pts[j + 1] == (pts[j].0 + 1, y) {
                j += 1;
            }
            let run = j - i + 1;
            write!(d, "M{x} {y}h{run}v1h-{run}z").expect("writes to a String");
            i = j + 1;
        }
        write!(out, r#"<path fill="{c}" d="{d}"/>"#).expect("writes to a String");
    }
    out.push_str("</svg>\n");
    out
}

/// Write logo.svg, logo-dark.svg and icon.svg to `docs/assets/`.
pub fn main() -> Result<(), String> {
    let out = crate::root().join("docs/assets");
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    for (name, text) in [
        ("logo.svg", svg(&logo(INK), None, 6)),
        ("logo-dark.svg", svg(&logo(INK_DARK), None, 6)),
        ("icon.svg", svg(&icon(INK), Some((25, 25)), 8)),
    ] {
        let path = out.join(name);
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}
