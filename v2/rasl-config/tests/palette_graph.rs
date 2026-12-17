//! The shipped graph types Palette, HueSmooth and PaletteString (`@include "rasl:palette";`),
//! run as rasl runs them. A port of `tests/nodes/test_palette_graph.py`.
//!
//! Each test builds a config text with [`parse_config`] and ticks it at synthetic times
//! ([`Ticker`]). Pictures arrive at 40 per second, each stamped with its time k / 40; pulls run
//! at 40, 60 and 100 Hz. A picture reaches a graph type through its public `cells` input only:
//! the config's own source node `pic` (`TestPictureSource`, defined here) feeds `cells`, and the
//! test hands it each new picture, a plain N x 3 matrix, which it writes on its next pull.
//! Outputs are read on the graph type's public output ports (resolved through the expansion
//! record, [`Expansion::of_type`]), and from nodes of the test's config outside the graph type
//! (the Allocate `place` beside a Palette). The only tests that name an inner node are those
//! whose subject is the expansion.
//!
//! Python's reload tests (`test_a_palette_param_reloads_into_hue_slots_in_place_keeping_its_rows`,
//! `test_a_config_reload_keeps_the_running_allocate_node`) wait for config reload (bead
//! rasl-r8l), and `test_the_palette_node_is_gone` checks a Python module that Rust never had.
//! The noisy-picture tests draw their noise from their own seeded Gaussian, not numpy's: the
//! owner decided on 2026-12-17 that Rust does not reproduce numpy's noise exactly, so those tests
//! check the same behaviour on noise of the same size.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use ndarray::{concatenate, Array1, Array2, ArrayView2, Axis};
use rasl_color::{convert, Model, OKLAB};
use rasl_config::expand::expand;
use rasl_config::structure::read_graph_lines;
use rasl_config::{parse_config, parse_document, ConfigValue};
use rasl_graph::{
    parse_node_config, register_node, CountSpec, ExecutionPlan, InputPortSpec, Node, NodeBase,
    NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, PlanView, PortIo, PortSpecs,
    TickContext,
};
use rasl_nodes::effects::allocate::AllocateNode;
use rasl_runtime::{RunPlan, Runtime, RuntimeOptions, ShowMode, Ticker};
use rasl_signal::{Frame, MatrixPayload, MATRIX};
use serde_json::json;

// The node crates register their types through `inventory`, which only links a crate that is
// named.
use rasl_devices as _;

/// Pictures per second; picture k is stamped k / FPS.
const FPS: f64 = 40.0;
/// Pull rates, Hz.
const RATES: [u32; 3] = [40, 60, 100];

/// OKLCH hue 29.
const RED: [f32; 3] = [1.0, 0.0, 0.0];
/// Hue 142.
const GREEN: [f32; 3] = [0.0, 1.0, 0.0];
/// Hue 264.
const BLUE: [f32; 3] = [0.0, 0.0, 1.0];
const BLACK: [f32; 3] = [0.0, 0.0, 0.0];

/// Lights on the string in the PaletteString tests.
const LIGHTS: usize = 500;
/// Cells of a picture (a 16 x 9 grid).
const CELLS: usize = 144;

/// The config's picture source, which the test hands each picture.
fn source() -> String {
    format!("    node TestPictureSource pic {{ cells {CELLS}; }}\n")
}

// --- The test's picture source ---------------------------------------------------------------

/// The picture a [`PictureSource`] writes, shared with the test that hands it in.
type Feed = Arc<Mutex<Option<Frame>>>;

/// `TestPictureSource`: a source of pictures the test gives. `out` is `cells` x 3, plain
/// (taken as sRGB by a colour port). Each pull writes the last picture handed in, so a picture
/// keeps its timestamp until the next one comes, as a capture node's does. Nothing before the
/// first.
struct PictureSource {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    feed: Feed,
}

impl Node for PictureSource {
    fn base(&self) -> &NodeBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut NodeBase {
        &mut self.base
    }
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let frame = self.feed.lock().expect("feed").clone();
        match frame {
            Some(frame) => io.write("out", frame),
            None => Ok(()),
        }
    }
}

fn picture_source(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    let (base, own) = parse_node_config::<serde_json::Map<String, ConfigValue>>(config)?;
    let cells = own
        .get("cells")
        .and_then(ConfigValue::as_u64)
        .filter(|&n| n >= 1)
        .ok_or_else(|| NodeConfigError::field("cells", "Input should be a whole number >= 1"))?;
    let cells = usize::try_from(cells).expect("fits");
    Ok(Box::new(PictureSource {
        base: NodeBase::new(&base),
        inputs: PortSpecs::empty(),
        outputs: PortSpecs::new([(
            "out",
            OutputPortSpec::new(&MATRIX)
                .count(CountSpec::Fixed(cells))
                .components(3),
        )]),
        feed: Feed::default(),
    }))
}

fn picture_schema() -> ConfigValue {
    json!({
        "type": "object",
        "properties": {
            "id": {"type": "string"},
            "metadata": {"type": "object", "additionalProperties": {"type": "string"}},
            "max_consecutive_errors": {"type": ["integer", "null"]},
            "cells": {"type": "integer", "minimum": 1},
        },
        "required": ["id", "cells"],
    })
}

register_node!(NodeType::new(
    "TestPictureSource",
    NodeKind::Source,
    picture_source,
    picture_schema
));

// --- Pictures and colour helpers -------------------------------------------------------------

/// An N x 3 sRGB picture: each colour repeated its number of cells.
fn cells(parts: &[([f32; 3], usize)]) -> Array2<f32> {
    let views: Vec<Array2<f32>> = parts
        .iter()
        .map(|(colour, n)| Array2::from_shape_fn((*n, 3), |(_, c)| colour[c]))
        .collect();
    concatenate(Axis(0), &views.iter().map(Array2::view).collect::<Vec<_>>()).expect("same width")
}

fn rows(colours: &[[f32; 3]]) -> Array2<f32> {
    Array2::from_shape_fn((colours.len(), 3), |(r, c)| colours[r][c])
}

fn to_lab(srgb: ArrayView2<'_, f32>) -> Array2<f32> {
    convert(srgb, Model::Srgb, Model::Oklab).expect("3 wide")
}

/// OKLCH hue of each sRGB row, in degrees 0..360.
fn hue_deg(srgb: ArrayView2<'_, f32>) -> Vec<f64> {
    lab_hue(to_lab(srgb).view())
}

/// OKLCH hue of each OKLab row (Palette's colours, PaletteString's lights), in degrees 0..360.
fn lab_hue(lab: ArrayView2<'_, f32>) -> Vec<f64> {
    lab.rows()
        .into_iter()
        .map(|r| {
            f64::from(r[2])
                .atan2(f64::from(r[1]))
                .to_degrees()
                .rem_euclid(360.0)
        })
        .collect()
}

fn one_hue(colour: [f32; 3]) -> f64 {
    hue_deg(rows(&[colour]).view())[0]
}

/// The largest sRGB channel of each OKLab row: its brightness.
fn peak(lab: ArrayView2<'_, f32>) -> Vec<f64> {
    let srgb = convert(lab, Model::Oklab, Model::Srgb).expect("3 wide");
    srgb.rows()
        .into_iter()
        .map(|r| f64::from(r.iter().copied().fold(f32::MIN, f32::max)))
        .collect()
}

/// Distance between hues in degrees, 0..180.
fn hue_gap(a: f64, b: f64) -> f64 {
    ((a - b + 180.0).rem_euclid(360.0) - 180.0).abs()
}

