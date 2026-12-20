//! `ColorCorrection`: colours corrected in linear light and encoded as device levels for an
//! LED driver. A port of `nodes/color/correction_node.py`.

use ndarray::{Array2, Axis};
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputPortSpec, Node, NodeConfigError, NodeError,
    NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext,
};
use rasl_signal::LEVELS;
use serde::Deserialize;

use crate::support::{blank_header, check, node_accessors, parse, schema, stamp_from, NodeBase};
use rasl_color::payloads::as_model_rows;
use rasl_color::{COLOR, LINEAR};

/// A `ColorCorrection` node's settings (Python's `ColorCorrectionNode.Config`).
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ColorCorrectionConfig {
    /// The settings every node has (read by [`crate::support::parse`]).
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Output gamma curve, 1..4.
    #[serde(default = "gamma")]
    #[schemars(description = "Output gamma curve", range(min = 1.0, max = 4.0))]
    pub gamma: f64,
    /// Saturation multiplier, 0..3.
    #[serde(default = "one")]
    #[schemars(description = "Saturation multiplier", range(min = 0.0, max = 3.0))]
    pub saturation: f64,
    /// Brightness multiplier, 0..2.
    #[serde(default = "one")]
    #[schemars(description = "Brightness multiplier", range(min = 0.0, max = 2.0))]
    pub brightness: f64,
    /// Red channel scale, 0..2.
    #[serde(default = "one")]
    #[schemars(description = "Red channel scale", range(min = 0.0, max = 2.0))]
    pub r_scale: f64,
    /// Green channel scale, 0..2.
    #[serde(default = "one")]
    #[schemars(description = "Green channel scale", range(min = 0.0, max = 2.0))]
    pub g_scale: f64,
    /// Blue channel scale, 0..2.
    #[serde(default = "one")]
    #[schemars(description = "Blue channel scale", range(min = 0.0, max = 2.0))]
    pub b_scale: f64,
    /// Red channel offset, -0.5..0.5.
    #[serde(default)]
    #[schemars(description = "Red channel offset", range(min = -0.5, max = 0.5))]
    pub r_offset: f64,
    /// Green channel offset, -0.5..0.5.
    #[serde(default)]
    #[schemars(description = "Green channel offset", range(min = -0.5, max = 0.5))]
    pub g_offset: f64,
    /// Blue channel offset, -0.5..0.5.
    #[serde(default)]
    #[schemars(description = "Blue channel offset", range(min = -0.5, max = 0.5))]
    pub b_offset: f64,
}

crate::support::with_base!(ColorCorrectionConfig);

fn gamma() -> f64 {
    2.2
}
fn one() -> f64 {
    1.0
}

impl ColorCorrectionConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] on the first setting out of its range.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::range("gamma", c.gamma, 1.0, 4.0)?;
        check::range("saturation", c.saturation, 0.0, 3.0)?;
        check::range("brightness", c.brightness, 0.0, 2.0)?;
        check::range("r_scale", c.r_scale, 0.0, 2.0)?;
        check::range("g_scale", c.g_scale, 0.0, 2.0)?;
        check::range("b_scale", c.b_scale, 0.0, 2.0)?;
        check::range("r_offset", c.r_offset, -0.5, 0.5)?;
        check::range("g_offset", c.g_offset, -0.5, 0.5)?;
        check::range("b_offset", c.b_offset, -0.5, 0.5)?;
        Ok(c)
    }
}

/// Corrects colours in linear light: per-channel scale and offset, saturation about Rec.
/// 709 luminance, brightness, a clip to 0..1, then `result ** (1 / gamma)`. The output is
/// k x 3 device levels (no colour model) at every gamma, for DdpSink and SacnUniverse.
///
/// The arithmetic follows numpy's dtypes step by step: the input's linear rows are float32,
/// the scale and offset float32 arrays, and the scalar settings Python floats, which numpy
/// 2 applies to float32 arrays in float32.
pub struct ColorCorrectionNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    gamma: f64,
    saturation: f64,
    brightness: f64,
    scale: [f32; 3],
    offset: [f32; 3],
    /// Converted rows, when the input is not already linear; reused.
    scratch: Array2<f32>,
    /// The header of each commit (device levels, untagged), kept so a pull allocates nothing.
    header: rasl_graph::FrameHeader,
}

