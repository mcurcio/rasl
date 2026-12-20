//! What the shipped graph-type tests share: `TestPictureSource`, a source node the test hands
//! pictures to, colour helpers, and the public outputs of a graph-type node.

#![allow(dead_code)]

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ndarray::{concatenate, Array2, ArrayView2, Axis};
use rasl_color::{convert, Model};
use rasl_config::expand::expand;
use rasl_config::structure::read_graph_lines;
use rasl_config::{parse_document, ConfigValue};
use rasl_graph::{
    parse_node_config, register_node, CountSpec, ExecutionPlan, InputPortSpec, Node, NodeBase,
    NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext,
};
use rasl_signal::{Frame, MATRIX};
use serde_json::json;

// --- The test's picture source ---------------------------------------------------------------

/// The picture a [`PictureSource`] writes, shared with the test that hands it in.
pub type Feed = Arc<Mutex<Option<Frame>>>;

/// `TestPictureSource`: a source of pictures the test gives. `out` is `cells` x 3, plain
/// (taken as sRGB by a colour port). Each pull writes the last picture handed in, so a picture
/// keeps its timestamp until the next one comes, as a capture node's does. Nothing before the
/// first.
pub struct PictureSource {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    /// The picture it writes on each pull.
    pub feed: Feed,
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

pub fn picture_source(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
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

pub fn picture_schema() -> ConfigValue {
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
pub fn cells(parts: &[([f32; 3], usize)]) -> Array2<f32> {
    let views: Vec<Array2<f32>> = parts
        .iter()
        .map(|(colour, n)| Array2::from_shape_fn((*n, 3), |(_, c)| colour[c]))
        .collect();
    concatenate(Axis(0), &views.iter().map(Array2::view).collect::<Vec<_>>()).expect("same width")
}

pub fn rows(colours: &[[f32; 3]]) -> Array2<f32> {
    Array2::from_shape_fn((colours.len(), 3), |(r, c)| colours[r][c])
}

pub fn to_lab(srgb: ArrayView2<'_, f32>) -> Array2<f32> {
    convert(srgb, Model::Srgb, Model::Oklab).expect("3 wide")
}

/// OKLCH hue of each sRGB row, in degrees 0..360.
pub fn hue_deg(srgb: ArrayView2<'_, f32>) -> Vec<f64> {
    lab_hue(to_lab(srgb).view())
}

/// OKLCH hue of each OKLab row (Palette's colours, PaletteString's lights), in degrees 0..360.
pub fn lab_hue(lab: ArrayView2<'_, f32>) -> Vec<f64> {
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

pub fn one_hue(colour: [f32; 3]) -> f64 {
    hue_deg(rows(&[colour]).view())[0]
}

/// The largest sRGB channel of each OKLab row: its brightness.
pub fn peak(lab: ArrayView2<'_, f32>) -> Vec<f64> {
    let srgb = convert(lab, Model::Oklab, Model::Srgb).expect("3 wide");
    srgb.rows()
        .into_iter()
        .map(|r| f64::from(r.iter().copied().fold(f32::MIN, f32::max)))
        .collect()
}

/// Distance between hues in degrees, 0..180.
pub fn hue_gap(a: f64, b: f64) -> f64 {
    ((a - b + 180.0).rem_euclid(360.0) - 180.0).abs()
}

#[allow(clippy::cast_precision_loss)]
pub fn mean(flags: &[bool]) -> f64 {
    flags.iter().filter(|&&f| f).count() as f64 / flags.len() as f64
}

pub fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let n = values.len();
    if n % 2 == 1 {
        values[n / 2]
    } else {
        (values[n / 2 - 1] + values[n / 2]) / 2.0
    }
}

pub fn data(frame: &Frame) -> Array2<f32> {
    frame
        .payload()
        .as_matrix()
        .expect("a matrix")
        .data()
        .clone()
}

/// The output ports of `node` (a node of a graph type in `config`), by name: the plan node and
/// port each reads, as the expansion record names them (a default port resolved to the plan
/// node's first output).
pub fn public_outputs(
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

pub fn key(node: &str, port: &str) -> (Arc<str>, Arc<str>) {
    (Arc::from(node), Arc::from(port))
}

pub fn distance(a: ndarray::ArrayView1<'_, f32>, b: ndarray::ArrayView1<'_, f32>) -> f64 {
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| f64::from(x - y).powi(2))
        .sum::<f64>()
        .sqrt()
}

pub fn close(a: &Array2<f32>, b: &Array2<f32>, tolerance: f32) -> bool {
    a.shape() == b.shape()
        && a.iter()
            .zip(b.iter())
            .all(|(x, y)| (x - y).abs() <= tolerance)
}

/// Gaussian noise, seeded: SplitMix64 for uniforms, Box-Muller for normals. Not numpy's
/// stream (owner, 2026-12-17: no exact numpy noise), the same size of noise.
pub struct Noise {
    state: u64,
    spare: Option<f64>,
}

impl Noise {
    pub fn new(seed: u64) -> Self {
        Self {
            state: seed,
            spare: None,
        }
    }

    pub fn uniform(&mut self) -> f64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        #[allow(clippy::cast_precision_loss)]
        let u = (z >> 11) as f64 / (1_u64 << 53) as f64;
        u
    }

    pub fn normal(&mut self, sigma: f64) -> f64 {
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

/// sRGB rows (clipped) of OKLCH colours at one `lightness` and `chroma`, one per hue in
/// degrees.
pub fn lch(lightness: f64, chroma: f64, hues: &[f64]) -> Array2<f32> {
    #[allow(clippy::cast_possible_truncation)]
    let lab = Array2::from_shape_fn((hues.len(), 3), |(i, c)| {
        let h = hues[i].to_radians();
        (match c {
            0 => lightness,
            1 => chroma * h.cos(),
            _ => chroma * h.sin(),
        }) as f32
    });
    convert(lab.view(), Model::Oklab, Model::Srgb)
        .expect("3 wide")
        .mapv(|v| v.clamp(0.0, 1.0))
}

/// An N x 3 sRGB picture: a one-row block (a colour) repeated its number of times; a block of
/// several rows taken as it is, its number ignored (as Python's `_cells`).
pub fn picture(parts: &[(Array2<f32>, usize)]) -> Array2<f32> {
    let blocks: Vec<Array2<f32>> = parts
        .iter()
        .map(|(rows, n)| {
            if rows.nrows() == 1 {
                let views = vec![rows.view(); *n];
                concatenate(Axis(0), &views).expect("same width")
            } else {
                rows.clone()
            }
        })
        .collect();
    concatenate(
        Axis(0),
        &blocks.iter().map(Array2::view).collect::<Vec<_>>(),
    )
    .expect("same width")
}

/// A config matrix literal of `rows`, each value written as the f64 it is (finite values: a
/// literal holds no NaN).
pub fn literal(rows: ArrayView2<'_, f32>) -> String {
    let rows: Vec<String> = rows
        .rows()
        .into_iter()
        .map(|r| {
            let values: Vec<String> = r.iter().map(|v| format!("{:?}", f64::from(*v))).collect();
            format!("[{}]", values.join(", "))
        })
        .collect();
    format!("[{}]", rows.join(", "))
}

/// The config's node `id` as a picture source, and its feed.
pub fn feed_of(runtime: &rasl_runtime::Runtime, id: &str) -> Option<Feed> {
    runtime
        .node(id)
        .and_then(|n| n.as_any().downcast_ref::<PictureSource>())
        .map(|p| Arc::clone(&p.feed))
}

/// A runtime for `plan`, its show inline (ticked by hand on the caller's task).
pub fn inline_runtime(plan: ExecutionPlan) -> rasl_runtime::Runtime {
    let (plan, nodes) = rasl_runtime::RunPlan::from_execution_plan(plan);
    let options = rasl_runtime::RuntimeOptions {
        show: rasl_runtime::ShowMode::Inline,
        ..rasl_runtime::RuntimeOptions::default()
    };
    rasl_runtime::Runtime::new(plan, nodes, options)
        .expect("a runtime")
        .0
}

/// What a tick showed: the last frame each node input was filled with, and each node's last
/// failure.
#[derive(Default)]
pub struct Seen {
    /// (node, port) -> the last frame the input was filled with.
    pub inputs: BTreeMap<(String, String), Frame>,
    /// node -> its last failure's message.
    pub failures: BTreeMap<String, String>,
}

/// An executor observer that keeps what it sees in a [`Seen`] the test reads.
pub struct Recorder(pub Arc<Mutex<Seen>>);

impl rasl_runtime::TickObserver for Recorder {
    fn published(&mut self, _node: &str, _port: &str, _frame: &Frame) {}
    fn input(&mut self, node: &str, port: &str, frame: &Frame) {
        self.0
            .lock()
            .expect("seen")
            .inputs
            .insert((node.to_string(), port.to_string()), frame.clone());
    }
    fn failed(&mut self, node: &str, error: &NodeError) {
        self.0
            .lock()
            .expect("seen")
            .failures
            .insert(node.to_string(), error.to_string());
    }
}

/// Watch `runtime`'s inputs and failures.
pub fn record(runtime: &mut rasl_runtime::Runtime) -> Arc<Mutex<Seen>> {
    let seen = Arc::new(Mutex::new(Seen::default()));
    runtime.executor_mut().observer = Some(Box::new(Recorder(Arc::clone(&seen))));
    seen
}
