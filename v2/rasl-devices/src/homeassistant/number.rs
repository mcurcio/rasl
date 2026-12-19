//! [`HassNumberNode`] (`HassNumber`): a number in Home Assistant whose value drives the graph,
//! and that the graph can set.

use rasl_graph::{
    register_node, CountSpec, InputPortSpec, NodeConfigError, NodeKind, NodeType, OutputPortSpec,
    PortSpecs,
};
use rasl_signal::{Payload, MATRIX};
use rasl_units::Frequency;
use serde::Deserialize;

use super::controlled::{Commanded, Controlled, ControlledNode, CurrentInput};
use super::discovery::{number_discovery, NumberDiscovery};
use super::entity::{entity_conflicts, Component, EntityIdentity};
use super::ports::{level, level_output};
use super::sensor::check_device_class;
use super::switch::default_current_fps;
use crate::common::value_error;

/// The smallest step Home Assistant takes.
pub const MIN_STEP: f64 = 0.001;

fn default_step() -> f64 {
    1.0
}

/// How Home Assistant shows a number.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum NumberMode {
    /// Home Assistant chooses.
    #[default]
    Auto,
    /// A text box.
    Box,
    /// A slider.
    Slider,
}

impl NumberMode {
    /// Its name in discovery.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Box => "box",
            Self::Slider => "slider",
        }
    }
}

/// `HassNumber`'s own settings, beside the base and entity settings.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct HassNumberConfig {
    /// The lowest value.
    #[schemars(description = "The lowest value")]
    pub min: f64,
    /// The highest value.
    #[schemars(description = "The highest value, min or more")]
    pub max: f64,
    /// The step Home Assistant offers.
    #[serde(default = "default_step")]
    #[schemars(description = "The step between the values Home Assistant offers, 0.001 or more")]
    pub step: f64,
    /// How Home Assistant shows it.
    #[serde(default)]
    #[schemars(description = "auto, box or slider: how Home Assistant shows it")]
    pub mode: NumberMode,
    /// The unit Home Assistant shows.
    #[serde(default)]
    #[schemars(length(min = 1), description = "The unit Home Assistant shows")]
    pub unit_of_measurement: Option<String>,
    /// Home Assistant's number device class.
    #[serde(default)]
    #[schemars(
        regex(pattern = "^[a-z0-9_]+$"),
        description = "Home Assistant's number device class (e.g. 'temperature'); Home Assistant checks it"
    )]
    pub device_class: Option<String>,
    /// The value before Home Assistant or the graph sets one; `None` is `min`.
    #[serde(default)]
    #[schemars(
        description = "The value before Home Assistant or the graph sets one, min to max; unset is min"
    )]
    pub initial: Option<f64>,
    /// How often it reads `current`, while connected.
    #[serde(default = "default_current_fps")]
    #[schemars(
        description = "How often it reads its current input, while connected (e.g. '10', '10hz')"
    )]
    pub fps: Frequency,
}

/// A number's range.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Range {
    /// The lowest value.
    pub min: f64,
    /// The highest value.
    pub max: f64,
}

impl Range {
    /// `value` within the range, and whether it had to be moved there.
    pub fn clamp(self, value: f64) -> (f64, bool) {
        let clamped = value.clamp(self.min, self.max);
        (clamped, clamped != value)
    }
}

/// The value a number's command or state message carries (decimal text, as Home Assistant
/// sends it: `12`, `0.25`).
///
/// # Errors
/// A payload that is not a finite number.
pub fn number_payload(payload: &[u8]) -> Result<f64, String> {
    std::str::from_utf8(payload)
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .ok_or_else(|| {
            format!(
                "a number payload is a finite number, got {:?}",
                String::from_utf8_lossy(payload)
            )
        })
}

/// The state message for `value`: the shortest decimal text that reads back as it (`12`,
/// `0.25`).
pub fn encode_number(value: f64) -> Vec<u8> {
    value.to_string().into_bytes()
}

/// `value` as the float64 its shortest decimal text is, so a float32 0.1 is 0.1, not
/// 0.10000000149011612 (Home Assistant would show those digits).
pub fn widen(value: f32) -> f64 {
    if value.is_finite() {
        value.to_string().parse().unwrap_or(f64::from(value))
    } else {
        f64::from(value)
    }
}

/// The number as a controlled entity.
#[derive(Debug, Clone)]
pub struct Number {
    settings: HassNumberConfig,
    range: Range,
    initial: f64,
}

