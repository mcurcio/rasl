//! HueSlice, the graph type in `rasl:palette`: a hue table counted over slots, as colours,
//! shares and the uncounted part. A port of `tests/nodes/test_hue_slice_graph.py`.
//!
//! Tested through its public ports only (`table`, `slots` in; `colors`, `shares`, `uncounted`
//! out), as a config uses it: a picture's `HueHistogram` on `table`, and on `slots` a literal
//! meter, slots a test source writes (a literal holds no NaN), or a `HueSlots` graph type
//! ([`Slots::Decided`]), as Palette wires them. The formulas of the nodes inside are tested in
//! rasl-nodes.
//!
//! Python's `test_a_reload_of_uncounted_rebuilds_the_inner_shares_node` waits for config reload
//! (bead rasl-r8l). The noisy pictures use the tests' own seeded Gaussian, not numpy's (owner,
//! 2026-12-17: no exact numpy noise).

use std::collections::BTreeMap;

use ndarray::{s, Array2, ArrayView1};
use rasl_color::hue_table::{measure, read_cells_rows, NEUTRAL_ROW};
use rasl_color::{convert, Model, OKLAB};
use rasl_config::parse_config;
use rasl_runtime::{RunPlan, Runtime, RuntimeOptions, ShowMode, Ticker};
use rasl_signal::{Frame, MatrixPayload, MATRIX};

// The node crates register their types through `inventory`, which only links a crate that is
// named.
use rasl_devices as _;
use rasl_nodes as _;

mod pictures;
use pictures::*;

const NAN: f32 = f32::NAN;

/// OKLCH hue 29.
const RED: [f32; 3] = [1.0, 0.0, 0.0];
/// Hue 142.
const GREEN: [f32; 3] = [0.0, 1.0, 0.0];
/// Hue 264.
const BLUE: [f32; 3] = [0.0, 0.0, 1.0];
const GREY: [f32; 3] = [0.5, 0.5, 0.5];
const BLACK: [f32; 3] = [0.0, 0.0, 0.0];

/// A fixed red, green and blue meter: bin centres, 40 bins wide (docs/nodes.md).
const METER: &str = "[[1, 0.0819, 0.111], [1, 0.3958, 0.111], [1, 0.7347, 0.111]]";

fn colour(c: [f32; 3]) -> Array2<f32> {
    Array2::from_shape_fn((1, 3), |(_, i)| c[i])
}

/// A picture of colours, each repeated its number of cells.
fn cells(parts: &[([f32; 3], usize)]) -> Array2<f32> {
    picture(
        &parts
            .iter()
            .map(|(c, n)| (colour(*c), *n))
            .collect::<Vec<_>>(),
    )
}

fn matrix(rows: &[[f32; 3]]) -> Array2<f32> {
    Array2::from_shape_fn((rows.len(), 3), |(r, c)| rows[r][c])
}

/// What feeds HueSlice's `slots`.
enum Slots {
    /// A slots literal's text.
    Literal(String),
    /// k x 3 slots a test source writes (NaN included, which a literal cannot hold).
    Rows(Array2<f32>),
    /// Slots a `HueSlots` graph type decides from the same table, with these settings (as
    /// Palette wires them).
    Decided(&'static str),
}

fn lit(text: &str) -> Slots {
    Slots::Literal(text.to_string())
}

fn slot_rows(rows: &[[f32; 3]]) -> Slots {
    Slots::Rows(matrix(rows))
}

/// The config's `meter` node.
fn meter(slots: &Slots) -> String {
    match slots {
        Slots::Literal(text) => format!("node literal meter matrix {text};"),
        Slots::Decided(settings) => format!("node HueSlots meter {{ {settings} connect hist; }}"),
        Slots::Rows(rows) => format!("node TestPictureSource meter {{ cells {}; }}", rows.nrows()),
    }
}

/// A HueHistogram of `picture` and slots into a HueSlice, its colours lifted and allocated.
fn config(picture: &Array2<f32>, slots: &Slots, settings: &str, hist: &str) -> String {
    format!(
        r#"@include "rasl:palette";
graph {{
    node literal pic color:srgb {};
    node HueHistogram hist {{ {hist}connect pic; }}
    {}
    node HueSlice slice {{ {settings}connect hist table; connect meter slots; }}
    node Lift lift {{ connect slice.colors; }}
    node Allocate place {{ count 40; seed 7; connect slice.colors colors; connect slice.shares shares; }}
    node ConsoleSink out {{ fps 1; connect place; }}
    node ConsoleSink level {{ fps 1; connect lift; }}
    node ConsoleSink rest {{ fps 1; connect slice.uncounted; }}
}}
"#,
        literal(picture.view()),
        meter(slots)
    )
}

/// What a HueSlice graph put out after a few pulls: each public output, `lifted` (`colors`
/// through Lift, at full brightness, as sRGB) and `slots` (what fed the slots input).
struct Out {
    frames: BTreeMap<String, Frame>,
    values: BTreeMap<String, Array2<f64>>,
}

impl Out {
    fn get(&self, name: &str) -> &Array2<f64> {
        self.values
            .get(name)
            .unwrap_or_else(|| panic!("no output {name}"))
    }

