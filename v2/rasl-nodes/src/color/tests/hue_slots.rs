//! The HueSlots and HueSlice pipeline tests of Python's `tests/nodes/test_slot_picker_node.py`,
//! ported by name: the nodes of the two graph types wired as `rasl:palette` wires them
//! (`Decide`, `Slice`), fed hue tables of pictures and read through Lift (`Pair`).
//!
//! The SlotPicker contract half of that file is in `effects/slot_picker.rs`; the tests that
//! load a config (`parse_config`) belong to the config layer.
//!
//! Noise: Python draws it with numpy's `default_rng(seed).normal`; these tests draw the same
//! distribution from the seeded PCG64 stream by Box-Muller, so the noise is not bit-equal to
//! Python's. Each test asserts a property of any noise of that size, as Python's do.

use std::time::Instant;

use ndarray::{s, Array1, Array2, ArrayView2};
use rasl_color::hue_table::{DARK_ROW, NEUTRAL_ROW};
use rasl_graph::testing::TestIo;
use rasl_graph::{Acquired, FrameHeader, Node, NodeError, PortIo, TickContext};
use rasl_signal::bins::SlotKind;
use rasl_signal::rng::Generator;
use rasl_signal::{Frame, MatrixPayload};
use serde_json::json;

use super::*;
use crate::color::accent::MinSaturationConfig;
use crate::color::hue_color::HueColorNode;
use crate::color::hue_histogram::HueHistogramNode;
use crate::color::lift::LiftNode;
use crate::color::PlainConfig;
use crate::effects::math::{MathConfig, MathNode};
use crate::effects::pad_rows::{PadRowsConfig, PadRowsNode};
use crate::effects::select_columns::{SelectColumnsConfig, SelectColumnsNode};
use crate::effects::shares::{SharesConfig, SharesNode};
use crate::effects::slot_picker::{SlotPickerConfig, SlotPickerNode, DEFAULT_WIDTH};
use crate::effects::slot_sum::{SlotSumConfig, SlotSumNode};
use crate::support::testing::{reload, Reloaded};

const DT: f64 = 0.025;

const RED: [f32; 3] = [1.0, 0.0, 0.0]; // OKLCH hue 29
const GREEN: [f32; 3] = [0.0, 1.0, 0.0]; // hue 142
const BLUE: [f32; 3] = [0.0, 0.0, 1.0]; // hue 264
const YELLOW: [f32; 3] = [1.0, 1.0, 0.0];
const CYAN: [f32; 3] = [0.0, 1.0, 1.0];
const MAGENTA: [f32; 3] = [1.0, 0.0, 1.0];
const BLACK: [f32; 3] = [0.0, 0.0, 0.0];
const GREY: [f32; 3] = [0.5, 0.5, 0.5];

const HUE: i32 = SlotKind::Range as i32;
const NEUTRAL: i32 = SlotKind::Extra as i32;
const EMPTY: i32 = SlotKind::Empty as i32;

// --- helpers ---------------------------------------------------------------------------------

/// OKLab rows of sRGB rows.
fn lab(srgb: ArrayView2<'_, f32>) -> Array2<f32> {
    conv(srgb, Model::Srgb, Model::Oklab)
}

/// OKLCH hue of each sRGB row, in degrees 0..360.
fn hue_deg(srgb: ArrayView2<'_, f32>) -> Vec<f64> {
    lab(srgb)
        .rows()
        .into_iter()
        .map(|r| {
            (r[2] as f64)
                .atan2(r[1] as f64)
                .to_degrees()
                .rem_euclid(360.0)
        })
        .collect()
}

/// OKLCH chroma over OKLab lightness of each sRGB row.
fn saturation(srgb: ArrayView2<'_, f32>) -> Vec<f64> {
    lab(srgb)
        .rows()
        .into_iter()
        .map(|r| (r[1] as f64).hypot(r[2] as f64) / r[0] as f64)
        .collect()
}

/// numpy's `allclose(row, target, atol)`.
fn near_atol(row: ndarray::ArrayView1<'_, f32>, target: [f32; 3], atol: f64) -> bool {
    row.iter()
        .zip(target)
        .all(|(&a, b)| ((a - b) as f64).abs() <= atol + 1e-5 * (b as f64).abs())
}

fn near(row: ndarray::ArrayView1<'_, f32>, target: [f32; 3]) -> bool {
    near_atol(row, target, 0.03)
}

/// pytest's `approx` of two lists: relative 1e-6 (or `abs`), element by element.
fn approx(actual: &[f64], expected: &[f64], abs: f64) {
    assert_eq!(actual.len(), expected.len(), "{actual:?} vs {expected:?}");
    for (a, e) in actual.iter().zip(expected) {
        let tol = (1e-6 * e.abs()).max(abs).max(1e-12);
        assert!((a - e).abs() <= tol, "{actual:?} vs {expected:?}");
    }
}

/// Column 0 as f64.
fn col0(m: &Array2<f32>) -> Vec<f64> {
    m.column(0).iter().map(|&v| v as f64).collect()
}

/// Parts over a whole.
fn over(parts: &[f64], whole: f64) -> Vec<f64> {
    parts.iter().map(|p| p / whole).collect()
}

/// One sRGB row of an OKLCH colour (clipped), as Python's `_lch` of one hue.
fn lc(lightness: f64, chroma: f64, hue: f64) -> [f32; 3] {
    let row = lch(lightness, chroma, &[hue]);
    [row[[0, 0]], row[[0, 1]], row[[0, 2]]]
}

/// `frame` through the connect slice `[start~end]`: its rows start..end - 1.
fn rows_of(frame: &Frame, start: usize, end: usize) -> Frame {
    let data = frame.payload().as_matrix().unwrap().data();
    frame.with_payload(MatrixPayload::new(
        data.slice(s![start..end, ..]).to_owned(),
    ))
}

/// Normal noise from a seeded PCG64 stream (Box-Muller).
struct Noise {
    rng: Generator,
    spare: Option<f64>,
}

impl Noise {
    fn new(seed: u128) -> Self {
        Self {
            rng: Generator::new(seed),
            spare: None,
        }
    }

    fn normal(&mut self, sigma: f64) -> f64 {
        if let Some(z) = self.spare.take() {
            return z * sigma;
        }
        let u1 = 1.0 - self.rng.random_f64();
        let u2 = self.rng.random_f64();
        let r = (-2.0 * u1.ln()).sqrt();
        let (s, c) = (std::f64::consts::TAU * u2).sin_cos();
        self.spare = Some(r * s);
        r * c * sigma
    }

    /// `clip(data + normal(0, sigma), 0, 1)`.
    fn add(&mut self, data: &Array2<f32>, sigma: f64) -> Array2<f32> {
        data.mapv(|v| ((v as f64 + self.normal(sigma)).clamp(0.0, 1.0)) as f32)
    }
}

/// A node's ports for a test: frames written to an input stay there, as on a port; the
/// ports never written are unconnected (as in the graph types, whose wiring leaves them so).
struct Ports {
    inner: TestIo,
    wired: Vec<String>,
}