impl Controlled for Number {
    type Settings = HassNumberConfig;
    type State = f64;
    const COMPONENT: Component = Component::Number;

    /// Refuse a range that is not finite or whose max is below its min, a step below
    /// [`MIN_STEP`], an initial value outside the range, an empty unit, and a device class
    /// that is not one word.
    fn from_settings(settings: HassNumberConfig) -> Result<Self, NodeConfigError> {
        for (name, value) in [
            ("min", settings.min),
            ("max", settings.max),
            ("step", settings.step),
        ] {
            if !value.is_finite() {
                return Err(value_error(name, format!("{name} must be a finite number")));
            }
        }
        if settings.max < settings.min {
            return Err(value_error(
                "max",
                format!("max {} is below min {}", settings.max, settings.min),
            ));
        }
        if settings.step < MIN_STEP {
            return Err(value_error(
                "step",
                format!("step must be {MIN_STEP} or more, got {}", settings.step),
            ));
        }
        let range = Range {
            min: settings.min,
            max: settings.max,
        };
        let initial = settings.initial.unwrap_or(settings.min);
        if !initial.is_finite() || range.clamp(initial).1 {
            return Err(value_error(
                "initial",
                format!(
                    "initial {initial} is not within min {} to max {}",
                    range.min, range.max
                ),
            ));
        }
        if settings.unit_of_measurement.as_deref() == Some("") {
            return Err(value_error(
                "unit_of_measurement",
                "the unit may not be empty",
            ));
        }
        check_device_class(settings.device_class.as_deref())?;
        Ok(Self {
            settings,
            range,
            initial,
        })
    }

    fn adjust_schema(schema: &mut serde_json::Value) {
        if let Some(fps) = schema.pointer_mut("/properties/fps") {
            fps["default"] = serde_json::json!("10hz");
        }
    }

    fn discovery(&self, identity: &EntityIdentity) -> Option<serde_json::Value> {
        let s = &self.settings;
        Some(number_discovery(
            identity,
            &NumberDiscovery {
                min: s.min,
                max: s.max,
                step: s.step,
                mode: s.mode.as_str(),
                unit_of_measurement: s.unit_of_measurement.as_deref(),
                device_class: s.device_class.as_deref(),
            },
        ))
    }

    fn outputs(&self) -> PortSpecs<OutputPortSpec> {
        PortSpecs::new([("value", level_output("The value, min to max"))])
    }

    fn current(&self) -> Option<CurrentInput> {
        Some(CurrentInput {
            spec: InputPortSpec::new(&MATRIX)
                .count(CountSpec::Fixed(1))
                .describe("The value the graph sets (clamped to min..max): a change sets it"),
            fps: self.settings.fps,
        })
    }

    fn initial(&self) -> f64 {
        self.initial
    }

    /// A value outside the range is clamped to it, and logged.
    fn command(&self, _state: &f64, payload: &[u8]) -> Result<Commanded<f64>, String> {
        let asked = number_payload(payload)?;
        let (state, clamped) = self.range.clamp(asked);
        Ok(Commanded {
            state,
            adjusted: clamped.then(|| {
                format!(
                    "{asked} is outside {} to {}; clamped to {state}",
                    self.range.min, self.range.max
                )
            }),
        })
    }

    /// A value outside the range (the range has changed since) is clamped to it.
    fn decode(&self, payload: &[u8]) -> Result<f64, String> {
        number_payload(payload).map(|v| self.range.clamp(v).0)
    }

    fn encode(&self, state: &f64) -> Vec<u8> {
        encode_number(*state)
    }

    fn payloads(&self, state: &f64) -> Vec<Payload> {
        vec![level(*state as f32)]
    }

    /// Clamped to the range; NaN is refused.
    fn state_of_current(&self, value: f32) -> Result<f64, String> {
        if value.is_nan() {
            return Err("current is NaN".into());
        }
        Ok(self.range.clamp(widen(value)).0)
    }
}

/// A number in Home Assistant: output `value` (pushed), optional input `current`. The
/// lifecycle is [`ControlledNode`]'s; its initial state is `initial`, else `min`.
pub type HassNumberNode = ControlledNode<Number>;

register_node!(NodeType::new(
    Component::Number.node_type(),
    NodeKind::Transform,
    HassNumberNode::build,
    HassNumberNode::schema
)
.with_aliases(&["HassNumber"])
.with_plan_warnings(entity_conflicts));

#[cfg(test)]
mod tests;