    fn shares(&self) -> Vec<f64> {
        self.get("shares").column(0).to_vec()
    }

    fn colors(&self) -> &Array2<f64> {
        self.get("colors")
    }

    fn lifted(&self) -> &Array2<f64> {
        self.get("lifted")
    }

    fn uncounted(&self) -> f64 {
        self.get("uncounted")[[0, 0]]
    }
}

fn wide(a: &Array2<f32>) -> Array2<f64> {
    a.mapv(f64::from)
}

/// `picture` counted over `slots` by a HueSlice graph.
async fn run(picture: &Array2<f32>, slots: &Slots, settings: &str, hist: &str) -> Out {
    let text = config(picture, slots, settings, hist);
    let plan = parse_config(&text).unwrap_or_else(|e| panic!("{e}"));
    let ports = public_outputs(&text, &plan, "slice");
    let meter_port = match slots {
        Slots::Decided(_) => public_outputs(&text, &plan, "meter")["slots"].clone(),
        _ => ("meter".to_string(), "out".to_string()),
    };
    let (plan, nodes) = RunPlan::from_execution_plan(plan);
    let options = RuntimeOptions {
        show: ShowMode::Inline,
        ..RuntimeOptions::default()
    };
    let mut runtime = Runtime::new(plan, nodes, options).expect("a runtime").0;
    if let Slots::Rows(rows) = slots {
        let feed = feed_of(&runtime, "meter").expect("a picture source");
        *feed.lock().expect("feed") =
            Some(Frame::new("slots", 0.0, MatrixPayload::new(rows.clone())));
    }
    let mut ticker = Ticker::start(&mut runtime).await.expect("starts");
    for n in 0..3 {
        ticker.tick(f64::from(n) / 40.0).await.expect("in order");
    }
    let latest = &ticker.runtime.executor().latest;
    let mut frames: BTreeMap<String, Frame> = ports
        .iter()
        .map(|(name, (node, port))| (name.clone(), latest[&key(node, port)].clone()))
        .collect();
    let lifted = latest[&key("lift", "out")].clone();
    // Lift keeps HueSlice's model
    assert!(std::ptr::eq(lifted.payload().payload_type(), &OKLAB));
    frames.insert(
        "slots".to_string(),
        latest[&key(&meter_port.0, &meter_port.1)].clone(),
    );
    ticker.finish().await;
    let mut values: BTreeMap<String, Array2<f64>> = frames
        .iter()
        .map(|(name, frame)| (name.clone(), wide(&data(frame))))
        .collect();
    let srgb = convert(data(&lifted).view(), Model::Oklab, Model::Srgb).expect("3 wide");
    values.insert("lifted".to_string(), wide(&srgb));
    Out { frames, values }
}

async fn run_plain(picture: &Array2<f32>, slots: &Slots) -> Out {
    run(picture, slots, "", "").await
}

fn hue_of(lab: ArrayView1<'_, f64>) -> f64 {
    lab[2].atan2(lab[1]).to_degrees().rem_euclid(360.0)
}

/// OKLCH chroma over lightness of one OKLab colour.
fn saturation(lab: ArrayView1<'_, f64>) -> f64 {
    lab[1].hypot(lab[2]) / lab[0]
}

fn srgb_lab(c: [f32; 3]) -> Array2<f64> {
    wide(&convert(colour(c).view(), Model::Srgb, Model::Oklab).expect("3 wide"))
}

fn srgb_saturation(c: [f32; 3]) -> f64 {
    saturation(srgb_lab(c).row(0))
}

fn srgb_hue(c: [f32; 3]) -> f64 {
    hue_of(srgb_lab(c).row(0))
}

fn near(values: ArrayView1<'_, f64>, target: [f32; 3], tolerance: f64) -> bool {
    values
        .iter()
        .zip(target)
        .all(|(v, t)| (v - f64::from(t)).abs() <= tolerance)
}

fn all_zero(values: ndarray::ArrayView2<'_, f64>) -> bool {
    values.iter().all(|&v| v == 0.0)
}

#[track_caller]
fn approx(got: &[f64], want: &[f64], tolerance: f64) {
    assert_eq!(got.len(), want.len(), "{got:?} vs {want:?}");
    for (g, w) in got.iter().zip(want) {
        assert!((g - w).abs() <= tolerance, "{got:?} vs {want:?}");
    }
}

/// pytest.approx's default: relative 1e-6, absolute 1e-12.
#[track_caller]
fn approx_default(got: &[f64], want: &[f64]) {
    assert_eq!(got.len(), want.len(), "{got:?} vs {want:?}");
    for (g, w) in got.iter().zip(want) {
        assert!(
            (g - w).abs() <= (1e-6 * w.abs()).max(1e-12),
            "{got:?} vs {want:?}"
        );
    }
}

fn of_144(counts: &[f64]) -> Vec<f64> {
    counts.iter().map(|c| c / 144.0).collect()
}

/// Gaussian noise of `sigma` around `level` on `rows` x 3 cells, clipped to 0..1.
fn noisy(rng: &mut Noise, level: f64, sigma: f64, rows: usize) -> Array2<f32> {
    #[allow(clippy::cast_possible_truncation)]
    Array2::from_shape_simple_fn((rows, 3), || {
        (level + rng.normal(sigma)).clamp(0.0, 1.0) as f32
    })
}

/// One sRGB cell per hue bin: OKLCH at lightness 0.75, chroma 0.12, hues 0.5, 1.5, ...
fn one_per_bin() -> Array2<f32> {
    let hues: Vec<f64> = (0..360).map(|h| f64::from(h) + 0.5).collect();
    lch(0.75, 0.12, &hues)
}

// --- The tracer: a connect slice inside a graph type, and counts known at build -------------

#[test]
fn test_a_connect_slice_inside_a_graph_type_builds_and_counts_reach_lift_and_allocate() {
    let text = config(
        &cells(&[(RED, 4), (GREEN, 4), (BLUE, 4)]),
        &lit(METER),
        "",
        "",
    );
    let plan = parse_config(&text).unwrap_or_else(|e| panic!("{e}"));
    let count = |node: &str, port: &str| plan.input_counts.get(&key(node, port)).copied();
    assert_eq!(count("lift", "input"), Some(4)); // three slots, then the off row
    assert_eq!(count("place", "colors"), Some(4));
    assert_eq!(count("place", "shares"), Some(4));
    assert_eq!(count("rest", "dmx"), Some(1));
    // n[361~362]: the dark row's n, inside the graph type
    assert_eq!(count("slice/shares", "off"), Some(1));
}

// --- Through the public ports ----------------------------------------------------------------

#[tokio::test]
async fn test_the_meter_literal_counts_red_green_and_blue() {
    let out = run_plain(&cells(&[(RED, 4), (GREEN, 4), (BLUE, 4)]), &lit(METER)).await;
    approx(&out.shares(), &[1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0, 0.0], 1e-6);
    assert_eq!(out.colors().dim(), (4, 3));
    assert!(all_zero(out.colors().slice(s![3..4, ..])));
    for (row, hue) in [29.2, 142.5, 264.1].into_iter().enumerate() {
        let got = hue_of(out.colors().row(row));
        assert!((got - hue).abs() <= 0.5, "row {row}: hue {got}");
    }
    assert!(out.uncounted().abs() <= 1e-6);
}

#[tokio::test]
async fn test_output_types_colors_oklab_shares_and_uncounted_plain() {
    let out = run_plain(&cells(&[(RED, 4), (GREEN, 4), (BLUE, 4)]), &lit(METER)).await;
    let ty = |name: &str| out.frames[name].payload().payload_type();
    assert!(std::ptr::eq(ty("colors"), &OKLAB));
    assert!(
        std::ptr::eq(ty("shares"), &MATRIX),
        "{}",
        ty("shares").class_name
    );
    assert!(
        std::ptr::eq(ty("uncounted"), &MATRIX),
        "{}",
        ty("uncounted").class_name
    );
    assert_eq!(out.get("shares").dim(), (4, 1));
    assert_eq!(out.get("uncounted").dim(), (1, 1));
}

#[tokio::test]
async fn test_an_old_degree_literal_names_nothing_a_black_colour_and_share_0() {
    let out = run(
        &cells(&[(RED, 6), (GREEN, 6)]),
        &lit("[[1, 29, 40], [1, 0.3958, 0.111]]"),
        "uncounted \"off\"; ",
        "",
    )
    .await;
    assert!(all_zero(out.colors().slice(s![0..1, ..])));
    approx(&out.shares(), &[0.0, 0.5, 0.5], 1e-6);
    assert!((out.uncounted() - 0.5).abs() <= 1e-6);
}

#[tokio::test]
async fn test_the_extra_slot_2_0_nan_is_the_neutral_cells_mean_colour() {
    let picture = cells(&[(GREY, 6), ([0.45, 0.5, 0.55], 6), (RED, 4)]);
    let out = run_plain(
        &picture,
        &slot_rows(&[[2.0, 0.0, NAN], [1.0, 0.0819, 0.111]]),
    )
    .await;
    let table = measure(
        &read_cells_rows(Model::Srgb, picture.view()).expect("cells"),
        0.07,
    )
    .expect("a table");
    let table = wide(table.data());
    let n = table[[NEUTRAL_ROW, 0]];
    for c in 0..3 {
        let want = table[[NEUTRAL_ROW, 2 + c]] / n;
        assert!((out.colors()[[0, c]] - want).abs() <= 1e-6, "{c}");
    }
    approx(&out.shares(), &[12.0 / 16.0, 4.0 / 16.0, 0.0], 1e-6);
}

#[tokio::test]
async fn test_uncounted_is_spread_over_the_slots_or_counted_off() {
    let picture = cells(&[(RED, 80), (GREY, 40), (BLACK, 24)]);
    for (rest, shares) in [
        ("spread", [120.0 / 144.0, 24.0 / 144.0]),
        ("off", [80.0 / 144.0, 64.0 / 144.0]),
    ] {
        let out = run(
            &picture,
            &lit("[[1, 0.0819, 0.111]]"),
            &format!("uncounted \"{rest}\"; "),
            "",
        )
        .await;
        approx(&out.shares(), &shares, 1e-6);
        assert!((out.uncounted() - 40.0 / 144.0).abs() <= 1e-6); // the greys: in no slot
        assert!((out.shares().iter().sum::<f64>() - 1.0).abs() <= 1e-6);
    }
}

#[tokio::test]
async fn test_overlapping_slots_count_a_cell_in_each() {
    let bins = one_per_bin();
    let slots = Slots::Literal(literal(
        matrix(&[
            [1.0, (100.5 / 360.0) as f32, (40.0 / 360.0) as f32],
            [1.0, (110.5 / 360.0) as f32, (40.0 / 360.0) as f32],
        ])
        .view(),
    ));
    let out = run(&bins, &slots, "uncounted \"off\"; ", "").await;
    // 30 shared bins count in both
    approx(&out.shares()[..2], &[40.0 / 360.0, 40.0 / 360.0], 1e-6);
    assert!((out.uncounted() - (1.0 - 80.0 / 360.0)).abs() <= 1e-6);
    let out = run_plain(&bins, &slots).await;
    approx(&out.shares()[..2], &[0.5, 0.5], 1e-6); // spread: shared in proportion
}

#[tokio::test]
async fn test_outputs_have_k_plus_one_rows_for_any_k() {
    for k in [1_usize, 2, 5] {
        let slots = Slots::Rows(Array2::from_shape_fn((k, 3), |(_, c)| {
            if c == 0 {
                0.0
            } else {
                NAN
            }
        }));
        let out = run_plain(&cells(&[(RED, 10), (BLACK, 10)]), &slots).await;
        assert_eq!(out.colors().dim(), (k + 1, 3));
        assert_eq!(out.get("shares").dim(), (k + 1, 1));
        let mut want = vec![0.0; k];
        want.push(1.0); // no slot counts: all off
        approx_default(&out.shares(), &want);
    }
}

// --- With HueSlots on slots, as Palette wires them -------------------------------------------

#[tokio::test]
async fn test_a_mostly_black_picture_lights_only_its_coloured_part() {
    let out = run_plain(
        &cells(&[(BLACK, 90), (RED, 10)]),
        &Slots::Decided("count 4;"),
    )
    .await;
    // count slots, then the off row
    assert_eq!(out.colors().dim(), (5, 3));
    assert_eq!(out.get("shares").dim(), (5, 1));
    approx_default(&out.shares(), &[0.1, 0.0, 0.0, 0.0, 0.9]);
    assert!(near(out.lifted().row(0), RED, 0.03));
    assert!(all_zero(out.lifted().slice(s![1.., ..])));
}

#[tokio::test]
async fn test_video_black_and_its_noise_are_off() {
    // Black in limited-range video: OKLab L 0.173
    let limited_black = [16.0 / 255.0; 3];
    for rest in ["spread", "off"] {
        let out = run(
            &cells(&[(limited_black, 130), (RED, 14)]),
            &Slots::Decided("count 4;"),
            &format!("uncounted \"{rest}\"; "),
            "",
        )
        .await;
        approx(&out.shares(), &of_144(&[14.0, 0.0, 0.0, 0.0, 130.0]), 1e-6);
    }
    // Noise of 3/255 round 10/255
    let mut rng = Noise::new(0);
    let noisy_black = noisy(&mut rng, 10.0 / 255.0, 3.0 / 255.0, 130);
    let picture = picture(&[(noisy_black, 1), (colour(RED), 14)]);
    let out = run_plain(&picture, &Slots::Decided("count 4;")).await;
    // No grey or green
    approx(&out.shares(), &of_144(&[14.0, 0.0, 0.0, 0.0, 130.0]), 1e-6);
    assert!(all_zero(out.colors().slice(s![1..5, ..])));
}

#[tokio::test]
async fn test_a_deep_blue_is_as_lit_as_a_grey_of_the_same_level() {
    // The dark limit is the largest sRGB channel, the same for every hue
    for c in [[0.0, 0.0, 0.35], [0.35, 0.35, 0.35], [0.35, 0.0, 0.0]] {
        let out = run_plain(&cells(&[(c, 144)]), &Slots::Decided("count 2;")).await;
        approx_default(&out.shares(), &[1.0, 0.0, 0.0]);
    }
    // Under 0.11: dark
    let out = run_plain(
        &cells(&[([0.0, 0.0, 0.1], 144)]),
        &Slots::Decided("count 2;"),
    )
    .await;
    approx_default(&out.shares(), &[0.0, 0.0, 1.0]);
}

#[tokio::test]
async fn test_a_snowy_picture_is_a_pale_slot_not_off() {
    // Lit, near-white, slightly blue: chroma over lightness about 0.04
    let snow = [0.85, 0.9, 1.0];
    assert!(srgb_saturation(snow) < 0.07);
    let out = run_plain(
        &cells(&[(snow, 120), ([0.95, 0.95, 0.95], 24)]),
        &Slots::Decided("count 4;"),
    )
    .await;
    approx_default(&out.shares(), &[1.0, 0.0, 0.0, 0.0, 0.0]);
    let lifted = out.lifted().row(0);
    let max = lifted.iter().copied().fold(f64::MIN, f64::max);
    let min = lifted.iter().copied().fold(f64::MAX, f64::min);
    assert!(
        (max - 1.0).abs() <= 1e-4 && min > 0.8,
        "white or pale: {lifted}"
    );
    assert!(lifted[2] > lifted[0], "with the snow's blue tint: {lifted}");
}

#[tokio::test]
async fn test_greys_share_one_neutral_slot_and_black_is_off() {
    let (bluish_grey, very_dark_blue) = ([0.45, 0.5, 0.55], [0.0, 0.0, 0.09]);
    let picture = cells(&[
        (BLACK, 40),
        (GREY, 30),
        (bluish_grey, 10),
        (very_dark_blue, 10),
        (BLUE, 30),
        (RED, 24),
    ]);
    let out = run_plain(&picture, &Slots::Decided("count 4; vividness 0;")).await;
    // Rows by rank (the greys 40, blue 30, red 24), an unused row, the off row
    approx_default(&out.shares(), &of_144(&[40.0, 30.0, 24.0, 0.0, 50.0]));
    // The greys' mean colour at full brightness: near white
    assert!(out.lifted().row(0).iter().all(|&v| v > 0.9));
    assert!(near(out.lifted().row(1), BLUE, 0.03) && near(out.lifted().row(2), RED, 0.03));
}

#[tokio::test]
async fn test_the_neutral_slot_is_white_or_a_pale_tint_and_never_doubles_a_hue() {
    let shadows = lch(0.3, 0.035, &[250.0]);
    let snow = lch(0.95, 0.02, &[250.0]);
    let out = run_plain(
        &picture(&[(shadows, 60), (snow, 84)]),
        &Slots::Decided("count 4;"),
    )
    .await;
    approx(&out.shares()[..2], &[84.0 / 144.0, 60.0 / 144.0], 1e-6);
    // The neutral slot (snow): pale
    assert!(saturation(out.colors().row(0)) < 0.07);
    // The shadows' blue
    let blue = saturation(out.colors().row(1));
    assert!((blue - 0.035 / 0.3).abs() <= 0.02 * 0.035 / 0.3, "{blue}");
    // Chroma over lightness 0.068, hues 0 to 80
    let hues: Vec<f64> = (0..9).map(|h| f64::from(h) * 10.0).collect();
    let tints = lch(0.5, 0.034, &hues);
    let out = run_plain(&picture(&[(tints, 9)]), &Slots::Decided("count 1;")).await;
    approx_default(&out.shares()[..1], &[1.0]);
    assert!(saturation(out.colors().row(0)) < 0.07);
}

#[tokio::test]
async fn test_min_saturation_of_hue_histogram_sets_which_cells_are_neutral() {
    // Chroma over lightness 0.042 and 0.03
    let two = cells(&[([0.45, 0.5, 0.55], 72), ([0.55, 0.5, 0.48], 72)]);
    let out = run(
        &two,
        &Slots::Decided("count 2;"),
        "",
        "min_saturation 0.07; ",
    )
    .await;
    approx_default(&out.shares(), &[1.0, 0.0, 0.0]); // both neutral: one slot
    let out = run(
        &two,
        &Slots::Decided("count 2;"),
        "",
        "min_saturation 0.02; ",
    )
    .await;
    approx_default(&out.shares(), &[0.5, 0.5, 0.0]); // both coloured: two hues
                                                     // Noise of one 8-bit step on a grey: neutral even at the minimum
    let mut rng = Noise::new(5);
    for grey in [64.0 / 255.0, 0.5, 0.95] {
        let cells = noisy(&mut rng, grey, 1.0 / 255.0, 144);
        let out = run(
            &cells,
            &Slots::Decided("count 2;"),
            "",
            "min_saturation 0.02; ",
        )
        .await;
        approx_default(&out.shares(), &[1.0, 0.0, 0.0]);
        assert!(saturation(out.colors().row(0)) < 0.02, "grey {grey}");
    }
}

#[tokio::test]
async fn test_neutral_cells_with_no_neutral_slot_are_uncounted_like_any_other() {
    // count 1: red outscores the greys
    let picture = cells(&[(RED, 80), (GREY, 40), (BLACK, 24)]);
    let out = run_plain(&picture, &Slots::Decided("count 1;")).await;
    assert!(near(out.lifted().row(0), RED, 0.03));
    // Spread: red lights the greys' part too
    approx_default(&out.shares(), &of_144(&[120.0, 24.0]));
    let out = run(
        &picture,
        &Slots::Decided("count 1;"),
        "uncounted \"off\"; ",
        "",
    )
    .await;
    // Off: the greys' part is off, like black
    approx_default(&out.shares(), &of_144(&[80.0, 64.0]));
    let out = run_plain(
        &cells(&[(RED, 60), (BLUE, 30), (GREY, 30), (BLACK, 24)]),
        &Slots::Decided("count 2;"),
    )
    .await;
    approx_default(&out.shares(), &of_144(&[80.0, 40.0, 24.0]));
}

#[tokio::test]
async fn test_uncounted_is_the_lit_part_in_no_slot() {
    // 30 degrees from red: outside red's slice
    let other = lch(0.7, 0.1, &[29.0 + 30.0]);
    for rest in ["spread", "off"] {
        let picture = picture(&[
            (colour(RED), 100),
            (other.clone(), 4),
            (colour(GREY), 16),
            (colour(BLACK), 24),
        ]);
        let out = run(
            &picture,
            &Slots::Decided("count 3;"),
            &format!("uncounted \"{rest}\"; "),
            "",
        )
        .await;
        let slots = out.get("slots");
        // Red, the neutral slot, empty
        assert_eq!(slots.column(0).to_vec(), [1.0, 2.0, 0.0]);
        assert!((slots[[0, 1]] * 360.0 - srgb_hue(RED)).abs() <= 1.0);
        // The other hue: in no slice
        assert!((out.uncounted() - 4.0 / 144.0).abs() <= 1e-6);
        let off = 24.0 / 144.0 + if rest == "off" { 4.0 / 144.0 } else { 0.0 };
        let shares = out.shares();
        assert!((shares[shares.len() - 1] - off).abs() <= 1e-6, "{rest}");
        assert!((shares.iter().sum::<f64>() - 1.0).abs() <= 1e-6);
        assert!(shares.iter().all(|&s| s >= 0.0));
    }
    // All dark: only the off row
    let out = run_plain(&cells(&[(BLACK, 144)]), &Slots::Decided("count 2;")).await;
    assert_eq!(out.get("slots").column(0).to_vec(), [0.0, 0.0]);
    approx_default(&out.shares(), &[0.0, 0.0, 1.0]);
    assert_eq!(out.uncounted(), 0.0);
}

// --- Literal slots: a fixed hue meter --------------------------------------------------------

/// A flat 3 x 1 matrix is not regrouped into one slot (that is Reshape's job). The inner
/// `SlotSum`'s width check reaches through the graph type's input to the config's own
/// `connect meter slots` line (errata E14).
#[test]
fn test_slots_of_another_width_do_not_load_and_the_error_is_on_the_connect_line() {
    for text in ["[[1], [0.08], [0.11]]", "[[1, 0.08, 0.11, 5]]"] {
        let config = config(&cells(&[(RED, 1)]), &lit(text), "", "");
        let error = parse_config(&config).expect_err("refused");
        assert!(
            error
                .message
                .contains("Component mismatch: meter.out emits"),
            "{}",
            error.message
        );
        // node HueSlice slice { ...; connect meter slots; }
        assert_eq!(error.line, 6, "{}", error.message);
        let connection = error.connection.as_ref().expect("a connection");
        assert_eq!(connection.target.node, "slice/slots");
    }
}

#[tokio::test]
async fn test_a_row_that_is_not_a_valid_range_or_extra_slot_is_empty() {
    let picture = cells(&[(RED, 48), (GREEN, 48), (GREY, 48)]);
    let green = [1.0, (142.5 / 360.0) as f32, (22.0 / 360.0) as f32];
    let width = (22.0 / 360.0) as f32;
    let deg = |d: f64| (d / 360.0) as f32;
    let bad_rows = [
        // A NaN centre is no centre, not 0
        [1.0, NAN, width],
        [1.0, NAN, deg(60.0)],
        [7.0, deg(10.5), width],
        [7.0, deg(29.5), width],
        [1.0, deg(29.5), NAN],
        [1.0, deg(29.5), deg(0.4)],
        [0.0, deg(29.5), width],
        [NAN, deg(29.5), width],
        [1.0, f32::INFINITY, width],
        [1.0, 29.0, 40.0],
        [2.0, NAN, NAN],
    ];
    for bad in bad_rows {
        let out = run(
            &picture,
            &slot_rows(&[bad, green]),
            "uncounted \"off\"; ",
            "",
        )
        .await;
        approx(&out.shares(), &[0.0, 1.0 / 3.0, 2.0 / 3.0], 1e-6);
        assert!(all_zero(out.colors().slice(s![0..1, ..])), "{bad:?}");
        // Red and grey: in no slot
        assert!((out.uncounted() - 2.0 / 3.0).abs() <= 1e-6, "{bad:?}");
    }
    // Kinds, indices, widths round
    let out = run(
        &picture,
        &slot_rows(&[[2.0, 0.2, NAN], [1.2, deg(29.5), deg(22.4)]]),
        "uncounted \"off\"; ",
        "",
    )
    .await;
    approx(&out.shares(), &[1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0], 1e-6);
}

#[tokio::test]
async fn test_a_range_slot_counts_exactly_its_bins_and_one_that_counts_no_cell_is_black() {
    let bins = one_per_bin();
    let slot = |centre: f64, width: f64| {
        Slots::Literal(literal(
            matrix(&[[1.0, (centre / 360.0) as f32, (width / 360.0) as f32]]).view(),
        ))
    };
    for (centre, width, count) in [
        (10.5, 22.0, 22.0),
        (359.5, 5.0, 5.0),
        (100.5, 1.0, 1.0),
        (100.5, 21.6, 22.0),
    ] {
        let out = run(&bins, &slot(centre, width), "uncounted \"off\"; ", "").await;
        assert!((out.shares()[0] - count / 360.0).abs() <= 1e-6, "{centre}");
    }
    let out = run(&bins, &slot(200.5, 22.0), "uncounted \"off\"; ", "").await;
    assert!(out.colors()[[0, 0]] > 0.5); // a slot that counts cells: its colour lit
    let out = run_plain(
        &cells(&[(RED, 10)]),
        &slot_rows(&[
            [1.0, (200.5 / 360.0) as f32, (22.0 / 360.0) as f32],
            [2.0, 0.0, NAN],
        ]),
    )
    .await;
    // A slot that counts no cell is black
    assert!(all_zero(out.colors().slice(s![0..2, ..])));
    approx_default(&out.shares(), &[0.0, 0.0, 1.0]);
}

#[test]
fn test_the_docs_hue_slice_example_builds() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/nodes.md");
    let docs = std::fs::read_to_string(path).expect("docs/nodes.md");
    let section = docs
        .split_once("## Graph types shipped with rasl")
        .expect("the section")
        .1
        .split_once("### HueSlice")
        .expect("HueSlice")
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
    assert_eq!(plan.input_counts.get(&key("rgb/shares", "parts")), Some(&3));
    assert_eq!(plan.input_counts.get(&key("show", "dmx")), Some(&4));
}