impl PortIo for Ports {
    fn read(&self, port: &str) -> Result<Option<&Frame>, NodeError> {
        self.inner.read(port)
    }
    fn write(&mut self, port: &str, frame: Frame) -> Result<(), NodeError> {
        self.inner.write(port, frame)
    }
    fn acquire_with(
        &mut self,
        port: &str,
        rows: usize,
        components: Option<usize>,
    ) -> Result<Acquired<'_>, NodeError> {
        self.inner.acquire_with(port, rows, components)
    }
    fn commit(&mut self, port: &str, header: &FrameHeader) -> Result<(), NodeError> {
        self.inner.commit(port, header)
    }
    fn previous(&self, port: &str) -> Option<ndarray::ArrayView2<'_, f32>> {
        self.inner.previous(port)
    }
    fn connected(&self, port: &str) -> bool {
        self.wired.iter().any(|w| w == port)
    }
}

/// A node and its ports.
struct Stage<N: Node> {
    node: N,
    io: Ports,
}

impl<N: Node> Stage<N> {
    fn new(node: N) -> Self {
        let io = Ports {
            inner: TestIo::for_node(&node),
            wired: Vec::new(),
        };
        Self { node, io }
    }

    fn put(&mut self, port: &str, frame: Frame) {
        if !self.io.wired.iter().any(|w| w == port) {
            self.io.wired.push(port.to_string());
        }
        self.io.inner.set(port, frame);
    }

    /// One pull; the frame written on `out` by it, if any.
    fn run(&mut self, tick: &TickContext, out: &str) -> Option<Frame> {
        let before = self.io.inner.written(out).len();
        self.node.pull(tick, &mut self.io).unwrap();
        self.io.inner.publish();
        (self.io.inner.written(out).len() > before)
            .then(|| self.io.inner.last(out).unwrap().clone())
    }

    /// Frames written on `out` so far.
    fn count(&self, out: &str) -> usize {
        self.io.inner.written(out).len()
    }

    /// The frame written on `out` by the last pull that wrote it.
    fn last(&self, out: &str) -> Option<Frame> {
        self.io.inner.last(out).cloned()
    }
}

fn select(id: &str, column: i64) -> Stage<SelectColumnsNode> {
    let c = SelectColumnsConfig::parse(&json!({"id": id, "columns": [column]})).unwrap();
    Stage::new(SelectColumnsNode::new(&c))
}

fn math(id: &str, operation: &str, constant_b: Option<f64>) -> Stage<MathNode> {
    let mut v = json!({"id": id, "operation": operation, "clamp": false});
    if let Some(b) = constant_b {
        v["constant_b"] = json!(b);
    }
    Stage::new(MathNode::new(&MathConfig::parse(&v).unwrap()))
}

fn plain(id: &str) -> PlainConfig {
    crate::support::parse(&json!({"id": id})).unwrap()
}

/// HueSlots' settings, HueSlice's `uncounted` and the pictures' smoothing (Python's `Pair`
/// keywords).
#[derive(Clone)]
struct Settings {
    count: i64,
    slice_width: f64,
    min_coverage: f64,
    vividness: f64,
    stickiness: f64,
    smoothing: f64,
    min_saturation: f64,
    uncounted: &'static str,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            count: 4,
            slice_width: DEFAULT_WIDTH,
            min_coverage: 0.03,
            vividness: 1.0,
            stickiness: 1.2,
            smoothing: 0.3,
            min_saturation: 0.07,
            uncounted: "spread",
        }
    }
}

fn picker_config(s: &Settings) -> serde_json::Value {
    json!({
        "id": "pick", "count": s.count, "extras": 1, "width": s.slice_width,
        "min_coverage": s.min_coverage, "stickiness": s.stickiness,
    })
}

/// The nodes of the `HueSlots` graph type (`rasl:palette`), wired as it wires them, pulled in
/// order. `SelectColumns` takes the table's n and chroma columns; `Math` scores each row
/// n + vividness x chroma x 5; `SlotPicker` (extras 1) reads rows 0..360 of both (`[0~361]`:
/// the hue bins and the neutral row).
struct Decide {
    n: Stage<SelectColumnsNode>,
    chroma: Stage<SelectColumnsNode>,
    per_scale: Stage<MathNode>,
    boost: Stage<MathNode>,
    score: Stage<MathNode>,
    node: Stage<SlotPickerNode>,
}

impl Decide {
    fn new(s: &Settings) -> Self {
        let picker = SlotPickerConfig::parse(&picker_config(s)).unwrap();
        Self {
            n: select("n", 0),
            chroma: select("chroma", 5),
            per_scale: math("per_scale", "multiply", Some(5.0)),
            boost: math("boost", "multiply", Some(s.vividness)),
            score: math("score", "add", None),
            node: Stage::new(SlotPickerNode::new(&picker)),
        }
    }

    /// A new table on the `table` input.
    fn write_table(&mut self, frame: &Frame) {
        self.n.put("input", frame.clone());
        self.chroma.put("input", frame.clone());
    }

    /// One pull of every node in order; the `slots` written (None before a table).
    fn pull(&mut self, tick: &TickContext) -> Option<Frame> {
        let n = self.n.run(tick, "out");
        let chroma = self.chroma.run(tick, "out");
        if let (Some(n), Some(chroma)) = (n, chroma) {
            self.per_scale.put("a", chroma);
            let scaled = self.per_scale.run(tick, "out").unwrap();
            self.boost.put("a", scaled);
            let boosted = self.boost.run(tick, "out").unwrap();
            self.score.put("a", n.clone());
            self.score.put("b", boosted);
            let score = self.score.run(tick, "out").unwrap();
            self.node.put("cover", rows_of(&n, 0, NEUTRAL_ROW + 1));
            self.node.put("score", rows_of(&score, 0, NEUTRAL_ROW + 1));
        }
        self.node.run(tick, "slots")
    }
}

/// HueSlice's outputs on one pull.
#[derive(Default)]
struct Outputs {
    colors: Option<Frame>,
    shares: Option<Frame>,
    uncounted: Option<Frame>,
    slots: Option<Frame>,
}

/// The nodes of the `HueSlice` graph type (`rasl:palette`), wired as it wires them, pulled in
/// order. `SlotSum` (extras 2) and `HueColor` read the slots; `PadRows` appends the off row;
/// `SelectColumns` takes the n column of the sums and of the table, whose dark row `Shares`
/// takes as its off part.
struct Slice {
    sums: Stage<SlotSumNode>,
    color: Stage<HueColorNode>,
    colors: Stage<PadRowsNode>,
    parts: Stage<SelectColumnsNode>,
    n: Stage<SelectColumnsNode>,
    shares: Stage<SharesNode>,
}

impl Slice {
    fn new(uncounted: &str) -> Self {
        let sums = SlotSumConfig::parse(&json!({"id": "sums", "extras": 2})).unwrap();
        let colors = PadRowsConfig::parse(&json!({"id": "colors", "rows": 1})).unwrap();
        let shares: SharesConfig =
            crate::support::parse(&json!({"id": "shares", "rest": uncounted})).unwrap();
        Self {
            sums: Stage::new(SlotSumNode::new(&sums)),
            color: Stage::new(HueColorNode::new(&plain("color"))),
            colors: Stage::new(PadRowsNode::new(&colors)),
            parts: select("parts", 0),
            n: select("n", 0),
            shares: Stage::new(SharesNode::new(&shares)),
        }
    }