/// A sunset gradient of `n` cells: OKLCH hue 20 to 90 degrees (plus `shift`), lightness 0.55
/// to 0.85.
fn sunset(shift: f64, n: usize) -> Array2<f32> {
    #[allow(clippy::cast_precision_loss)]
    let lab = Array2::from_shape_fn((n, 3), |(i, c)| {
        let k = i as f64 / (n - 1) as f64;
        let h = (20.0 + 70.0 * k + shift).to_radians();
        let chroma = 0.17 - 0.03 * k;
        #[allow(clippy::cast_possible_truncation)]
        match c {
            0 => (0.55 + 0.3 * k) as f32,
            1 => (chroma * h.cos()) as f32,
            _ => (chroma * h.sin()) as f32,
        }
    });
    convert(lab.view(), Model::Oklab, Model::Srgb)
        .expect("3 wide")
        .mapv(|v| v.clamp(0.0, 1.0))
}

/// Picture k (sRGB cells, N x 3), shown from k / FPS to (k + 1) / FPS.
type Picture<'p> = &'p mut dyn FnMut(i64) -> Array2<f32>;

/// Which lights (OKLab rows) are lit and show a hue more than `gap` degrees from `hue`.
fn lit_far_from(lights: ArrayView2<'_, f32>, hue: f64, gap: f64) -> Vec<bool> {
    let hues = lab_hue(lights);
    lights
        .rows()
        .into_iter()
        .zip(hues)
        .map(|(r, h)| r[0] > 0.0 && hue_gap(h, hue) > gap)
        .collect()
}

#[allow(clippy::cast_precision_loss)]
fn mean(flags: &[bool]) -> f64 {
    flags.iter().filter(|&&f| f).count() as f64 / flags.len() as f64
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let n = values.len();
    if n % 2 == 1 {
        values[n / 2]
    } else {
        (values[n / 2 - 1] + values[n / 2]) / 2.0
    }
}

fn data(frame: &Frame) -> Array2<f32> {
    frame
        .payload()
        .as_matrix()
        .expect("a matrix")
        .data()
        .clone()
}

// --- Building and ticking a config -----------------------------------------------------------

/// The output ports of `node` (a node of a graph type in `config`), by name: the plan node and
/// port each reads, as the expansion record names them (a default port resolved to the plan
/// node's first output).
fn public_outputs(
    config: &str,
    plan: &ExecutionPlan,
    node: &str,
) -> BTreeMap<String, (String, String)> {
    let tree = parse_document(config).expect("loads");
    let lines = read_graph_lines(&tree).expect("reads");
    let expansion = expand(&lines).expect("expands");
    let record = expansion.of_type(node).expect("a node of a graph type");
    record
        .outputs
        .iter()
        .map(|(name, target)| {
            let port = target.port.clone().unwrap_or_else(|| {
                plan.nodes()
                    .get(target.path_id.as_str())
                    .expect("a plan node")
                    .outputs()
                    .names()
                    .next()
                    .expect("an output")
                    .to_string()
            });
            (name.clone(), (target.path_id.clone(), port))
        })
        .collect()
}

fn key(node: &str, port: &str) -> (Arc<str>, Arc<str>) {
    (Arc::from(node), Arc::from(port))
}

/// A built config: its runtime (inline, ticked by hand) and the public outputs of `node`.
struct Built {
    runtime: Runtime,
    outputs: BTreeMap<String, (String, String)>,
    /// Other graph types' public outputs, by node.
    others: BTreeMap<String, BTreeMap<String, (String, String)>>,
}

fn build(config: &str, node: &str, others: &[&str]) -> Built {
    let plan = parse_config(config).unwrap_or_else(|e| panic!("{e}"));
    let outputs = public_outputs(config, &plan, node);
    let others = others
        .iter()
        .map(|n| ((*n).to_string(), public_outputs(config, &plan, n)))
        .collect();
    let (plan, nodes): (RunPlan, _) = RunPlan::from_execution_plan(plan);
    let options = RuntimeOptions {
        show: ShowMode::Inline,
        ..RuntimeOptions::default()
    };
    let runtime = Runtime::new(plan, nodes, options).expect("a runtime");
    Built {
        runtime,
        outputs,
        others,
    }
}

/// The node to read when a test names none: `tv`, `pal` or `held`, whichever it has.
fn default_node(config: &str) -> &'static str {
    [
        ("tv", "PaletteString"),
        ("pal", "Palette"),
        ("held", "HueSmooth"),
    ]
    .into_iter()
    .find(|(n, kind)| config.contains(&format!("node {kind} {n} ")))
    .map(|(n, _)| n)
    .expect("a graph type to read")
}

/// What one pull showed on the public outputs that were read (`None` for one not yet
/// written), and the lights of a `place` Allocate beside a Palette with each light's row.
struct Reading {
    out: BTreeMap<String, Option<Array2<f32>>>,
    lights: Option<Array2<f32>>,
    rows: Option<Vec<i64>>,
}

impl Reading {
    /// Palette's `shares` as a vector.
    fn shares(&self) -> Array1<f32> {
        self.out["shares"]
            .as_ref()
            .expect("shares")
            .column(0)
            .to_owned()
    }

    /// Palette's `colors`.
    fn colors(&self) -> &Array2<f32> {
        self.out["colors"].as_ref().expect("colors")
    }

    /// HueSmooth's `drift`; 0 before it is written.
    fn drift(&self) -> f64 {
        self.out["drift"]
            .as_ref()
            .map_or(0.0, |d| f64::from(d.iter().next().copied().unwrap_or(0.0)))
    }

    fn lights(&self) -> ArrayView2<'_, f32> {
        self.lights.as_ref().expect("lights").view()
    }
}

/// A built config ticked at `hz`, each new picture written at FPS into `pic`.
struct Screen<'a> {
    ticker: Ticker<'a>,
    outputs: BTreeMap<String, (String, String)>,
    feed: Feed,
    hz: f64,
    pulls: u32,
    t: f64,
    picture: i64,
}

impl<'a> Screen<'a> {
    async fn start(built: &'a mut Built, hz: u32) -> Self {
        let feed = built
            .runtime
            .node("pic")
            .and_then(|n| n.as_any().downcast_ref::<PictureSource>())
            .map(|p| Arc::clone(&p.feed));
        let outputs = built.outputs.clone();
        let ticker = Ticker::start(&mut built.runtime).await.expect("starts");
        Self {
            ticker,
            outputs,
            feed: feed.unwrap_or_default(),
            hz: f64::from(hz),
            pulls: 0,
            t: 0.0,
            picture: -1,
        }
    }

    fn runtime(&self) -> &Runtime {
        self.ticker.runtime
    }

    fn latest(&self, node: &str, port: &str) -> Option<Array2<f32>> {
        self.runtime()
            .executor()
            .latest
            .get(&key(node, port))
            .map(data)
    }

    fn reading(&self) -> Reading {
        let out = self
            .outputs
            .iter()
            .map(|(name, (node, port))| (name.clone(), self.latest(node, port)))
            .collect::<BTreeMap<_, _>>();
        let place = self
            .runtime()
            .node("place")
            .and_then(|n| n.as_any().downcast_ref::<AllocateNode>());
        let lights = if place.is_some() {
            self.latest("place", "out")
        } else {
            out.get("out").cloned().flatten()
        };
        Reading {
            out,
            lights,
            rows: place.map(|p| p.rows().to_vec()),
        }
    }

    /// One pull at the next tick time, with picture k = floor(t x FPS) written when it is new.
    async fn pull(&mut self, picture: Picture<'_>) -> Reading {
        self.t = f64::from(self.pulls) / self.hz;
        #[allow(clippy::cast_possible_truncation)]
        let k = (self.t * FPS + 1e-9).floor() as i64;
        if k != self.picture {
            self.picture = k;
            #[allow(clippy::cast_precision_loss)]
            let frame = Frame::new("picture", k as f64 / FPS, MatrixPayload::new(picture(k)));
            *self.feed.lock().expect("feed") = Some(frame);
        }
        self.ticker.tick(self.t).await.expect("in order");
        self.pulls += 1;
        self.reading()
    }

