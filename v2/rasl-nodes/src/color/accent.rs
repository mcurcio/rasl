//! `Accent`: a picture's single most colourful coloured cell. A port of
//! `nodes/color/accent.py`.

use std::sync::Arc;

use ndarray::Array2;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError,
    NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, UpdatePlan,
};
use serde::Deserialize;

use crate::support::{check, node_accessors, parse, schema, MakeFrame, NodeBase};
use rasl_color::hue_table::{
    is_coloured, read_cells, Cells, MIN_SATURATION, MIN_SATURATION_CEILING, MIN_SATURATION_FLOOR,
};
use rasl_color::{new_color, COLOR, OKLAB};

/// Settings of an `Accent` or `HueHistogram` node: the one threshold of what has colour.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MinSaturationConfig {
    /// The settings every node has (read by [`crate::support::parse`]).
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// OKLCH chroma over lightness under which a lit cell is neutral, 0.02..0.5.
    #[serde(default = "min_saturation")]
    #[schemars(
        description = "OKLCH chroma over lightness under which a lit cell is neutral, and never the accent; beside a HueHistogram, set both from one graph-type param (as Palette does) so they agree on what has colour",
        range(min = 0.02, max = 0.5)
    )]
    pub min_saturation: f64,
}

crate::support::with_base!(MinSaturationConfig);

fn min_saturation() -> f64 {
    MIN_SATURATION
}

impl MinSaturationConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] on `min_saturation` out of range.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::range(
            "min_saturation",
            c.min_saturation,
            MIN_SATURATION_FLOOR,
            MIN_SATURATION_CEILING,
        )?;
        Ok(c)
    }
}

/// 1 x 3 OKLab: the coloured cell of highest OKLCH chroma, as read (the first on a tie);
/// `[[0, 0, 0]]` when none is coloured (Python's `accent`).
#[allow(clippy::cast_possible_truncation)]
pub fn accent(cells: &Cells, min_saturation: f64) -> Array2<f32> {
    let pool = is_coloured(cells, min_saturation);
    let mut best: Option<(usize, f64)> = None;
    for (i, &coloured) in pool.iter().enumerate() {
        let chroma = if coloured {
            cells.lab[[i, 1]].hypot(cells.lab[[i, 2]])
        } else {
            -1.0
        };
        // numpy's argmax: the first maximum; a NaN is the maximum
        let better = match best {
            None => true,
            Some((_, b)) => !b.is_nan() && (chroma > b || chroma.is_nan()),
        };
        if better {
            best = Some((i, chroma));
        }
    }
    match best {
        Some((i, _)) if pool.iter().any(|&p| p) => {
            Array2::from_shape_fn((1, 3), |(_, c)| cells.lab[[i, c]] as f32)
        }
        _ => Array2::zeros((1, 3)),
    }
}

/// The coloured cell of highest OKLCH chroma, in OKLab; black when no cell is coloured.
///
/// A new picture is one whose timestamp differs from the last seen. `out` (1 x 3 OKLab) is
/// written on every pull once a picture has come, stamped with that picture's timestamp;
/// an empty picture writes nothing new. A reload takes a new `min_saturation` from the next
/// picture on.
pub struct AccentNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    min_saturation: f64,
    topic: Arc<str>,
    last_stamp: Option<f64>,
    accent: Option<Array2<f32>>,
    stamp: f64,
}

impl AccentNode {
    /// A node with these settings.
    pub fn new(config: &MinSaturationConfig) -> Self {
        Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([(
                "input",
                InputPortSpec::new(&COLOR).describe(
                    "The picture's cells, N x 3 of any model; a plain N x 3 matrix is taken as sRGB",
                ),
            )]),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&OKLAB)
                    .count(CountSpec::Fixed(1))
                    .describe("1 x 3 OKLab: the most colourful coloured cell; black when none is coloured"),
            )]),
            min_saturation: config.min_saturation,
            topic: format!("accent.{}", config.base.id).into(),
            last_stamp: None,
            accent: None,
            stamp: 0.0,
        }
    }

    fn build(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&MinSaturationConfig::parse(config)?)))
    }
}

#[async_trait::async_trait]
impl Node for AccentNode {
    node_accessors!();

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        let c = update
            .downcast::<MinSaturationConfig>()
            .expect("the reload check gives a MinSaturationConfig");
        self.min_saturation = c.min_saturation;
    }

    /// On a new picture, find its accent; then write it.
    ///
    /// # Errors
    /// A plain matrix that is not N x 3.
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        if let Some(frame) = io.read("input")? {
            if Some(frame.timestamp()) != self.last_stamp {
                self.last_stamp = Some(frame.timestamp());
                let cells = read_cells(frame.payload()).map_err(NodeError::from_error)?;
                if !cells.peak.is_empty() {
                    self.accent = Some(accent(&cells, self.min_saturation));
                    self.stamp = frame.timestamp();
                }
            }
        }
        if let Some(accent) = &self.accent {
            let payload = new_color(&OKLAB, accent.clone(), None).map_err(NodeError::from_error)?;
            io.write("out", self.base.frame(&self.topic, self.stamp, payload))?;
        }
        Ok(())
    }
}

/// The reload check ([`NodeType::with_update`]) of Accent and HueHistogram: every setting is
/// taken in place, so the accent or the table found so far is kept.
pub(crate) fn update(_old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    Ok(UpdatePlan::InPlace(Box::new(MinSaturationConfig::parse(
        new,
    )?)))
}

register_node!(NodeType::new(
    "AccentNode",
    NodeKind::Transform,
    AccentNode::build,
    schema::<MinSaturationConfig>
)
.with_aliases(&["Accent"])
.with_update(update));