    /// A new table on the `table` input.
    fn write_table(&mut self, frame: &Frame) {
        self.sums.put("table", frame.clone());
        self.n.put("input", frame.clone());
    }

    /// One pull with `slots` on the `slots` input: each output.
    fn pull(&mut self, tick: &TickContext, slots: &Frame) -> Outputs {
        self.sums.put("slots", slots.clone());
        self.color.put("slots", slots.clone());
        let sums = self.sums.run(tick, "sums").unwrap();
        self.color.put("sums", sums.clone());
        self.parts.put("input", sums);
        let color = self.color.run(tick, "out").unwrap();
        self.colors.put("input", color);
        let colors = self.colors.run(tick, "out");
        let parts = self.parts.run(tick, "out").unwrap();
        let n = self.n.run(tick, "out").unwrap();
        self.shares.put("parts", parts);
        self.shares.put("off", rows_of(&n, DARK_ROW, DARK_ROW + 1)); // n[361~362]
        let before = self.shares.count("uncounted");
        let shares = self.shares.run(tick, "shares");
        let uncounted = (self.shares.count("uncounted") > before)
            .then(|| self.shares.last("uncounted").unwrap());
        Outputs {
            colors,
            shares,
            uncounted,
            slots: None,
        }
    }
}

/// Feeds HueSlots' nodes (`Decide`) and HueSlice's (`Slice`) the tables of pictures, smoothed
/// by `smoothing` s. Colours are read through Lift, as sRGB.
struct Pair {
    decide: Decide,
    slice: Slice,
    lift: Stage<LiftNode>,
    smoothing: f64,
    min_saturation: f64,
    state: Option<Array2<f64>>,
    last: Outputs,
    t: f64,
    pulls: u64,
}

impl Pair {
    fn new(s: Settings) -> Self {
        Self {
            decide: Decide::new(&s),
            slice: Slice::new(s.uncounted),
            lift: Stage::new(LiftNode::new(&plain("lift"))),
            smoothing: s.smoothing,
            min_saturation: s.min_saturation,
            state: None,
            last: Outputs::default(),
            t: 0.0,
            pulls: 0,
        }
    }

    /// The picker.
    fn node(&mut self) -> &mut SlotPickerNode {
        &mut self.decide.node.node
    }

    /// The smoothed table after the picture `srgb`.
    fn table(&mut self, srgb: &Array2<f32>) -> MatrixPayload {
        let measured = measure(srgb, self.min_saturation).data().mapv(|v| v as f64);
        let state = match self.state.take() {
            Some(state) if self.smoothing > 0.0 => {
                let k = 1.0 - (-DT / self.smoothing).exp();
                &state + &((&measured - &state) * k)
            }
            _ => measured,
        };
        let table = api::new_hue_table(state.mapv(|v| v as f32)).unwrap();
        self.state = Some(state);
        table
    }

    /// One pull with a new picture (sRGB rows); returns (colors at full brightness, shares).
    fn pull(&mut self, data: &Array2<f32>) -> (Array2<f32>, Array2<f32>) {
        let stamp = self.t + if self.pulls > 0 { DT } else { 0.0 };
        let table = self.table(data);
        self.pull_table(Some(Frame::new("t", stamp, table)))
    }

    /// One pull with a new table frame, or none.
    fn pull_table(&mut self, frame: Option<Frame>) -> (Array2<f32>, Array2<f32>) {
        if self.pulls > 0 {
            self.t += DT;
        }
        let tick = TickContext {
            tick: self.pulls,
            t: self.t,
            dt: if self.pulls > 0 { DT } else { 0.0 },
            wall_time: self.t,
        };
        if let Some(frame) = &frame {
            self.decide.write_table(frame);
            self.slice.write_table(frame);
        }
        let slots = self.decide.pull(&tick).expect("slots");
        self.last = self.slice.pull(&tick, &slots);
        self.pulls += 1;
        self.last.slots = Some(slots);
        let colors = self.last.colors.clone().expect("colors");
        let model = colors.payload().as_matrix().unwrap().payload_type();
        assert!(std::ptr::eq(model, &api::OKLAB));
        self.lift.put("input", colors);
        let lifted = self.lift.run(&tick, "out").unwrap();
        let lifted = lifted.payload().as_matrix().unwrap();
        assert!(std::ptr::eq(lifted.payload_type(), &api::OKLAB)); // Lift keeps the model
        (
            conv(lifted.data().view(), Model::Oklab, Model::Srgb),
            self.out("shares"),
        )
    }

    /// New pictures of the same `data` for `seconds`; returns the last pull's outputs.
    fn hold(&mut self, data: &Array2<f32>, seconds: f64) -> (Array2<f32>, Array2<f32>) {
        let mut result = None;
        for _ in 0..(seconds / DT).round() as usize {
            result = Some(self.pull(data));
        }
        result.unwrap()
    }

    /// The value written to `port` (HueSlice's, or SlotPicker's `slots`) on the last pull.
    fn out(&self, port: &str) -> Array2<f32> {
        let frame = match port {
            "colors" => &self.last.colors,
            "shares" => &self.last.shares,
            "uncounted" => &self.last.uncounted,
            "slots" => &self.last.slots,
            _ => panic!("no port {port}"),
        };
        frame
            .as_ref()
            .expect("written")
            .payload()
            .as_matrix()
            .unwrap()
            .data()
            .to_owned()
    }

    /// Each slot row's kind on the last pull.
    fn kinds(&self) -> Vec<i32> {
        self.out("slots")
            .column(0)
            .iter()
            .map(|&k| k as i32)
            .collect()
    }
}

fn pair(f: impl FnOnce(&mut Settings)) -> Pair {
    let mut s = Settings::default();
    f(&mut s);
    Pair::new(s)
}

/// The slots matrix of a577c2b's decision, in turns: (centre degree, width in degrees) a hue
/// slot; `count` rows, the rest empty.
fn slots_of(rows: &[(i32, i32)], count: usize) -> Array2<f32> {
    let mut out = Array2::from_elem((count, 3), f32::NAN);
    out.column_mut(0).fill(EMPTY as f32);
    for (j, (centre, width)) in rows.iter().enumerate() {
        out[[j, 0]] = HUE as f32;
        out[[j, 1]] = ((*centre as f64 + 0.5) / 360.0) as f32;
        out[[j, 2]] = (*width as f64 / 360.0) as f32;
    }
    out
}

/// Rows of OKLab colours at lightness 0.7 and chroma 0.08, `hues` degrees, each repeated
/// `n` times (`np.repeat`), as sRGB.
fn ring(hues: &[f64], n: usize) -> Array2<f32> {
    let lab = Array2::from_shape_fn((hues.len(), 3), |(r, c)| {
        let h = hues[r].to_radians();
        (match c {
            0 => 0.7,
            1 => 0.08 * h.cos(),
            _ => 0.08 * h.sin(),
        }) as f32
    });
    let srgb = conv(lab.view(), Model::Oklab, Model::Srgb);
    Array2::from_shape_fn((hues.len() * n, 3), |(r, c)| srgb[[r / n, c]])
}

