//! HueSlots, the graph type in `rasl:palette`: which slices of the hue wheel (and whether the
//! neutral cells) a hue table's main colours take. A port of
//! `tests/nodes/test_hue_slots_graph.py`.
//!
//! Tested through its public ports only (`table` in, `slots` out), as a config uses it: a
//! picture's `HueHistogram` on `table`. The expected slots were recorded from the `HueSlots`
//! node of a577c2b (degrees, float64 scores), written here in turns.
//!
//! Python's `test_a_reload_of_vividness_or_stickiness_is_taken_in_place` waits for config
//! reload (bead rasl-r8l).

use ndarray::Array2;
use rasl_color::{convert, Model};
use rasl_config::parse_config;
use rasl_runtime::{RunPlan, Runtime, RuntimeOptions, ShowMode, Ticker};

// The node crates register their types through `inventory`, which only links a crate that is
// named.
use rasl_devices as _;
use rasl_nodes as _;

mod pictures;
use pictures::*;

const RED: [f32; 3] = [1.0, 0.0, 0.0];
const GREEN: [f32; 3] = [0.0, 1.0, 0.0];
const BLUE: [f32; 3] = [0.0, 0.0, 1.0];
const YELLOW: [f32; 3] = [1.0, 1.0, 0.0];
const CYAN: [f32; 3] = [0.0, 1.0, 1.0];
const MAGENTA: [f32; 3] = [1.0, 0.0, 1.0];
const GREY: [f32; 3] = [0.5, 0.5, 0.5];

fn cells(parts: &[([f32; 3], usize)]) -> Array2<f32> {
    picture(
        &parts
            .iter()
            .map(|(c, n)| (Array2::from_shape_fn((1, 3), |(_, i)| c[i]), *n))
            .collect::<Vec<_>>(),
    )
}

/// A sunset gradient of 141 cells: OKLCH hue 20.25 to 90.25 degrees (0.5 degrees apart, so
/// every cell sits a quarter degree from a bin edge), lightness 0.55 to 0.85.
fn sunset() -> Array2<f32> {
    let n = 141;
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    let lab = Array2::from_shape_fn((n, 3), |(i, c)| {
        let k = i as f64 / (n - 1) as f64;
        let h = (20.25 + 70.0 * k).to_radians();
        let chroma = 0.17 - 0.03 * k;
        (match c {
            0 => 0.55 + 0.3 * k,
            1 => chroma * h.cos(),
            _ => chroma * h.sin(),
        }) as f32
    });
    convert(lab.view(), Model::Oklab, Model::Srgb)
        .expect("3 wide")
        .mapv(|v| v.clamp(0.0, 1.0))
}

/// A slot a577c2b decided: a hue slot (centre degree, width degrees), or the neutral slot.
#[derive(Debug, Clone, Copy)]
enum Slot {
    Hue(f64, f64),
    Neutral,
}
use Slot::{Hue, Neutral};

/// Each picture: its name, the picture, the HueSlots settings and a577c2b's slots.
fn pictures() -> Vec<(&'static str, Array2<f32>, &'static str, Vec<Slot>)> {
    vec![
        (
            "rainbow",
            cells(&[
                (CYAN, 10),
                (RED, 40),
                (BLUE, 20),
                (GREEN, 30),
                (MAGENTA, 15),
                (YELLOW, 25),
            ]),
            "count 6;",
            vec![
                Hue(29.0, 22.0),
                Hue(142.0, 22.0),
                Hue(109.0, 22.0),
                Hue(264.0, 22.0),
                Hue(328.0, 22.0),
                Hue(194.0, 22.0),
            ],
        ),
        (
            "sunset",
            sunset(),
            "count 4;",
            vec![
                Hue(31.0, 22.0),
                Hue(53.0, 22.0),
                Hue(75.0, 22.0),
                Hue(97.0, 22.0),
            ],
        ),
        (
            "red, grey and blue",
            cells(&[(RED, 60), (GREY, 50), (BLUE, 34)]),
            "count 3;",
            vec![Hue(29.0, 22.0), Hue(264.0, 22.0), Neutral],
        ),
    ]
}