    /// Pulls for `seconds`.
    async fn hold(&mut self, picture: Picture<'_>, seconds: f64) -> Vec<Reading> {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let n = (seconds * self.hz).round() as usize;
        let mut readings = Vec::with_capacity(n);
        for _ in 0..n {
            readings.push(self.pull(picture).await);
        }
        readings
    }

    async fn finish(self) {
        self.ticker.finish().await;
    }
}

fn still(data: &Array2<f32>) -> impl FnMut(i64) -> Array2<f32> + '_ {
    move |_| data.clone()
}

fn string_config(count: usize, extra: &str, lights: usize, nodes: &str) -> String {
    format!(
        "@include \"rasl:palette\";\ngraph {{\n{}{nodes}    node PaletteString tv {{ count {count}; lights {lights}; seed 7; {extra}connect pic cells; }}\n    node ConsoleSink out {{ fps 30; connect tv; }}\n}}\n",
        source()
    )
}

fn string2(extra: &str) -> String {
    string_config(2, extra, LIGHTS, "")
}

fn palette_config(settings: &str, lights: usize, nodes: &str) -> String {
    format!(
        "@include \"rasl:palette\";\ngraph {{\n{}{nodes}    node Palette pal {{ {settings} connect pic cells; }}\n    node Allocate place {{ count {lights}; seed 7; connect pal.colors colors; connect pal.shares shares; }}\n    node ConsoleSink out {{ fps 30; connect place; }}\n}}\n",
        source()
    )
}

/// A HueSmooth alone on a picture's hue table, its drift read by a sink.
fn smooth_config(settings: &str) -> String {
    format!(
        "@include \"rasl:palette\";\ngraph {{\n{}    node HueHistogram table {{ connect pic; }}\n    node HueSmooth held {{ {settings} connect table tables; }}\n    node ConsoleSink out {{ fps 30; connect held.drift; }}\n}}\n",
        source()
    )
}

// --- The API: ports and settings -------------------------------------------------------------

const EMPTY: &str = "@include \"rasl:palette\";\ngraph { }\n";

#[test]
fn test_the_graph_types_have_exactly_their_published_ports() {
    let tree = parse_document(EMPTY).expect("loads");
    let lines = read_graph_lines(&tree).expect("reads");
    let ports: BTreeMap<&str, (Vec<&str>, Vec<&str>)> = lines
        .types
        .iter()
        .map(|t| {
            (
                t.name.as_str(),
                (
                    t.inputs.iter().map(|p| p.name.as_str()).collect(),
                    t.outputs.iter().map(|p| p.name.as_str()).collect(),
                ),
            )
        })
        .collect();
    let expected: BTreeMap<&str, (Vec<&str>, Vec<&str>)> = [
        (
            "HueSlice",
            (
                vec!["table", "slots"],
                vec!["colors", "shares", "uncounted"],
            ),
        ),
        ("HueSlots", (vec!["table"], vec!["slots"])),
        (
            "HueSmooth",
            (vec!["tables", "response"], vec!["out", "drift"]),
        ),
        (
            "Palette",
            (
                vec!["cells", "response"],
                vec!["colors", "shares", "brightness", "accent", "table", "slots"],
            ),
        ),
        ("PaletteString", (vec!["cells", "response"], vec!["out"])),
    ]
    .into_iter()
    .collect();
    assert_eq!(ports, expected);
}