/// Python's `_edge_gap`: the least distance, in degrees, from a coloured cell's OKLCH hue to a
/// whole degree.
fn edge_gap(srgb: &Array2<f32>) -> f64 {
    lab(srgb.view())
        .rows()
        .into_iter()
        .filter(|r| (r[1] as f64).hypot(r[2] as f64) > 0.01)
        .map(|r| {
            let d = (r[2] as f64).atan2(r[1] as f64).to_degrees();
            (d - d.round()).abs()
        })
        .fold(0.5, f64::min)
}

// --- Which hues make the cut, and their slices ----------------------------------------------

#[test]
fn test_more_hues_than_slots_keeps_the_strongest_and_never_averages_them() {
    let picture = cells(&[(RED, 60), (BLUE, 50), (GREEN, 34)]);
    let (colors, shares) = pair(|s| s.count = 2).pull(&picture);
    assert!(near(colors.row(0), RED) && near(colors.row(1), BLUE)); // no orange from red and green
    approx(&col0(&shares), &over(&[60.0, 50.0, 0.0], 110.0), 0.0);
    let (_, shares) = pair(|s| {
        s.count = 2;
        s.uncounted = "off";
    })
    .pull(&picture);
    approx(&col0(&shares), &over(&[60.0, 50.0, 34.0], 144.0), 0.0); // or green's part is off
}

#[test]
fn test_a_hue_outside_every_slice_is_not_counted() {
    let other = lc(0.7, 0.1, 29.0 + 30.0); // 30 degrees from red: no 22-degree slice holds both
    let picture = cells(&[(RED, 100), (other, 20), (BLACK, 24)]);
    let (colors, shares) = pair(|s| s.count = 1).pull(&picture);
    assert!(near(colors.row(0), RED)); // red's colour comes from its own slice only
    approx(&col0(&shares), &over(&[120.0, 24.0], 144.0), 0.0);
    let (_, shares) = pair(|s| {
        s.count = 1;
        s.uncounted = "off";
    })
    .pull(&picture);
    approx(&col0(&shares), &over(&[100.0, 44.0], 144.0), 0.0);
    let (colors, shares) = pair(|s| {
        s.count = 1;
        s.slice_width = 40.0 / 360.0;
        s.uncounted = "off";
    })
    .pull(&picture);
    approx(&col0(&shares), &over(&[120.0, 24.0], 144.0), 0.0); // a wider slice takes it in
    let h = hue_deg(colors.slice(s![..1, ..]))[0];
    assert!(29.0 < h && h < 59.0, "{h}");
    let width = SlotPickerConfig::parse(&json!({"id": "pick"}))
        .unwrap()
        .width;
    approx(&[width], &[22.0 / 360.0], 0.0); // in turns: about 0.061
}

#[test]
fn test_two_hues_closer_than_a_slice_width_share_one_slice_and_both_count() {
    for gap in [12.0, 15.0, 18.0, 21.0] {
        let picture = cells(&[
            (lc(0.8, 0.15, 100.0), 50),
            (lc(0.8, 0.15, 100.0 + gap), 50),
            (lc(0.6, 0.15, 250.0), 20),
            (BLACK, 24),
        ]);
        for uncounted in ["spread", "off"] {
            let (colors, shares) = pair(|s| {
                s.count = 4;
                s.uncounted = uncounted;
            })
            .pull(&picture);
            approx(
                &col0(&shares),
                &over(&[100.0, 20.0, 0.0, 0.0, 24.0], 144.0),
                1e-6,
            );
            let h = hue_deg(colors.slice(s![..1, ..]))[0];
            assert!(
                (h - (100.0 + gap / 2.0)).abs() <= 1.5,
                "{gap} {uncounted}: {h}"
            );
        }
    }
}

#[test]
fn test_a_slice_is_centred_on_its_hue_so_a_faint_neighbour_joins_it_later() {
    let mut d = pair(|s| {
        s.count = 2;
        s.smoothing = 0.0;
        s.uncounted = "off";
    });
    d.pull(&cells(&[(lc(0.8, 0.15, 100.0), 100), (BLACK, 44)]));
    for neighbour in [108.0, 92.0] {
        let (_, shares) = d.pull(&cells(&[
            (lc(0.8, 0.15, 100.0), 100),
            (lc(0.8, 0.15, neighbour), 3),
            (BLACK, 41),
        ]));
        approx(&col0(&shares), &over(&[103.0, 0.0, 41.0], 144.0), 1e-6);
    }
}

#[test]
fn test_one_coloured_cell_among_greys_takes_no_slot_and_nothing_flips() {
    let mut d = pair(|_| {});
    let mut noise = Noise::new(3);
    let mut seen: Vec<Array1<f32>> = Vec::new();
    for n in 0..60 {
        let one = if n % 2 == 1 { RED } else { BLUE };
        let picture = noise.add(&cells(&[(GREY, 143), (one, 1)]), 1.0 / 255.0);
        let (colors, shares) = d.pull(&picture);
        approx(&col0(&shares), &[1.0, 0.0, 0.0, 0.0, 0.0], 1e-6);
        seen.push(colors.row(0).to_owned());
    }
    // the one slot holds its colour
    let ptp = (0..3)
        .map(|c| {
            let v: Vec<f32> = seen.iter().map(|r| r[c]).collect();
            v.iter().cloned().fold(f32::MIN, f32::max) - v.iter().cloned().fold(f32::MAX, f32::min)
        })
        .fold(0.0f32, f32::max);
    assert!(ptp < 0.01, "{ptp}");
}

#[test]
fn test_a_hue_needs_min_coverage_of_the_whole_picture() {
    let picture = cells(&[(GREY, 100), (BLUE, 40), (RED, 4)]); // red: 2.8% of the picture
    let (_, shares) = pair(|s| s.vividness = 0.0).pull(&picture);
    approx(
        &col0(&shares),
        &over(&[100.0, 40.0, 0.0, 0.0, 0.0], 140.0),
        0.0,
    ); // red is not counted
    let (_, shares) = pair(|s| {
        s.vividness = 0.0;
        s.min_coverage = 0.02;
    })
    .pull(&picture);
    approx(
        &col0(&shares),
        &over(&[100.0, 40.0, 4.0, 0.0, 0.0], 144.0),
        0.0,
    );
}

#[test]
fn test_a_lit_picture_with_no_hue_over_the_limit_still_shows_its_best_hue() {
    for uncounted in ["spread", "off"] {
        let (_, shares) = pair(|s| {
            s.count = 2;
            s.uncounted = uncounted;
        })
        .pull(&cells(&[(BLACK, 140), (RED, 4)]));
        approx(&col0(&shares), &over(&[4.0, 0.0, 140.0], 144.0), 0.0);
    }
}