fn config(picture: &Array2<f32>, settings: &str) -> String {
    format!(
        r#"@include "rasl:palette";
graph {{
    node literal pic color:srgb {};
    node HueHistogram hist {{ connect pic; }}
    node HueSlots slots {{ {settings} connect hist; }}
    node SelectColumns kinds {{ columns [0]; connect slots; }}
    node ConsoleSink show {{ fps 1; connect kinds; }}
}}
"#,
        literal(picture.view())
    )
}

/// a577c2b's slots in turns: a hue slot `[1, (centre + 0.5) / 360, width / 360]`, the
/// neutral `[2, 0, NaN]`.
fn expected(rows: &[Slot]) -> Array2<f32> {
    let mut out = Array2::from_elem((rows.len(), 3), f32::NAN);
    for (j, row) in rows.iter().enumerate() {
        #[allow(clippy::cast_possible_truncation)]
        match *row {
            Hue(centre, width) => {
                out[[j, 0]] = 1.0;
                out[[j, 1]] = ((centre + 0.5) / 360.0) as f32;
                out[[j, 2]] = (width / 360.0) as f32;
            }
            Neutral => {
                out[[j, 0]] = 2.0;
                out[[j, 1]] = 0.0;
            }
        }
    }
    out
}

/// The least distance, in degrees, from a coloured cell's OKLCH hue to a whole degree (a hue
/// bin's edge). Cells of chroma 0.01 or less (greys) have no hue to bin and are skipped.
fn edge_gap(srgb: &Array2<f32>) -> f64 {
    let lab = convert(srgb.view(), Model::Srgb, Model::Oklab).expect("3 wide");
    lab.rows()
        .into_iter()
        .filter(|r| f64::from(r[1]).hypot(f64::from(r[2])) > 0.01)
        .map(|r| {
            let d = f64::from(r[2]).atan2(f64::from(r[1])).to_degrees();
            (d - d.round()).abs()
        })
        .fold(0.5, f64::min)
}

#[tokio::test]
async fn test_slots_are_the_ones_a577c2b_decided() {
    for (name, picture, settings, recorded) in pictures() {
        let text = config(&picture, settings);
        let plan = parse_config(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        // Count rows (their kinds), known at build
        assert_eq!(
            plan.input_counts.get(&key("show", "dmx")),
            Some(&recorded.len()),
            "{name}"
        );
        let (node, port) = public_outputs(&text, &plan, "slots")["slots"].clone();
        let (plan, nodes) = RunPlan::from_execution_plan(plan);
        let options = RuntimeOptions {
            show: ShowMode::Inline,
            ..RuntimeOptions::default()
        };
        let mut runtime = Runtime::new(plan, nodes, options).expect("a runtime").0;
        let mut ticker = Ticker::start(&mut runtime).await.expect("starts");
        for n in 0..3 {
            ticker.tick(f64::from(n) / 40.0).await.expect("in order");
        }
        let slots = data(&ticker.runtime.executor().latest[&key(&node, &port)]);
        ticker.finish().await;
        let want = expected(&recorded);
        let same = slots.shape() == want.shape()
            && slots
                .iter()
                .zip(want.iter())
                .all(|(a, b)| a == b || (a.is_nan() && b.is_nan()));
        assert!(same, "{name}: got\n{slots}\nwanted\n{want}");
    }
}

#[test]
fn test_no_picture_puts_a_cell_on_a_bin_edge() {
    // The slots are asserted exactly, so no cell may sit where float32 noise picks its bin
    for (name, picture, ..) in pictures() {
        let gap = edge_gap(&picture);
        assert!(gap > 0.01, "{name}: a cell {gap} degrees from a bin edge");
    }
}

#[test]
fn test_the_docs_hue_slots_example_builds() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/nodes.md");
    let docs = std::fs::read_to_string(path).expect("docs/nodes.md");
    let section = docs
        .split_once("## Graph types shipped with rasl")
        .expect("the section")
        .1
        .split_once("### HueSlots")
        .expect("HueSlots")
        .1;
    let example = section
        .split_once("```nginx")
        .expect("an example")
        .1
        .split_once("```")
        .expect("closed")
        .0;
    assert!(example
        .trim_start()
        .starts_with("@include \"rasl:palette\";"));
    let plan = parse_config(example).unwrap_or_else(|e| panic!("{e}"));
    // Four slots and the off row
    assert_eq!(plan.input_counts.get(&key("show", "dmx")), Some(&5));
}