impl ColorCorrectionNode {
    /// A node with these settings.
    #[allow(clippy::cast_possible_truncation)]
    pub fn new(config: &ColorCorrectionConfig) -> Self {
        let base = NodeBase::new(&config.base);
        Self {
            header: blank_header(&base, &LEVELS),
            scratch: Array2::zeros((0, 3)),
            base,
            inputs: PortSpecs::new([(
                "input",
                InputPortSpec::new(&COLOR)
                    .describe("Colours of any model; a plain k x 3 matrix is taken as sRGB"),
            )]),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&LEVELS)
                    .count_of("input")
                    .components(3)
                    .describe(
                        "k x 3 device levels for an LED driver (gamma-encoded, no colour model); \
                         DdpSink and SacnUniverse send them as they are, colour ports and Color refuse them",
                    ),
            )]),
            gamma: config.gamma,
            saturation: config.saturation,
            brightness: config.brightness,
            scale: [
                config.r_scale as f32,
                config.g_scale as f32,
                config.b_scale as f32,
            ],
            offset: [
                config.r_offset as f32,
                config.g_offset as f32,
                config.b_offset as f32,
            ],
        }
    }

    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&ColorCorrectionConfig::parse(config)?)))
    }

    /// The device levels of linear rows (the correction pipeline, in numpy's dtypes).
    #[allow(clippy::cast_possible_truncation)]
    pub fn correct(&self, linear: &Array2<f32>) -> Array2<f32> {
        let mut rgb = linear.clone();
        self.correct_in_place(rgb.view_mut());
        rgb
    }

    /// [`Self::correct`] where the rows are: the same values, bit for bit, allocating nothing.
    #[allow(clippy::cast_possible_truncation)]
    pub fn correct_in_place(&self, mut rgb: ndarray::ArrayViewMut2<'_, f32>) {
        // Step 2: channel scaling and offset (float32 arrays)
        for mut row in rgb.rows_mut() {
            for c in 0..3 {
                row[c] = row[c] * self.scale[c] + self.offset[c];
            }
        }
        // Step 3: saturation about Rec. 709 luminance, in linear light
        if self.saturation != 1.0 {
            let s = self.saturation as f32;
            for mut row in rgb.rows_mut() {
                let luma = 0.2126f32 * row[0] + 0.7152f32 * row[1] + 0.0722f32 * row[2];
                for c in 0..3 {
                    row[c] = luma + s * (row[c] - luma);
                }
            }
        }
        // Step 4: brightness
        if self.brightness != 1.0 {
            let b = self.brightness as f32;
            rgb.mapv_inplace(|v| v * b);
        }
        // Step 5: clip (NaN stays NaN, as np.clip keeps it)
        rgb.mapv_inplace(|v| if v.is_nan() { v } else { v.clamp(0.0, 1.0) });
        // Step 6: output gamma
        if self.gamma != 1.0 {
            let e = (1.0 / self.gamma) as f32;
            rgb.mapv_inplace(|v| v.powf(e));
        }
    }
}

#[async_trait::async_trait]
impl Node for ColorCorrectionNode {
    node_accessors!();

    /// Pure: Fixed corrections of this tick's input.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::Pure
    }

    /// Correct the input in linear light and write k x 3 device levels to `out`; nothing
    /// when `input` has no frame.
    ///
    /// # Errors
    /// A plain matrix that is not k x 3.
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read("input")?.cloned() else {
            return Ok(());
        };
        // The linear rows (the input's own, or converted into scratch), corrected in the
        // output's buffer
        let mut scratch = std::mem::take(&mut self.scratch);
        let result = (|| {
            let linear = as_model_rows(frame.payload(), &LINEAR, &mut scratch)
                .map_err(NodeError::from_error)?;
            debug_assert_eq!(linear.len_of(Axis(1)), 3);
            let mut out = io.acquire_with("out", linear.nrows(), Some(3))?.buf;
            out.assign(&linear);
            self.correct_in_place(out.view_mut());
            Ok::<(), NodeError>(())
        })();
        self.scratch = scratch;
        result?;
        stamp_from(&mut self.header, &frame);
        io.commit("out", &self.header)
    }
}

register_node!(NodeType::new(
    "ColorCorrectionNode",
    NodeKind::Transform,
    ColorCorrectionNode::build,
    schema::<ColorCorrectionConfig>
)
.with_aliases(&["ColorCorrection"]));