#[test]
fn test_a_sky_of_blue_and_its_pale_tint_is_one_slot() {
    let pale = [0.75, 0.75, 1.0]; // OKLCH hue 284, 20 degrees from pure blue's 264
    let (colors, shares) = pair(|_| {}).pull(&cells(&[(BLUE, 72), (pale, 72)]));
    approx(&col0(&shares), &[1.0, 0.0, 0.0, 0.0, 0.0], 0.0);
    let h = hue_deg(colors.slice(s![..1, ..]))[0];
    assert!(255.0 < h && h < 285.0, "{h}");
}

#[test]
fn test_red_and_orange_24_degrees_apart_are_two_slots() {
    let orange = [1.0, 0.5, 0.0]; // hue 53, 24 degrees from red
    let (colors, shares) = pair(|_| {}).pull(&cells(&[(RED, 80), (orange, 64)]));
    approx(
        &col0(&shares),
        &over(&[80.0, 64.0, 0.0, 0.0, 0.0], 144.0),
        0.0,
    );
    assert!(near(colors.row(0), RED) && near(colors.row(1), orange));
}

#[test]
fn test_vividness_lets_a_colourful_hue_beat_a_larger_dull_one_for_the_slot() {
    let dull_blue = [0.4, 0.45, 0.6]; // chroma about 0.06
    let picture = cells(&[(dull_blue, 80), (RED, 64)]);
    let (by_cover, shares) = pair(|s| {
        s.count = 1;
        s.vividness = 0.0;
    })
    .pull(&picture);
    let (vivid, _) = pair(|s| s.count = 1).pull(&picture);
    let h = hue_deg(by_cover.slice(s![..1, ..]))[0];
    assert!(260.0 < h && h < 280.0, "{h}"); // the dull blue (hue 270) covers more
    assert!(near(vivid.row(0), RED)); // red's chroma outranks it
    approx(&col0(&shares), &[1.0, 0.0], 0.0); // the one slot lights every lit cell
}

#[test]
fn test_rainbow_gives_one_vivid_slot_per_hue_in_rank_order() {
    let picture = cells(&[
        (CYAN, 10),
        (RED, 40),
        (BLUE, 20),
        (GREEN, 30),
        (MAGENTA, 15),
        (YELLOW, 25),
    ]);
    let (colors, shares) = pair(|s| {
        s.count = 6;
        s.vividness = 0.0;
    })
    .pull(&picture);
    for (i, want) in [RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN]
        .into_iter()
        .enumerate()
    {
        assert!(
            near_atol(colors.row(i), want, 0.02),
            "row {i}: {:?}",
            colors.row(i)
        );
    }
    approx(
        &col0(&shares),
        &over(&[40.0, 30.0, 25.0, 20.0, 15.0, 10.0, 0.0], 140.0),
        0.0,
    );
}

#[test]
fn test_count_goes_up_to_64_and_unused_rows_get_share_0() {
    let hues: Vec<f64> = (0..16).map(|i| i as f64 * 22.5).collect();
    let picture = ring(&hues, 9); // inside sRGB
    let (colors, shares) = pair(|s| {
        s.count = 64;
        s.vividness = 0.0;
    })
    .pull(&picture);
    assert_eq!(colors.dim(), (65, 3));
    assert_eq!(shares.dim(), (65, 1));
    let mut want = vec![1.0 / 16.0; 16];
    want.extend([0.0; 49]);
    approx(&col0(&shares), &want, 0.0); // 16 hues 22.5 degrees apart: one slot each
    let mut got = hue_deg(colors.slice(s![..16, ..]));
    got.sort_by(f64::total_cmp);
    for (g, h) in got.iter().zip(&hues) {
        assert!((g - h).abs() <= 1.0, "{got:?}");
    }
    assert!(colors.slice(s![16.., ..]).iter().all(|&v| v == 0.0));
    for bad in [0, 65] {
        assert!(SlotPickerConfig::parse(&json!({"id": "pick", "count": bad})).is_err());
    }
}

/// 16 hues 22.5 degrees apart from 0.25 degrees (each a quarter degree or more from a bin
/// edge), equal in lightness, chroma and cells (9 each).
fn sixteen_hues() -> Array2<f32> {
    let hues: Vec<f64> = (0..16).map(|i| i as f64 * 22.5 + 0.25).collect();
    ring(&hues, 9)
}

const SIXTEEN_SLOTS: [(i32, i32); 16] = [
    (0, 22),
    (22, 22),
    (45, 22),
    (67, 22),
    (90, 22),
    (112, 22),
    (135, 22),
    (157, 22),
    (180, 22),
    (202, 22),
    (225, 22),
    (247, 22),
    (270, 22),
    (292, 22),
    (315, 22),
    (337, 22),
];

/// Rows sorted by (column 0, column 1), NaN last (numpy's lexsort).
fn sorted_rows(m: &Array2<f32>) -> Vec<Vec<f32>> {
    let mut rows: Vec<Vec<f32>> = m.rows().into_iter().map(|r| r.to_vec()).collect();
    rows.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    rows
}

/// Exact equality with NaN equal to NaN (`np.testing.assert_array_equal`).
fn same(a: &[Vec<f32>], b: &[Vec<f32>]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.iter()
                .zip(y)
                .all(|(p, q)| p == q || (p.is_nan() && q.is_nan()))
        })
}

/// Equal hues, so the order is decided by exact score ties, recorded from a577c2b's HueSlots
/// node. `count 64, vividness 0`: the score is the cell count alone, so the rows are compared
/// in order. `count 16`: the score adds chroma, whose last float32 bits differ between the
/// hues, so the slots are compared as a set (Python's erratum E18).
#[test]
fn test_sixteen_equal_hues_22_5_degrees_apart_take_the_recorded_slots() {
    for (case, count, vividness, ordered) in [
        ("count 16", 16usize, 1.0, false),
        ("count 64, vividness 0", 64, 0.0, true),
    ] {
        let mut d = pair(|s| {
            s.count = count as i64;
            s.vividness = vividness;
            s.smoothing = 0.0;
        });
        d.pull(&sixteen_hues());
        let expected = slots_of(&SIXTEEN_SLOTS, count);
        let slots = d.out("slots");
        let (got, want): (Vec<Vec<f32>>, Vec<Vec<f32>>) = if ordered {
            (
                slots.rows().into_iter().map(|r| r.to_vec()).collect(),
                expected.rows().into_iter().map(|r| r.to_vec()).collect(),
            )
        } else {
            (sorted_rows(&slots), sorted_rows(&expected))
        };
        assert!(same(&got, &want), "{case}: {got:?}");
    }
}

#[test]
fn test_the_sixteen_hues_sit_clear_of_bin_edges() {
    // The slots are asserted exactly, so no cell may sit where float32 noise picks its bin
    assert!(edge_gap(&sixteen_hues()) > 0.01);
}

