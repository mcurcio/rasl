//! `Lift`: colours scaled to a brightness level in their own model, hue and saturation
//! kept. A port of `nodes/color/lift.py`.

use std::sync::Arc;

use ndarray::{Array1, Array2};
use rasl_color::light::{
    light_linear, peak_light, scale_light, scale_light_in_place, srgb_decode, Factor,
};
use rasl_color::payloads::model_of;
use rasl_color::{coerce_color, ColorError, COLOR, LIGHT_TYPES};
use rasl_graph::{
    register_node, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError, NodeError,
    NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, TypeRef,
};
use rasl_signal::{MatrixPayload, Payload, MATRIX};

use super::PlainConfig;
use crate::support::{
    clone_payload_like, header, keeps_type, node_accessors, retag, schema, stamp as stamp_header,
    MakeFrame, NodeBase,
};

/// Largest linear channel at or under which a row has no light: float32 rounding of black,
/// never a colour (Python's `_NO_LIGHT`).
pub const NO_LIGHT: f64 = 1e-7;

/// `color`'s rows, each scaled in linear light so its largest sRGB channel is `level`
/// (Python's `lift`).
///
/// `level` is clipped to 0..1 (NaN read as 0). A row with no light (peak at or under
/// [`NO_LIGHT`]) or holding NaN gets factor 0, its NaN values read as 0 first, so it comes
/// out as the model's black. No clip: an out-of-gamut colour keeps its hue and its negative
/// linear channels, scaled.
///
/// # Errors
/// If `color`'s model is not one whose light scales in its own space.
pub fn lift(color: &MatrixPayload, level: f64) -> Result<Array2<f32>, ColorError> {
    let target = if level.is_nan() {
        0.0
    } else {
        level.clamp(0.0, 1.0)
    };
    let dead: Vec<bool> = color
        .data()
        .rows()
        .into_iter()
        .map(|row| !row.iter().all(|v| v.is_finite()))
        .collect();
    let clean;
    let color = if dead.iter().any(|&d| d) {
        clean = clone_payload_like(
            color,
            color.data().mapv(|v| if v.is_finite() { v } else { 0.0 }),
        );
        &clean
    } else {
        color
    };
    let payload = Payload::Matrix(color.clone());
    let peak = peak_light(&payload)?;
    let decoded = srgb_decode(target);
    let factor: Array1<f64> = peak
        .iter()
        .zip(&dead)
        .map(|(&p, &d)| if !d && p > NO_LIGHT { decoded / p } else { 0.0 })
        .collect();
    let factor = factor.as_slice().expect("a factor array is contiguous");
    scale_light(&payload, Factor::PerRow(factor))
}

/// Scales each colour so its largest sRGB channel is `level`: the same colour, at a given
/// brightness, in its own model. `level` is 1 while nothing feeds it. Written whenever the
/// input has a frame, stamped with the newer of the input's and the level's timestamps.
pub struct LiftNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    topic: Arc<str>,
    /// Each row's light factor, refilled each pull.
    factors: Vec<f64>,
    /// The header of each commit, kept so a pull allocates nothing.
    header: rasl_graph::FrameHeader,
}

impl LiftNode {
    /// A node with these settings.
    pub fn new(config: &PlainConfig) -> Self {
        let mut input = InputPortSpec::new(&COLOR).describe(
            "Colours of rgb, linear, rec709, oklab or oklch; another model or a plain matrix is refused at load \
             (add a Color node)",
        );
        input.accepts = LIGHT_TYPES.iter().map(|ty| TypeRef::Type(ty)).collect();
        let base = NodeBase::new(&config.base);
        let topic: Arc<str> = format!("lift.{}", config.base.id).into();
        Self {
            inputs: PortSpecs::new([
                ("input", input),
                (
                    "level",
                    InputPortSpec::new(&MATRIX)
                        .count(CountSpec::Fixed(1))
                        .components(1)
                        .describe("1 x 1, 0..1: the largest sRGB channel each colour is scaled to; 1 while nothing feeds it"),
                ),
            ])
            .with_default("input"),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&COLOR).same_as(&["input"]),
            )]),
            factors: Vec::new(),
            header: header(&base, &topic, 0.0, &COLOR),
            topic,
            base,
        }
    }

    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&PlainConfig::parse(config)?)))
    }
}

#[async_trait::async_trait]
impl Node for LiftNode {
    node_accessors!();

    /// Pure: A function of this tick's inputs.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::Pure
    }

    /// Write the input's colours at `level`; nothing when the input has no frame.
    ///
    /// # Errors
    /// A level frame that is not one value, or a model whose light does not scale.
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read("input")? else {
            return Ok(());
        };
        let mut level = 1.0;
        let mut stamp = frame.timestamp();
        if let Some(level_frame) = io.read("level")? {
            stamp = stamp.max(level_frame.timestamp());
            let values = crate::support::matrix_of(level_frame, self.base.id())?;
            if values.size() != 1 {
                return Err(NodeError::new(format!(
                    "Lift's level must be one value, got shape ({}, {})",
                    values.count(),
                    values.channels()
                )));
            }
            level = f64::from(values.data()[[0, 0]]);
        }
        let color = coerce_color(frame.payload()).map_err(NodeError::from_error)?;
        let model = model_of(&color).filter(|&m| {
            light_linear(m, [0.0; 3]).is_some()
                && color.channels() == m.components()
                && keeps_type(&color, m.components())
        });
        let Some(model) = model else {
            // A model whose light is reached by converting (or an error): built whole
            let rows = lift(&color, level).map_err(NodeError::from_error)?;
            let out = self
                .base
                .frame(&self.topic, stamp, clone_payload_like(&color, rows));
            return io.write("out", out);
        };
        // lift(), into the output's buffer: each row's factor from its own light, a row
        // with NaN or inf (factor 0) read as 0 first
        let decoded = srgb_decode(if level.is_nan() {
            0.0
        } else {
            level.clamp(0.0, 1.0)
        });
        let data = color.data();
        self.factors.clear();
        for row in data.rows() {
            let live = row.iter().all(|v| v.is_finite());
            let peak = if live {
                let linear = light_linear(model, [row[0].into(), row[1].into(), row[2].into()])
                    .expect("a light model");
                linear[0].max(linear[1]).max(linear[2])
            } else {
                0.0
            };
            self.factors.push(if live && peak > NO_LIGHT {
                decoded / peak
            } else {
                0.0
            });
        }
        stamp_header(&mut self.header, &self.base, stamp);
        retag(&mut self.header, &color);
        let mut out = io
            .acquire_with("out", data.nrows(), Some(data.ncols()))?
            .buf;
        for (slot, &v) in out.iter_mut().zip(data.iter()) {
            *slot = if v.is_finite() { v } else { 0.0 };
        }
        scale_light_in_place(model, out.view_mut(), Factor::PerRow(&self.factors))
            .map_err(NodeError::from_error)?;
        io.commit("out", &self.header)
    }
}

register_node!(NodeType::new(
    "LiftNode",
    NodeKind::Transform,
    LiftNode::build,
    schema::<PlainConfig>
)
.with_aliases(&["Lift"]));