#[test]
fn test_palette_string_takes_every_setting_of_palette() {
    let tree = parse_document(EMPTY).expect("loads");
    let lines = read_graph_lines(&tree).expect("reads");
    let params = |name: &str| -> BTreeSet<String> {
        lines
            .types
            .iter()
            .find(|t| t.name == name)
            .expect("the type")
            .params
            .iter()
            .map(|p| p.name.clone())
            .collect()
    };
    let palette = params("Palette");
    let string = params("PaletteString");
    let expected: BTreeSet<String> = [
        "count",
        "slice_width",
        "min_coverage",
        "vividness",
        "stickiness",
        "uncounted",
        "min_saturation",
        "smoothing",
        "response",
        "drift_period",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(palette, expected);
    let mut with_string = palette.clone();
    with_string.extend(["lights", "seed", "easing"].map(String::from));
    assert_eq!(string, with_string);
}

/// What a forwarded setting must be in its inner node's settings.
#[derive(Debug, Clone, Copy)]
enum Want {
    Int(i64),
    Float(f64),
    Str(&'static str),
    /// A duration, in seconds.
    Seconds(f64),
}

/// An inner node, one of its settings, and the value it must have.
type Target = (&'static str, &'static str, Want);

/// Each PaletteString setting, a value other than its default, and every inner setting it must
/// reach.
fn forwarded() -> Vec<(&'static str, &'static str, Vec<Target>)> {
    use Want::{Float, Int, Seconds, Str};
    vec![
        (
            "count",
            "5",
            vec![("tv/palette/slots/pick", "count", Int(5))],
        ),
        (
            "slice_width",
            "0.08",
            vec![("tv/palette/slots/pick", "width", Float(0.08))],
        ),
        (
            "min_coverage",
            "0.05",
            vec![("tv/palette/slots/pick", "min_coverage", Float(0.05))],
        ),
        (
            "vividness",
            "2",
            vec![("tv/palette/slots/boost", "constant_b", Float(2.0))],
        ),
        (
            "stickiness",
            "1.5",
            vec![("tv/palette/slots/pick", "stickiness", Float(1.5))],
        ),
        (
            "uncounted",
            "\"off\"",
            vec![("tv/palette/slice/shares", "rest", Str("off"))],
        ),
        (
            "min_saturation",
            "0.1",
            vec![
                ("tv/palette/hist", "min_saturation", Float(0.1)),
                ("tv/palette/accent", "min_saturation", Float(0.1)),
            ],
        ),
        (
            "smoothing",
            "2s",
            vec![("tv/palette/smooth/table", "smooth_period", Seconds(2.0))],
        ),
        (
            "response",
            "80",
            vec![("tv/palette/smooth/gain", "constant_b", Float(80.0))],
        ),
        (
            "drift_period",
            "300ms",
            vec![("tv/palette/smooth/drift", "smooth_period", Seconds(0.3))],
        ),
        ("lights", "77", vec![("tv/place", "count", Int(77))]),
        ("seed", "11", vec![("tv/place", "seed", Int(11))]),
        (
            "easing",
            "1s",
            vec![("tv/ease", "smooth_period", Seconds(1.0))],
        ),
    ]
}

/// A duration setting as the plan records it, in seconds: a number, or text such as `300ms`.
fn seconds(value: &ConfigValue) -> Option<f64> {
    if let Some(n) = value.as_f64() {
        return Some(n);
    }
    let text = value.as_str()?;
    for (suffix, scale) in [("ms", 1e-3), ("us", 1e-6), ("s", 1.0), ("m", 60.0)] {
        if let Some(n) = text.strip_suffix(suffix) {
            if let Ok(n) = n.trim().parse::<f64>() {
                return Some(n * scale);
            }
        }
    }
    None
}

#[test]
fn test_a_palette_string_setting_reaches_its_inner_node() {
    // The subject is the expansion: which inner node's settings a setting lands in
    for (setting, value, targets) in forwarded() {
        let written = match setting {
            "count" => Some("count 2;"),
            "lights" => Some("lights 500;"),
            "seed" => Some("seed 7;"),
            _ => None,
        };
        let config = match written {
            Some(w) => string2("").replace(w, &format!("{setting} {value};")),
            None => string2(&format!("{setting} {value}; ")),
        };
        let plan = parse_config(&config).unwrap_or_else(|e| panic!("{setting}: {e}"));
        for (path, field, want) in targets {
            let settings = plan
                .node_config(path)
                .unwrap_or_else(|| panic!("{setting}: no node {path}"));
            let got = settings
                .get(field)
                .unwrap_or_else(|| panic!("{setting}: {path} has no {field}: {settings}"));
            let ok = match want {
                Want::Int(n) => got.as_i64() == Some(n),
                Want::Float(x) => got
                    .as_f64()
                    .is_some_and(|g| (g - x).abs() <= 1e-9 * x.abs()),
                Want::Str(s) => got.as_str() == Some(s),
                Want::Seconds(x) => seconds(got).is_some_and(|g| (g - x).abs() <= 1e-9),
            };
            assert!(ok, "{setting}: {path}.{field} is {got}, wanted {want:?}");
        }
    }
}

#[test]
fn test_palette_string_has_no_color_or_math_node_of_its_own() {
    let config = string_config(4, "", LIGHTS, "");
    let tree = parse_document(&config).expect("loads");
    let lines = read_graph_lines(&tree).expect("reads");
    let expansion = expand(&lines).expect("expands");
    // The string's own nodes (the Palette's are under tv/palette/); its inputs are stubs with
    // no type
    let own: BTreeMap<&str, &str> = expansion
        .nodes
        .iter()
        .filter(|n| {
            !n.type_name.is_empty()
                && n.path_id.starts_with("tv/")
                && n.path_id.matches('/').count() == 1
        })
        .map(|n| (n.path_id.as_str(), n.type_name.as_str()))
        .collect();
    let expected: BTreeMap<&str, &str> = [
        ("tv/level", "Lift"),
        ("tv/place", "Allocate"),
        ("tv/ease", "Smooth"),
    ]
    .into_iter()
    .collect();
    assert_eq!(own, expected);
    assert!(!expansion
        .nodes
        .iter()
        .any(|n| n.path_id.starts_with("tv/") && n.type_name == "Color"));
}

#[test]
fn test_the_palettes_accent_is_oklab_and_lifts_in_its_own_model() {
    let config = palette_config("count 4;", LIGHTS, "");
    let plan = parse_config(&config).unwrap_or_else(|e| panic!("{e}")); // accentlift loads
    let (node, port) = public_outputs(&config, &plan, "pal")["accent"].clone();
    let ty = plan.output_types[&key(&node, &port)];
    assert!(std::ptr::eq(ty, &OKLAB), "accent is {}", ty.class_name);
}

// --- 1. One-picture flash --------------------------------------------------------------------

#[tokio::test]
async fn test_a_one_picture_flash_does_not_show() {
    let blue = cells(&[(BLUE, CELLS)]);
    let red = cells(&[(RED, CELLS)]);
    let blue_hue = one_hue(BLUE);
    for hz in RATES {
        let mut built = build(&string2(""), "tv", &[]);
        let mut screen = Screen::start(&mut built, hz).await;
        screen.hold(&mut still(&blue), 1.0).await;
        let flash = screen.picture + 1;
        let after = screen
            .hold(
                &mut |k| {
                    if k == flash {
                        red.clone()
                    } else {
                        blue.clone()
                    }
                },
                1.0,
            )
            .await;
        screen.finish().await;
        for reading in &after {
            let other = mean(&lit_far_from(reading.lights(), blue_hue, 10.0));
            assert!(other < 0.1, "{hz} Hz: {other:.3} of the lights left blue");
        }
        let last = after.last().expect("readings").lights();
        assert!(last.column(0).iter().all(|&l| l > 0.0));
        assert!(!lit_far_from(last, blue_hue, 10.0).iter().any(|&f| f));
    }
}

/// The largest share of the lights off blue (more than 10 degrees) after a red flash of
/// `pictures` pictures on a still blue picture.
async fn flash_share(hz: u32, pictures: i64) -> f64 {
    let blue = cells(&[(BLUE, CELLS)]);
    let red = cells(&[(RED, CELLS)]);
    let blue_hue = one_hue(BLUE);
    let mut built = build(&string2(""), "tv", &[]);
    let mut screen = Screen::start(&mut built, hz).await;
    screen.hold(&mut still(&blue), 1.0).await;
    let first = screen.picture + 1;
    let after = screen
        .hold(
            &mut |k| {
                if (first..first + pictures).contains(&k) {
                    red.clone()
                } else {
                    blue.clone()
                }
            },
            1.0,
        )
        .await;
    screen.finish().await;
    after
        .iter()
        .filter(|r| r.lights.is_some())
        .map(|r| mean(&lit_far_from(r.lights(), blue_hue, 10.0)))
        .fold(0.0, f64::max)
}

/// `drift_period` (160 ms) sets how many lights a short flash captures: 12 to 14% for two
/// pictures (a one-picture flash takes none at any period). Measured in Python at 40 / 60 /
/// 100 Hz: 80 ms takes 16 to 21%, 320 ms 9%; the band catches either, so a material change of
/// the period fails here.
#[tokio::test]
async fn test_a_two_picture_flash_takes_about_an_eighth_of_the_lights_at_the_default_drift_period()
{
    for hz in RATES {
        let share = flash_share(hz, 2).await;
        assert!(
            (0.105..=0.15).contains(&share),
            "{hz} Hz: a 2-picture flash took {share:.3} of the lights"
        );
    }
}

// --- 2. Scene cut ----------------------------------------------------------------------------

/// PaletteString's default `easing`, seconds.
const EASED: f64 = 0.1;

/// What a cut showed: when half and 90% of the lights show the new hues, when 90% have
/// arrived (seconds after the cut's picture), and the readings from the 90% point on.
struct Cut {
    t50: f64,
    t90: f64,
    arrived: f64,
    readings: Vec<Reading>,
}

/// 2 s of green, then half red and half blue for `settle` s.
///
/// A light "shows" the new hues once it is visibly on its way: lit, with a hue more than 40
/// degrees from the old green. With the default fade that is about half way, not when it
/// arrives; "arrived" is within 0.05 (OKLab distance) of the colour it settles on, the last
/// reading's.
async fn cut(config: &str, hz: u32, settle: f64) -> Cut {
    let green = cells(&[(GREEN, CELLS)]);
    let new = cells(&[(RED, 72), (BLUE, 72)]);
    let mut built = build(config, default_node(config), &[]);
    let mut screen = Screen::start(&mut built, hz).await;
    screen.hold(&mut still(&green), 2.0).await;
    let start = screen.picture + 1;
    let (mut t50, mut t90) = (f64::INFINITY, f64::INFINITY);
    let mut readings = Vec::new();
    let mut history: Vec<(f64, Array2<f32>)> = Vec::new();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let n = (settle * f64::from(hz)).round() as usize;
    for _ in 0..n {
        let reading = screen
            .pull(&mut |k| {
                if k >= start {
                    new.clone()
                } else {
                    green.clone()
                }
            })
            .await;
        let shown = mean(&lit_far_from(reading.lights(), 142.0, 40.0));
        #[allow(clippy::cast_precision_loss)]
        let elapsed = screen.t - start as f64 / FPS;
        history.push((elapsed, reading.lights().to_owned()));
        if t50.is_infinite() && shown >= 0.5 {
            t50 = elapsed;
        }
        if t90.is_infinite() && shown >= 0.9 {
            t90 = elapsed;
        }
        if t90.is_finite() {
            readings.push(reading);
        }
    }
    screen.finish().await;
    let last = history.last().expect("history").1.clone();
    let arrived = history
        .iter()
        .find(|(_, lights)| {
            let near: Vec<bool> = lights
                .rows()
                .into_iter()
                .zip(last.rows())
                .map(|(a, b)| distance(a, b) < 0.05)
                .collect();
            mean(&near) >= 0.9
        })
        .map_or(f64::INFINITY, |(t, _)| *t);
    Cut {
        t50,
        t90,
        arrived,
        readings,
    }
}

fn distance(a: ndarray::ArrayView1<'_, f32>, b: ndarray::ArrayView1<'_, f32>) -> f64 {
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| f64::from(x - y).powi(2))
        .sum::<f64>()
        .sqrt()
}

/// Shows: 90% of the lights visibly on their way to the new hues, about half way through the
/// 100 ms fade (Python measured 0.20 / 0.23 / 0.20 s at 40 / 60 / 100 Hz). Arrives: 90% within
/// 0.05 OKLab of their colour (Python measured 0.38 / 0.42 / 0.39 s).
#[tokio::test]
async fn test_a_scene_cut_shows_on_the_lights_within_a_quarter_second_and_arrives_within_half_a_second(
) {
    let red_hue = one_hue(RED);
    for hz in RATES {
        let Cut {
            t50,
            t90,
            arrived,
            readings,
        } = cut(&string2(""), hz, 2.0).await;
        assert!(t50 <= 0.20 + 1e-9, "{hz} Hz: half the lights at {t50:.3} s");
        assert!(
            t90 <= 0.25 + 1e-9,
            "{hz} Hz: 90% of the lights on their way at {t90:.3} s"
        );
        assert!(
            t90 < arrived && arrived <= 0.45 + 1e-9,
            "{hz} Hz: 90% of the lights arrived at {arrived:.3} s"
        );
        let reds: Vec<Vec<bool>> = readings
            .iter()
            .map(|r| {
                lab_hue(r.lights())
                    .into_iter()
                    .map(|h| hue_gap(h, red_hue) < 60.0)
                    .collect()
            })
            .collect();
        // No light is reassigned to another colour once the new hues show: each light
        // changes at most once, not-red to red, and once the fade has settled (3 easing
        // periods) the red lights stay the same.
        assert!(!reds.is_empty());
        for pair in reds.windows(2) {
            assert!(
                pair[0].iter().zip(&pair[1]).all(|(a, b)| !a || *b),
                "{hz} Hz: a light left red after t90"
            );
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let from = (3.0 * EASED * f64::from(hz)).ceil() as usize;
        let settled = &reds[from..];
        assert!(!settled.is_empty() && settled.iter().all(|r| r == &settled[0]));
        let count = reds.last().expect("reds").iter().filter(|&&r| r).count();
        #[allow(clippy::cast_precision_loss)]
        let off = (count as f64 - LIGHTS as f64 / 2.0).abs();
        assert!(off <= 0.01 * LIGHTS as f64, "{hz} Hz: {count} red lights");
        let last = readings.last().expect("readings").lights();
        assert!(last.column(0).iter().all(|&l| l > 0.0));
    }
}

#[tokio::test]
async fn test_a_signal_into_response_sets_how_fast_a_cut_shows() {
    // response 0 leaves only the 1 s rest: the cut is slow. A 1 x 1 signal of 40 into
    // PaletteString's response input (handed on to Palette's, then HueSmooth's) wins over the
    // setting: the cut is as fast as the default.
    let slow = string2("response 0; ");
    let t90_slow = cut(&slow, 40, 2.0).await.t90;
    assert!(
        t90_slow > 0.5,
        "response 0 still showed the cut at {t90_slow:.3} s"
    );
    let driven = string_config(
        2,
        "response 0; connect fast response; ",
        LIGHTS,
        "    node literal fast matrix [[40]];\n",
    );
    let t90 = cut(&driven, 40, 2.0).await.t90;
    assert!(
        t90 <= 0.25 + 1e-9,
        "the connected response showed the cut at {t90:.3} s"
    );
}

// --- 12. Easing: each light fades to its colour in OKLab -------------------------------------

/// PaletteString without its easing, built by hand beside the string: the colour (OKLab) each
/// light eases to.
fn uneased() -> String {
    format!(
        "    node Palette pal {{ count 2; connect pic cells; }}\n    node Lift dim {{ connect pal.colors input; connect pal.brightness level; }}\n    node Allocate old {{ count {LIGHTS}; seed 7; connect dim colors; connect pal.shares shares; }}\n    node ConsoleSink old_out {{ fps 30; connect old; }}\n"
    )
}

/// 1 s of green, then half red and half blue for 2 s, into a PaletteString (`count 2` plus
/// `extra`) and the uneased chain beside it: the string's `out` frame and the uneased lights
/// at every pull from the cut.
async fn eased_cut(hz: u32, extra: &str) -> (Vec<Frame>, Vec<Array2<f32>>) {
    let green = cells(&[(GREEN, CELLS)]);
    let new = cells(&[(RED, 72), (BLUE, 72)]);
    let config = string_config(2, extra, LIGHTS, &uneased());
    let mut built = build(&config, "tv", &[]);
    let mut screen = Screen::start(&mut built, hz).await;
    screen.hold(&mut still(&green), 1.0).await;
    let start = screen.picture + 1;
    let (node, port) = screen.outputs["out"].clone();
    let (mut frames, mut targets) = (Vec::new(), Vec::new());
    for _ in 0..2 * hz {
        screen
            .pull(&mut |k| {
                if k >= start {
                    new.clone()
                } else {
                    green.clone()
                }
            })
            .await;
        let latest = &screen.runtime().executor().latest;
        frames.push(latest[&key(&node, &port)].clone());
        targets.push(data(&latest[&key("old", "out")]));
    }
    screen.finish().await;
    (frames, targets)
}

/// Each row's distance from `a` to `b`.
fn distances(a: &Array2<f32>, b: &Array2<f32>) -> Vec<f64> {
    a.rows()
        .into_iter()
        .zip(b.rows())
        .map(|(x, y)| distance(x, y))
        .collect()
}

/// Each row's largest absolute change from `a` to `b`.
fn changes(a: &Array2<f32>, b: &Array2<f32>) -> Vec<f32> {
    a.rows()
        .into_iter()
        .zip(b.rows())
        .map(|(x, y)| {
            x.iter()
                .zip(y.iter())
                .map(|(p, q)| (p - q).abs())
                .fold(0.0, f32::max)
        })
        .collect()
}

fn close(a: &Array2<f32>, b: &Array2<f32>, tolerance: f32) -> bool {
    a.shape() == b.shape()
        && a.iter()
            .zip(b.iter())
            .all(|(x, y)| (x - y).abs() <= tolerance)
}

#[tokio::test]
async fn test_a_light_given_a_new_colour_eases_there_in_oklab_by_the_pull_time() {
    for hz in [40_u32, 100] {
        let (frames, targets) = eased_cut(hz, "").await;
        let lights: Vec<Array2<f32>> = frames.iter().map(data).collect();
        let keep = (-1.0 / (f64::from(hz) * EASED)).exp();
        let first = (1..hz as usize)
            .find(|&i| !close(&targets[i], &targets[i - 1], 1e-6))
            .expect("the cut reaches the lights");
        // Lights the cut first gave a new colour
        let changed: Vec<bool> = changes(&targets[first], &targets[first - 1])
            .into_iter()
            .map(|c| c > 0.1)
            .collect();
        assert!(changed.iter().filter(|&&c| c).count() >= 10);
        // Before the cut reaches the lights, the string shows what the uneased chain shows
        assert!(close(&lights[first - 1], &targets[first - 1], 1e-4));
        // The pull the new colour arrives on moves a light only part of the way: one pull's
        // share of the jump
        let jump = distances(&targets[first], &lights[first - 1]);
        let left = distances(&targets[first], &lights[first]);
        for i in (0..LIGHTS).filter(|&i| changed[i]) {
            let ratio = left[i] / jump[i];
            assert!(
                (ratio - keep).abs() <= 0.01,
                "{hz} Hz: light {i} kept {ratio:.4}"
            );
        }
        // On every pull whose target held still, what is left shrinks by exp(-dt / easing):
        // the fade is in OKLab and depends on time, not on the pull rate
        let mut ratios = Vec::new();
        for i in first + 1..lights.len() {
            let held = changes(&targets[i], &targets[i - 1]);
            let before = distances(&targets[i], &lights[i - 1]);
            let after = distances(&targets[i], &lights[i]);
            for j in 0..LIGHTS {
                if held[j] < 1e-6 && before[j] > 0.02 {
                    ratios.push(after[j] / before[j]);
                }
            }
        }
        assert!(ratios.len() > LIGHTS);
        for ratio in ratios {
            assert!(
                (ratio - keep).abs() <= 0.01,
                "{hz} Hz: a pull kept {ratio:.4}"
            );
        }
        // Two seconds after the cut every light is close to the uneased chain's colour
        let gaps = distances(
            targets.last().expect("targets"),
            lights.last().expect("lights"),
        );
        let worst = gaps.into_iter().fold(0.0, f64::max);
        assert!(worst < 0.01, "{hz} Hz: {worst}");
    }
}

#[tokio::test]
async fn test_easing_0ms_shows_each_new_colour_on_the_pull_it_arrives() {
    for hz in [40_u32, 100] {
        let (frames, targets) = eased_cut(hz, "easing 0ms; ").await;
        assert_eq!(frames.len(), targets.len());
        for (frame, target) in frames.iter().zip(&targets) {
            assert!(close(&data(frame), target, 1e-4), "{hz} Hz");
        }
    }
}

#[tokio::test]
async fn test_the_eased_lights_stay_finite_oklab_rows() {
    let (frames, _) = eased_cut(40, "").await;
    for frame in &frames {
        let ty = frame.payload().payload_type();
        assert!(std::ptr::eq(ty, &OKLAB), "{}", ty.class_name);
        let lights = data(frame);
        assert_eq!(lights.dim(), (LIGHTS, 3));
        assert!(lights.iter().all(|v| v.is_finite()));
    }
}

#[tokio::test]
async fn test_the_lights_are_oklab_at_the_pictures_brightness_with_their_slot_colours_hue() {
    // A dim picture: Palette's brightness is about 0.45, and each lit light, once eased, shows
    // its slot colour (Palette's colors, at full brightness) scaled in linear light to that
    // brightness: OKLab in, OKLab out
    let picture = cells(&[([0.5, 0.1, 0.05], 72), ([0.05, 0.1, 0.4], 72)]);
    let config = string_config(2, "", LIGHTS, &uneased());
    let mut built = build(&config, "tv", &["pal"]);
    let pal = built.others["pal"].clone();
    let mut screen = Screen::start(&mut built, 40).await;
    screen.hold(&mut still(&picture), 3.0).await;
    let (node, port) = screen.outputs["out"].clone();
    let frame = screen.runtime().executor().latest[&key(&node, &port)].clone();
    let brightness = f64::from(
        screen
            .latest(&pal["brightness"].0, &pal["brightness"].1)
            .expect("brightness")[[0, 0]],
    );
    let colors = screen
        .latest(&pal["colors"].0, &pal["colors"].1)
        .expect("colors");
    screen.finish().await;
    let slots = colors.slice(ndarray::s![..-1, ..]).to_owned();
    assert!(std::ptr::eq(frame.payload().payload_type(), &OKLAB));
    assert!((brightness - 0.45).abs() <= 0.01, "brightness {brightness}");
    let lights = data(&frame);
    assert!(lights.column(0).iter().all(|&l| l > 0.0));
    for p in peak(lights.view()) {
        assert!((p - brightness).abs() <= 1e-3, "a light's peak {p}");
    }
    let slot_hues = lab_hue(slots.view());
    let worst = lab_hue(lights.view())
        .into_iter()
        .map(|h| {
            slot_hues
                .iter()
                .map(|s| hue_gap(h, *s))
                .fold(f64::INFINITY, f64::min)
        })
        .fold(0.0, f64::max);
    assert!(
        worst < 0.1,
        "each light shows one slot colour's hue ({worst})"
    );
    assert_eq!(slot_hues.len(), 2);
    assert!(hue_gap(slot_hues[0], slot_hues[1]) > 90.0);
}

// --- 3, 5, 6. A still gradient, noisy or clean, and a slow pan -------------------------------

/// Lights on the string in the gradient tests: the count PR #29's figures were measured at.
const GRADIENT_LIGHTS: usize = 530;

/// Gaussian noise, seeded: SplitMix64 for uniforms, Box-Muller for normals. Not numpy's
/// stream (owner, 2026-12-17: no exact numpy noise), the same size of noise.
struct Noise {
    state: u64,
    spare: Option<f64>,
}

impl Noise {
    fn new(seed: u64) -> Self {
        Self {
            state: seed,
            spare: None,
        }
    }

    fn uniform(&mut self) -> f64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        #[allow(clippy::cast_precision_loss)]
        let u = (z >> 11) as f64 / (1_u64 << 53) as f64;
        u
    }

    fn normal(&mut self, sigma: f64) -> f64 {
        if let Some(v) = self.spare.take() {
            return v * sigma;
        }
        let u1 = self.uniform().max(f64::MIN_POSITIVE);
        let u2 = self.uniform();
        let r = (-2.0 * u1.ln()).sqrt();
        let theta = 2.0 * std::f64::consts::PI * u2;
        self.spare = Some(r * theta.sin());
        r * theta.cos() * sigma
    }
}

/// The sunset gradient, `pan` degrees a second, with Gaussian `noise` drawn once per picture.
fn gradient_picture(noise: f64, pan: f64) -> impl FnMut(i64) -> Array2<f32> {
    let mut rng = Noise::new(2);
    let mut pictures: BTreeMap<i64, Array2<f32>> = BTreeMap::new();
    move |k| {
        pictures
            .entry(k)
            .or_insert_with(|| {
                #[allow(clippy::cast_precision_loss)]
                let x = sunset(pan * k as f64 / FPS, CELLS);
                if noise > 0.0 {
                    #[allow(clippy::cast_possible_truncation)]
                    x.mapv(|v| (f64::from(v) + rng.normal(noise)).clamp(0.0, 1.0) as f32)
                } else {
                    x
                }
            })
            .clone()
    }
}

/// 6 s of the sunset gradient into a Palette and an Allocate of [`GRADIENT_LIGHTS`] lights
/// (PaletteString's first half); after a 1 s warm-up: the pulls whose colors or shares
/// jittered, and the lights moved.
async fn gradient(hz: u32, noise: f64, pan: f64) -> (usize, usize) {
    let mut picture = gradient_picture(noise, pan);
    let config = palette_config("count 4;", GRADIENT_LIGHTS, "");
    let mut built = build(&config, "pal", &[]);
    let mut screen = Screen::start(&mut built, hz).await;
    let (mut jittery, mut moved) = (0, 0);
    let mut last = screen.pull(&mut picture).await;
    for i in 1..6 * hz {
        let reading = screen.pull(&mut picture).await;
        if i > hz {
            let (now, was) = (
                reading.rows.as_ref().expect("rows"),
                last.rows.as_ref().expect("rows"),
            );
            moved += now.iter().zip(was).filter(|(a, b)| a != b).count();
            let (shares, was_shares) = (reading.shares(), last.shares());
            let n = shares.len() - 1;
            let lit: Vec<bool> = shares.iter().take(n).map(|&s| s > 0.0).collect();
            let was_lit: Vec<bool> = was_shares.iter().take(n).map(|&s| s > 0.0).collect();
            let shift = shares
                .iter()
                .zip(was_shares.iter())
                .map(|(a, b)| (a - b).abs())
                .fold(0.0, f32::max);
            let mut still = lit == was_lit && shift < 0.005;
            if still && lit.iter().any(|&l| l) {
                let now_hues = lab_hue(reading.colors().view());
                let was_hues = lab_hue(last.colors().view());
                let step = (0..n)
                    .filter(|&s| lit[s])
                    .map(|s| hue_gap(now_hues[s], was_hues[s]))
                    .fold(0.0, f64::max);
                still = step < 1.0;
            }
            jittery += usize::from(!still);
        }
        last = reading;
    }
    screen.finish().await;
    (jittery, moved)
}

/// HueSmooth's `drift` at every pull of 6 s of the sunset gradient, after a 1 s warm-up.
async fn drifts(hz: u32, noise: f64, pan: f64) -> Vec<f64> {
    let mut picture = gradient_picture(noise, pan);
    let config = smooth_config("");
    let mut built = build(&config, "held", &[]);
    let mut screen = Screen::start(&mut built, hz).await;
    let readings = screen.hold(&mut picture, 6.0).await;
    screen.finish().await;
    readings[hz as usize + 1..]
        .iter()
        .map(Reading::drift)
        .collect()
}

#[tokio::test]
async fn test_a_noisy_still_gradient_holds_still_at_every_pull_rate() {
    // Lights PR #29's Palette moved on Python's noisy picture (300 ms smoothing)
    let pr29_moved = [(40, 53), (60, 57), (100, 51)];
    for (hz, pr29) in pr29_moved {
        let (jittery, moved) = gradient(hz, 2.0 / 255.0, 0.0).await;
        assert_eq!(jittery, 0, "{hz} Hz: {jittery} jittery pulls");
        assert!(moved <= pr29, "{hz} Hz: {moved} lights moved");
        // The shipped tuning moves 7 to 10 in Python; a response ten times too fast moves 23
        // or more
        assert!(moved <= 15, "{hz} Hz: {moved} lights moved");
    }
}

#[tokio::test]
async fn test_hue_smooth_drift_on_a_noisy_still_picture_is_about_0_003_at_every_pull_rate() {
    let mut medians = Vec::new();
    for hz in RATES {
        let m = median(&mut drifts(hz, 2.0 / 255.0, 0.0).await);
        assert!((m - 0.003).abs() <= 0.001, "{hz} Hz: drift {m:.4}");
        medians.push(m);
    }
    let (lo, hi) = medians
        .iter()
        .fold((f64::INFINITY, 0.0_f64), |(lo, hi), &m| {
            (lo.min(m), hi.max(m))
        });
    assert!(
        hi <= 1.2 * lo,
        "drift grows with the pull rate: {medians:?}"
    );
}

#[tokio::test]
async fn test_a_still_clean_picture_moves_no_light() {
    for hz in RATES {
        assert_eq!(gradient(hz, 0.0, 0.0).await, (0, 0), "{hz} Hz");
    }
}

#[tokio::test]
async fn test_a_slow_pan_drifts_well_above_the_noise_of_a_still_picture() {
    let still = median(&mut drifts(40, 2.0 / 255.0, 0.0).await);
    let pan = median(&mut drifts(40, 2.0 / 255.0, 10.0).await);
    assert!(pan > 5.0 * still, "pan {pan} vs still {still}");
    // 10 degrees a second, drift averaged over 160 ms: about 0.034
    assert!((pan - 0.034).abs() <= 0.15 * 0.034, "pan drift {pan}");
}

// --- 4. A mostly black picture, a picture from a literal -------------------------------------

#[tokio::test]
async fn test_a_literal_picture_into_the_cells_input_lights_the_string_by_its_shares() {
    // 3 red, 1 blue and 1 black cell, from a literal color node wired into PaletteString's
    // cells input
    let config = string2("").replace(
        &source(),
        "    node literal pic color:srgb [[1, 0, 0], [1, 0, 0], [1, 0, 0], [0, 0, 1], [0, 0, 0]];\n",
    );
    let mut built = build(&config, "tv", &[]);
    let (node, port) = built.outputs["out"].clone();
    let mut ticker = Ticker::start(&mut built.runtime).await.expect("starts");
    for n in 0..60 {
        ticker.tick(f64::from(n) / FPS).await.expect("in order");
    }
    let lights = data(&ticker.runtime.executor().latest[&key(&node, &port)]);
    ticker.finish().await;
    let lit: Vec<bool> = lights.column(0).iter().map(|&l| l > 0.0).collect();
    assert!((mean(&lit) - 0.8).abs() <= 0.01, "{} lit", mean(&lit));
    let red_hue = one_hue(RED);
    #[allow(clippy::cast_precision_loss)]
    let red = lab_hue(lights.view())
        .into_iter()
        .zip(&lit)
        .filter(|(h, l)| **l && hue_gap(*h, red_hue) < 10.0)
        .count() as f64;
    #[allow(clippy::cast_precision_loss)]
    let want = 0.6 * LIGHTS as f64;
    assert!(
        (red - want).abs() <= 0.01 * LIGHTS as f64,
        "{red} red lights"
    );
}

/// Sinks on Palette's `brightness` and `accent`, and a reader of its `table` outside it, as
/// docs/nodes.md shows: HueStats on the smoothed table.
const READERS: &str = "    node HueStats stats { connect pal.table; }\n    node ConsoleSink dark { fps 30; connect stats.dark; }\n    node ConsoleSink level { fps 30; connect pal.brightness; }\n    node ConsoleSink accent { fps 30; connect pal.accent; }\n";

#[tokio::test]
async fn test_a_90_percent_black_picture_lights_only_its_coloured_tenth() {
    let dim_red = [0.5, 0.0, 0.0];
    let picture = cells(&[(BLACK, 90), (dim_red, 10)]);
    for uncounted in ["spread", "off"] {
        let config = palette_config(
            &format!("count 4; uncounted \"{uncounted}\";"),
            LIGHTS,
            READERS,
        )
        .replace(&format!("cells {CELLS};"), "cells 100;");
        let mut built = build(&config, "pal", &[]);
        let mut screen = Screen::start(&mut built, 40).await;
        let readings = screen.hold(&mut still(&picture), 1.0).await;
        let dark = f64::from(screen.latest("stats", "dark").expect("dark")[[0, 0]]);
        screen.finish().await;
        let last = readings.last().expect("readings");
        let shares = last.shares();
        for (got, want) in shares.iter().zip([0.1, 0.0, 0.0, 0.0, 0.9]) {
            assert!(
                (f64::from(*got) - want).abs() <= 1e-3,
                "{uncounted}: shares {shares}"
            );
        }
        assert_eq!(shares.len(), 5);
        let first = last.colors().slice(ndarray::s![..1, ..]).to_owned();
        assert!(hue_gap(lab_hue(first.view())[0], one_hue(RED)) < 2.0);
        assert!(
            (peak(first.view())[0] - 1.0).abs() <= 1e-3,
            "the slot colour at full brightness"
        );
        let brightness = last.out["brightness"].as_ref().expect("brightness")[[0, 0]];
        assert!(
            (f64::from(brightness) - 0.5).abs() <= 1e-3,
            "brightness {brightness}"
        );
        let accent = last.out["accent"].as_ref().expect("accent");
        assert!(
            (peak(accent.view())[0] - 1.0).abs() <= 1e-4,
            "the accent in OKLab, at full brightness"
        );
        assert!(
            close(accent, &to_lab(rows(&[RED]).view()), 1e-3),
            "accent {accent}"
        );
        assert!(
            (dark - 0.9).abs() <= 1e-3,
            "a HueStats on Palette's table reads the dark part"
        );
    }
}

/// a577c2b's gate (errata E19): the slots empty when the smoothed table's lit part, 1 - its
/// dark row's n read in float32, is `PART_EPS` or less, or when no window or neutral row holds
/// over 1e-9; never on the lit rows' sum. On a long smoothed fade at 40 Hz the dark row stalls
/// 1.19e-6 short of 1 in float32 while the lit rows keep shrinking: the slots hold until the
/// windows are empty (about 17 s), seconds after the lit rows' sum passed `PART_EPS`.
#[tokio::test]
async fn test_a_fade_to_black_keeps_its_slots_while_the_lit_part_is_over_part_eps() {
    let clean = sunset(0.0, CELLS);
    let config = palette_config("count 4;", GRADIENT_LIGHTS, "");
    let mut built = build(&config, "pal", &[]);
    let mut screen = Screen::start(&mut built, 40).await;
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let mut fade = |k: i64| clean.mapv(|v| v * (1.0 - k as f64 / 80.0).max(0.0) as f32);
    let readings = screen.hold(&mut fade, 20.0).await;
    screen.finish().await;
    let (mut empty, mut lit, mut sums) = (Vec::new(), Vec::new(), Vec::new());
    for reading in &readings {
        let table = reading.out["table"].as_ref().expect("table");
        let slots = reading.out["slots"].as_ref().expect("slots");
        empty.push(slots.column(0).iter().all(|&v| v == 0.0 || v.is_nan()));
        lit.push(1.0 - f64::from(table[[361, 0]])); // hue_table's DARK_ROW, column N
        sums.push(
            table
                .slice(ndarray::s![..361, 0])
                .iter()
                .map(|&v| f64::from(v))
                .sum::<f64>(),
        );
    }
    assert!(
        *empty.last().expect("readings"),
        "the fade empties the slots"
    );
    let first = empty.iter().position(|&e| e).expect("empties");
    assert!(empty[first..].iter().all(|&e| e));
    // Every window of 22 bins at or under 1e-9 bounds the lit rows' sum by about 17 windows
    // and the neutral row
    assert!(
        lit[first] <= 1e-6 || sums[first] <= 2e-8,
        "{first}: {} {}",
        lit[first],
        sums[first]
    );
    let sum_gone = sums.iter().position(|&s| s <= 1e-6).expect("the sum goes");
    assert!(
        sum_gone + 4 * 40 < first,
        "the lit rows' sum is not the gate ({sum_gone} vs {first})"
    );
}

// --- 7. Build --------------------------------------------------------------------------------

#[tokio::test]
async fn test_hue_smooth_builds_with_no_cycle_warning_and_writes_drift_on_every_pull() {
    for config in [string2(""), smooth_config("")] {
        let plan = parse_config(&config).unwrap_or_else(|e| panic!("{e}"));
        assert!(plan.cycle_warning.is_none(), "{:?}", plan.cycle_warning);
    }
    let picture = sunset(0.0, CELLS);
    let mut built = build(&smooth_config(""), "held", &[]);
    let mut screen = Screen::start(&mut built, 60).await;
    for _ in 0..30 {
        let reading = screen.pull(&mut still(&picture)).await;
        assert!(reading.out["drift"].is_some() && reading.out["out"].is_some());
    }
    screen.finish().await;
}

// --- 9, 10. The shipped file -----------------------------------------------------------------

#[test]
fn test_rasl_palette_loads_through_every_loader_and_its_lines_are_locked() {
    // Python also checks the shipped file's lines are locked (`statement_lock`), which waits
    // for locks (bead rasl-r8l); here both loaders build it.
    let text = string_config(4, "", LIGHTS, "");
    let dir = std::env::temp_dir().join(format!("rasl-palette-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a temp dir");
    let path = dir.join("rasl.conf");
    std::fs::write(&path, &text).expect("written");
    let from_file = rasl_config::load_config(&path).unwrap_or_else(|e| panic!("{e}"));
    let from_text = parse_config(&text).unwrap_or_else(|e| panic!("{e}"));
    std::fs::remove_dir_all(&dir).ok();
    for plan in [from_file, from_text] {
        let out = public_outputs(&text, &plan, "tv")["out"].0.clone();
        let targets: Vec<&str> = plan
            .edges()
            .filter(|e| *e.source == *out)
            .map(|e| &*e.target)
            .collect();
        assert_eq!(targets, ["out"]);
    }
}

// --- 11. Docs --------------------------------------------------------------------------------

fn docs() -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/nodes.md");
    std::fs::read_to_string(path).expect("docs/nodes.md")
}

/// The first `nginx` example after `heading` in docs/nodes.md.
fn docs_example(heading: &str) -> String {
    let docs = docs();
    let section = docs.split_once(heading).expect("the heading").1;
    let example = section.split_once("```nginx").expect("an example").1;
    example.split_once("```").expect("closed").0.to_string()
}

fn edges(plan: &ExecutionPlan) -> BTreeSet<(String, String, String, String)> {
    plan.edges()
        .map(|e| {
            (
                e.source.to_string(),
                e.source_port.to_string(),
                e.target.to_string(),
                e.target_port.to_string(),
            )
        })
        .collect()
}

#[test]
fn test_the_docs_palette_string_example_builds() {
    let example = docs_example("### PaletteString");
    assert!(example
        .trim_start()
        .starts_with("@include \"rasl:palette\";"));
    let plan = parse_config(&example).unwrap_or_else(|e| panic!("{e}"));
    let (node, port) = public_outputs(&example, &plan, "tv")["out"].clone();
    let from: Vec<(String, String)> = edges(&plan)
        .into_iter()
        .filter(|(s, ..)| *s == node)
        .map(|(_, p, t, _)| (p, t))
        .collect();
    assert_eq!(from, [(port, "string".to_string())]);
}

#[test]
fn test_the_docs_example_builds_with_allocated_lights_lifted_to_the_brightness() {
    let example = docs_example("### Example: a screen-reactive string");
    let consumer = "    node TwinkleEffect tw { connect sparkle input; }\n}";
    let config = format!(
        "{}{consumer}",
        example.trim_end().strip_suffix('}').expect("a graph block")
    );
    let plan = parse_config(&config).unwrap_or_else(|e| panic!("{e}"));
    let edges = edges(&plan);
    let has = |s: &str, p: &str, t: &str, tp: &str| {
        edges.contains(&(s.to_string(), p.to_string(), t.to_string(), tp.to_string()))
    };
    assert!(has("sparkle", "out", "tw", "input"));
    let screen = public_outputs(&config, &plan, "screen");
    let at = |name: &str| screen[name].clone();
    assert!(has(&at("colors").0, &at("colors").1, "lights", "colors"));
    assert!(has(&at("shares").0, &at("shares").1, "lights", "shares"));
    assert!(has("lights", "out", "lit", "input"));
    assert!(has(
        &at("brightness").0,
        &at("brightness").1,
        "lit",
        "level"
    ));
    assert!(has(&at("accent").0, &at("accent").1, "sparkle", "input"));
    assert!(has("motion", "energy", "sparkle", "level"));
    assert!(plan
        .nodes()
        .get("lights")
        .is_some_and(|n| n.as_any().downcast_ref::<AllocateNode>().is_some()));
    assert!(std::ptr::eq(plan.output_types[&key("lit", "out")], &OKLAB));
    // The long form of PaletteString eases each light as the short form does
    assert!(has("lit", "out", "ease", "input"));
    assert!(std::ptr::eq(
        plan.output_types[&key("ease", "output")],
        &OKLAB
    ));
}