#[test]
fn test_count_64_on_a_picture_of_three_cells() {
    let mut d = pair(|s| {
        s.count = 64;
        s.vividness = 0.0;
        s.smoothing = 0.0;
    });
    let (colors, shares) = d.pull(&cells(&[(RED, 1), (BLUE, 1), (GREY, 1)]));
    approx(&col0(&shares)[..3], &[1.0 / 3.0; 3], 0.0);
    assert_eq!(shares.slice(s![3.., ..]).sum(), 0.0);
    assert!(near(colors.row(0), RED) && near(colors.row(1), BLUE));
    assert!(colors.row(2).iter().cloned().fold(f32::MAX, f32::min) > 0.99);
    let (colors, shares) = d.pull(&cells(&[(GREEN, 2)]));
    let mut want = vec![1.0];
    want.extend([0.0; 64]);
    approx(&col0(&shares), &want, 0.0);
    assert!(near(colors.row(0), GREEN)); // takes red's row, the nearest hue of the rows freed
}

// --- Stability over time ---------------------------------------------------------------------

/// numpy's `assert_allclose(a, b, atol)` (rtol 1e-7).
fn allclose(a: &Array2<f32>, b: &Array2<f32>, atol: f64) -> bool {
    a.dim() == b.dim()
        && a.iter()
            .zip(b)
            .all(|(&x, &y)| ((x - y) as f64).abs() <= atol + 1e-7 * (y as f64).abs())
}

#[test]
fn test_slot_rows_stay_put_when_ranks_change() {
    let mut d = pair(|s| s.count = 3);
    let (first, _) = d.hold(&cells(&[(BLUE, 100), (RED, 44)]), 1.0);
    assert!(near(first.row(0), BLUE) && near(first.row(1), RED));
    let (later, shares) = d.hold(&cells(&[(BLUE, 44), (RED, 100)]), 3.0); // red now leads
    assert!(allclose(&later, &first, 1e-3));
    approx(&col0(&shares), &over(&[44.0, 100.0, 0.0, 0.0], 144.0), 0.01);
}

#[test]
fn test_a_new_slot_takes_the_row_of_the_one_that_went() {
    let mut d = pair(|s| {
        s.count = 3;
        s.smoothing = 0.0;
    });
    let (colors, _) = d.pull(&cells(&[(RED, 60), (GREEN, 50), (BLUE, 34)]));
    assert!(near(colors.row(0), RED) && near(colors.row(1), GREEN) && near(colors.row(2), BLUE));
    let (colors, _) = d.pull(&cells(&[(RED, 60), (CYAN, 50), (BLUE, 34)])); // green goes, cyan comes
    assert!(near(colors.row(0), RED) && near(colors.row(1), CYAN) && near(colors.row(2), BLUE));
    let (colors, _) = d.pull(&cells(&[(RED, 60), (BLUE, 34)])); // cyan goes: row 1 is free
    assert!(colors.row(1).iter().all(|&v| v == 0.0));
    let (colors, _) = d.pull(&cells(&[(RED, 60), (MAGENTA, 34)])); // blue goes, magenta comes
    assert!(near(colors.row(2), MAGENTA) && colors.row(1).iter().all(|&v| v == 0.0));
    // blue's row, not row 1
}

#[test]
fn test_a_new_hue_slot_takes_only_a_row_a_hue_slot_freed_else_the_lowest_free() {
    let mut d = pair(|s| {
        s.count = 3;
        s.smoothing = 0.0;
        s.vividness = 0.0;
    });
    d.pull(&cells(&[(RED, 60), (GREY, 50), (BLUE, 34)]));
    assert_eq!(d.kinds(), [HUE, NEUTRAL, HUE]);
    d.pull(&cells(&[(GREY, 50), (BLUE, 34)])); // red goes: row 0 is free
    assert_eq!(d.kinds(), [EMPTY, NEUTRAL, HUE]);
    let (colors, _) = d.pull(&cells(&[(GREEN, 50), (BLUE, 34)])); // the greys go as green comes
                                                                  // Green does not take the row the neutral slot freed: it takes the lowest free row
    assert_eq!(d.kinds(), [HUE, EMPTY, HUE]);
    assert!(near(colors.row(0), GREEN) && near(colors.row(2), BLUE));
}

#[test]
fn test_a_hue_slot_keeps_its_row_across_the_0_degree_line() {
    let pink_and_green = |hue: f64| cells(&[(lc(0.7, 0.12, hue), 72), (lc(0.7, 0.12, 150.0), 72)]);
    let mut d = pair(|s| {
        s.count = 2;
        s.smoothing = 0.0;
    });
    let mut rows = Vec::new();
    for hue in [6.0, 3.0, 0.0, 357.0, 354.0, 351.0] {
        let (colors, _) = d.pull(&pink_and_green(hue));
        rows.push(hue_deg(colors.slice(s![..2, ..])));
    }
    let green = if (rows[0][0] - 150.0).abs() <= 3.0 {
        0
    } else {
        1
    };
    assert!(rows.iter().all(|r| (r[green] - 150.0).abs() <= 3.0)); // green stays in its row
    assert!((rows[5][1 - green] - 351.0).abs() <= 3.0, "{rows:?}"); // pink followed the hue past 0, in its row
}

#[test]
fn test_a_hue_family_that_drifts_glides_in_its_row_with_no_snap() {
    let mut d = pair(|_| {});
    let mut last: Option<(Vec<f64>, Array2<f32>)> = None;
    let mut yellow = 0;
    let mut hues = Vec::new();
    let mut shares = Array2::zeros((0, 1));
    for n in 0..240 {
        // Python's round: half to even
        let a = (40.0 - 30.0 * n as f64 / 240.0).round_ties_even() as usize;
        let picture = cells(&[
            (lc(0.8, 0.15, 100.0), a),
            (lc(0.8, 0.15, 115.0), 50 - a),
            (lc(0.6, 0.15, 250.0), 50),
            (BLACK, 44),
        ]);
        let (colors, s) = d.pull(&picture);
        shares = s;
        hues = hue_deg(colors.slice(s![..2, ..]));
        match &last {
            None => {
                yellow = if (hues[0] - 104.0).abs() <= (hues[1] - 104.0).abs() {
                    0
                } else {
                    1
                };
            }
            Some((last_hues, last_shares)) => {
                assert!((hues[1 - yellow] - 250.0).abs() <= 1.0, "{n}: {hues:?}"); // blue never moves rows
                assert!((hues[yellow] - last_hues[yellow]).abs() < 0.5, "{n}");
                let step = (&shares - last_shares)
                    .iter()
                    .fold(0.0f32, |m, v| m.max(v.abs()));
                assert!(step < 0.005, "{n}: {step}");
            }
        }
        last = Some((hues.clone(), shares.clone()));
    }
    assert!(108.0 < hues[yellow] && hues[yellow] < 115.0, "{hues:?}"); // now mostly the 115-degree sub-hue
    assert_eq!(shares.slice(s![2..4, ..]).sum(), 0.0);
}

#[test]
fn test_a_hue_that_moves_is_followed_in_its_row() {
    let mut d = pair(|s| {
        s.count = 2;
        s.smoothing = 0.0;
    });
    let mut rows = Vec::new();
    for hue in (100..160).step_by(3) {
        // 3 degrees a table, 60 in all; blue stays
        let (colors, _) = d.pull(&cells(&[
            (lc(0.8, 0.15, hue as f64), 72),
            (lc(0.6, 0.15, 250.0), 72),
        ]));
        rows.push(hue_deg(colors.slice(s![..2, ..])));
    }
    let moving = if (rows[0][0] - 100.0).abs() <= 1.5 {
        0
    } else {
        1
    };
    assert!(rows.iter().all(|r| (r[1 - moving] - 250.0).abs() <= 1.0));
    let followed: Vec<i64> = rows.iter().map(|r| r[moving].round() as i64).collect();
    assert_eq!(followed, (100..160).step_by(3).collect::<Vec<i64>>());
}

#[test]
fn test_a_static_noisy_gradient_holds_its_slots_still() {
    // A sunset: hue 20 to 90 degrees across the picture, with noise of 2/255 on every picture.
    // Once settled, no share moves more than 0.005 and no slot's hue more than 1 degree a table.
    let mut noise = Noise::new(2);
    let lab = Array2::from_shape_fn((144, 3), |(r, c)| {
        let k = r as f64 / 143.0;
        let h = (20.0 + 70.0 * k).to_radians();
        (match c {
            0 => 0.55 + 0.3 * k,
            1 => (0.17 - 0.03 * k) * h.cos(),
            _ => (0.17 - 0.03 * k) * h.sin(),
        }) as f32
    });
    let sunset = conv(lab.view(), Model::Oklab, Model::Srgb).mapv(|v| v.clamp(0.0, 1.0));
    let mut d = pair(|_| {});
    let mut last: Option<(Array2<f32>, Array2<f32>)> = None;
    for n in 0..240 {
        let noisy = noise.add(&sunset, 2.0 / 255.0);
        let (colors, shares) = d.pull(&noisy);
        if let Some((last_colors, last_shares)) = &last {
            if n > 40 {
                let k = shares.nrows() - 1;
                let lit: Vec<bool> = (0..k).map(|i| shares[[i, 0]] > 0.0).collect();
                let was: Vec<bool> = (0..k).map(|i| last_shares[[i, 0]] > 0.0).collect();
                assert_eq!(lit, was, "{n}");
                let step = (&shares - last_shares)
                    .iter()
                    .fold(0.0f32, |m, v| m.max(v.abs()));
                assert!(step < 0.005, "{n}: {step}");
                let now = hue_deg(colors.slice(s![..k, ..]));
                let then = hue_deg(last_colors.slice(s![..k, ..]));
                for i in (0..k).filter(|&i| lit[i]) {
                    let turn = ((now[i] - then[i] + 180.0).rem_euclid(360.0) - 180.0).abs();
                    assert!(turn < 1.0, "{n}: row {i} moved {turn}");
                }
            }
        }
        last = Some((colors, shares));
    }
}

#[test]
fn test_a_hue_at_the_coverage_limit_or_a_near_tie_does_not_come_and_go() {
    let mut d = pair(|_| {});
    let mut rows = Vec::new();
    for red_cells in [5, 4, 5, 4, 5, 4] {
        // red: 3.5%, then 2.8% of the picture, a second each
        let (colors, shares) = d.hold(
            &cells(&[(GREY, 100), (BLUE, 44 - red_cells), (RED, red_cells)]),
            1.0,
        );
        let red: Vec<usize> = (0..4).filter(|&i| near(colors.row(i), RED)).collect();
        rows.push(red.first().map_or(0.0, |&i| shares[[i, 0]]));
    }
    assert!(rows.iter().all(|&share| share > 0.02), "{rows:?}"); // once shown, red stays down to 2.5%
    let mut d = pair(|s| s.count = 1);
    for blue_cells in [74, 70, 74, 70] {
        // blue and red within 6% of each other, the lead changing
        let (colors, _) = d.hold(&cells(&[(BLUE, blue_cells), (RED, 144 - blue_cells)]), 1.0);
        let h = hue_deg(colors.slice(s![..1, ..]))[0];
        assert!(250.0 < h && h < 280.0, "{h}"); // blue, shown first, keeps the one slot
    }
}

#[test]
fn test_a_neutral_slot_once_shown_keeps_its_margin_like_a_hue_slot() {
    let mut d = pair(|s| {
        s.count = 1;
        s.vividness = 0.0;
    });
    for grey_cells in [74, 70, 74, 70] {
        // grey and blue within 6% of each other, the lead changing
        let (colors, _) = d.hold(&cells(&[(GREY, grey_cells), (BLUE, 144 - grey_cells)]), 1.0);
        assert_eq!(d.kinds()[0], NEUTRAL); // grey, shown first, keeps the one slot
        assert!(saturation(colors.slice(s![..1, ..]))[0] < 0.07);
    }
    let mut d = pair(|s| s.vividness = 0.0);
    let mut rows = Vec::new();
    for grey_cells in [5, 4, 5, 4, 5, 4] {
        // grey: 3.5%, then 2.8% of the picture, a second each
        d.hold(
            &cells(&[(BLUE, 100), (RED, 44 - grey_cells), (GREY, grey_cells)]),
            1.0,
        );
        let neutral = d.kinds().iter().position(|&k| k == NEUTRAL);
        rows.push(neutral.map_or(0.0, |i| d.out("shares")[[i, 0]]));
    }
    assert!(rows.iter().all(|&share| share > 0.02), "{rows:?}"); // once shown, the neutral slot stays down to 2.5%
}

#[test]
fn test_a_lit_picture_of_only_neutral_cells_under_the_limit_still_shows_the_neutral_slot() {
    let mut d = pair(|s| {
        s.count = 2;
        s.smoothing = 0.0;
    });
    // 2.8% grey: under min_coverage, the best one anyway
    let (_, shares) = d.pull(&cells(&[(BLACK, 140), (GREY, 4)]));
    assert_eq!(d.kinds(), [NEUTRAL, EMPTY]);
    approx(&col0(&shares), &over(&[4.0, 0.0, 140.0], 144.0), 0.0);
}

#[test]
fn test_a_dark_picture_empties_every_slot() {
    let mut d = pair(|s| s.smoothing = 0.0);
    d.pull(&cells(&[(RED, 60), (GREY, 50), (BLUE, 34)]));
    let mut kinds = d.kinds();
    kinds.sort();
    assert_eq!(kinds, [EMPTY, HUE, HUE, NEUTRAL]);
    let (_, shares) = d.pull(&cells(&[(BLACK, 144)])); // only the dark row: nothing lit
    assert_eq!(d.kinds(), [EMPTY; 4]);
    assert!(d.out("slots").slice(s![.., 1..]).iter().all(|v| v.is_nan()));
    approx(&col0(&shares), &[0.0, 0.0, 0.0, 0.0, 1.0], 0.0);
}

// --- The slots, the decision's timing and reloads --------------------------------------------

#[test]
fn test_slots_rows_say_each_slots_kind_centre_and_width_in_turns() {
    let other = [0.0, 1.0, 0.0];
    let mut d = pair(|s| {
        s.smoothing = 0.0;
        s.vividness = 0.0;
        s.slice_width = 30.0 / 360.0;
    });
    d.pull(&cells(&[(RED, 100), (other, 30), (GREY, 14)]));
    let slots = d.out("slots");
    assert_eq!(slots.dim(), (4, 3));
    assert_eq!(d.kinds(), [HUE, HUE, NEUTRAL, EMPTY]); // no off row
    let red = hue_deg(rows(&[RED]).view())[0];
    let green = hue_deg(rows(&[other]).view())[0];
    assert!((slots[[0, 1]] as f64 * 360.0 - red).abs() <= 1.0);
    assert!((slots[[1, 1]] as f64 * 360.0 - green).abs() <= 1.0);
    for i in 0..2 {
        let centre = (slots[[i, 1]] as f64 * 360.0).floor(); // each slot's centre bin
        assert_eq!(slots[[i, 1]], ((centre + 0.5) / 360.0) as f32); // the bin's centre
        assert_eq!(slots[[i, 2]], (30.0 / 360.0) as f32); // span / 360
    }
    // the neutral slot: [2, 0, NaN], the first extra row
    assert!(slots[[2, 1]] == 0.0 && slots[[2, 2]].is_nan());
    assert!(slots[[3, 1]].is_nan() && slots[[3, 2]].is_nan());
    d.pull(&cells(&[(BLACK, 144)])); // nothing lit: every row empty
    assert_eq!(d.kinds(), [EMPTY; 4]);
    assert!(d.out("slots").slice(s![.., 1..]).iter().all(|v| v.is_nan()));
}

/// `n` cells, `red` of them red and the rest blue, with noise of 0.02 on every channel.
fn tie(noise: &mut Noise, red: f64, n: usize) -> Array2<f32> {
    let k = (red * n as f64).round_ties_even() as usize;
    noise.add(&cells(&[(RED, k), (BLUE, n - k)]), 0.02)
}

#[test]
fn test_stickiness_1_flips_the_slot_on_a_near_tie_and_the_default_holds_it() {
    // Red and blue wandering round a tie for one slot (the panel's measure: 12 flips at 1.0,
    // none at 1.2)
    let flips = |stickiness: f64| {
        let mut noise = Noise::new(1);
        let mut d = pair(|s| {
            s.count = 1;
            s.stickiness = stickiness;
        });
        let mut centres = Vec::new();
        for i in 0..600 {
            let red = 0.5 + 0.06 * (i as f64 / 20.0).sin() + noise.normal(0.02);
            d.pull(&tie(&mut noise, red, 200));
            centres.push(d.out("slots")[[0, 1]]);
        }
        centres.windows(2).filter(|w| w[0] != w[1]).count()
    };
    let loose = flips(1.0);
    assert!(loose >= 10, "{loose}");
    assert_eq!(flips(1.2), 0);
    for bad in [0.99, 3.01] {
        assert!(SlotPickerConfig::parse(&json!({"id": "pick", "stickiness": bad})).is_err());
    }
}

#[test]
fn test_a_reload_takes_new_settings_at_once_and_keeps_the_slots() {
    let mut d = pair(|s| {
        s.count = 2;
        s.vividness = 0.0;
        s.smoothing = 0.0;
    });
    let picture = cells(&[(BLUE, 74), (RED, 50), (GREEN, 20)]);
    let (before, shares) = d.pull(&picture);
    approx(&col0(&shares), &over(&[74.0, 50.0, 0.0], 124.0), 0.0);
    let held = d.node().held().to_vec();
    let reload = |d: &mut Pair, extra: serde_json::Value| {
        let old = json!({"id": "pick", "count": 2, "extras": 1, "metadata": {"a": "1"}});
        let mut v = old.clone();
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert!(matches!(
            reload("SlotPickerNode", d.node(), &old, &v),
            Reloaded::Applied
        ));
    };
    reload(&mut d, json!({"stickiness": 2.0}));
    assert_eq!(d.node().held(), held); // same slots, the new stickiness
    assert_eq!(d.node().stickiness(), 2.0);
    let (after, _) = d.pull(&cells(&[(BLUE, 70), (RED, 54), (GREEN, 20)]));
    assert!(allclose(&after, &before, 0.02)); // same slots, same rows
    reload(&mut d, json!({"width": 1.0 / 3.0}));
    let (_, shares) = d.pull(&picture);
    // a 120-degree slice takes green in
    assert_eq!(shares[[shares.nrows() - 1, 0]], 0.0);
    assert_eq!(d.out("uncounted")[[0, 0]], 0.0);
    assert_eq!(
        d.out("slots").column(2).to_vec(),
        vec![(120.0f64 / 360.0) as f32; 2]
    );
    reload(&mut d, json!({"min_coverage": 0.5}));
    let (_, shares) = d.pull(&cells(&[(BLUE, 100), (RED, 44)]));
    approx(&col0(&shares), &[1.0, 0.0, 0.0], 0.0); // red (31%) under the new coverage limit
}

#[test]
fn test_a_new_table_of_144_cells_takes_well_under_a_millisecond_through_histogram_and_the_slots_and_slice_nodes(
) {
    // HueSlots' nodes (2 SelectColumns, 3 Math, SlotPicker) and HueSlice's, as the shipped
    // graph runs them
    let mut rng = Generator::new(1);
    let pictures: Vec<Array2<f32>> = (0..50)
        .map(|_| Array2::from_shape_vec((144, 3), rng.random_f32_n(144 * 3)).unwrap())
        .collect();
    let run = |count: i64| {
        let hist_config: MinSaturationConfig =
            crate::support::parse(&json!({"id": "hist"})).unwrap();
        let mut histogram = Stage::new(HueHistogramNode::new(&hist_config));
        let mut slots = Decide::new(&Settings {
            count,
            ..Settings::default()
        });
        let mut slice = Slice::new("spread");
        let mut spent = [0.0f64; 2];
        let total = pictures.len() * 4;
        for n in 0..total {
            let tick = TickContext {
                tick: n as u64,
                t: n as f64 * DT,
                dt: DT,
                wall_time: n as f64 * DT,
            };
            let data = pictures[n % pictures.len()].clone();
            histogram.put("input", Frame::new("t", n as f64, color("srgb", data)));
            let start = Instant::now();
            let table = histogram.run(&tick, "out").unwrap();
            let middle = start.elapsed().as_secs_f64();
            slots.write_table(&table);
            slice.write_table(&table);
            let start = Instant::now();
            let frame = slots.pull(&tick).unwrap();
            slice.pull(&tick, &frame);
            spent[0] += middle;
            spent[1] += start.elapsed().as_secs_f64();
        }
        (spent[0] / total as f64, spent[1] / total as f64)
    };
    // Python's budgets hold for an optimised build (release runs take a tenth of them); an
    // unoptimised test build gets ten times as long, so the check still catches a slowdown of
    // an order of magnitude there.
    let scale = if cfg!(debug_assertions) { 10.0 } else { 1.0 };
    run(4); // warm up
    let (histogram, decide) = run(4);
    assert!(
        histogram < 0.0005 * scale && decide < 0.0007 * scale,
        "{histogram} {decide}"
    );
    let (_, decide) = run(64);
    assert!(decide < 0.0015 * scale, "{decide}");
}
